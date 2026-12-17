import { stat } from 'node:fs/promises';
import { join } from 'node:path';
import * as v from 'valibot';
import { PDF_DECRYPT_PASSWORD_MAX_BYTES, type TPdfDecryptFailureOutcome } from '@contracts/pdfDecryptSchemas';
import { hasNativeErrorCode } from '@contracts/nativeErrors';
import { PDF_DECRYPT_OUTCOME_FORMAT, PDF_DECRYPT_OUTCOME_SCHEMA_VERSION } from '@contracts/pdfPageOpsWire.generated';
import { runDesktopEngine } from '@electron/engine';
import { atomicReplace } from '@electron/utils/atomicReplace';
import { usingManagedScratchScope } from '@electron/utils/managedScratchTemp';
import { getAppTempDir } from '@electron/utils/appTempDir';
import { getErrorMessage } from '@electron/utils/error';
import { getUnprovenNativeTerminationDetail } from '@electron/utils/nativeTerminationProof';

const utf8Encoder = new TextEncoder();
const utf8Decoder = new TextDecoder('utf-8', { fatal: true });

const DECRYPT_OUTCOME_SCHEMA = v.variant('outcome', [
    v.object({
        format: v.literal(PDF_DECRYPT_OUTCOME_FORMAT),
        schemaVersion: v.literal(PDF_DECRYPT_OUTCOME_SCHEMA_VERSION),
        outcome: v.literal('opened'),
        wasEncrypted: v.literal(false),
        revision: v.null(),
    }),
    v.object({
        format: v.literal(PDF_DECRYPT_OUTCOME_FORMAT),
        schemaVersion: v.literal(PDF_DECRYPT_OUTCOME_SCHEMA_VERSION),
        outcome: v.literal('rewritten'),
        wasEncrypted: v.literal(true),
        revision: v.nullable(v.pipe(v.number(), v.safeInteger(), v.minValue(1))),
    }),
]);

export type TWorkingCopyDecryptionResult =
    | {
          outcome: 'plain';
          wasEncrypted: false;
          revision: null;
      }
    | {
          outcome: 'decrypted';
          wasEncrypted: true;
          revision: number | null;
      }
    | {
          outcome: 'needs-password';
          wasEncrypted: true;
          revision: null;
      }
    | {
          outcome: 'unsupported';
          wasEncrypted: true;
          revision: null;
      };

/** Error used only inside the main-process open attempt. */
export class PdfDecryptAttemptError extends Error {
    readonly outcome: TPdfDecryptFailureOutcome;

    constructor(outcome: TPdfDecryptFailureOutcome) {
        super(outcome);
        this.name = 'PdfDecryptAttemptError';
        this.outcome = outcome;
    }
}

export class PdfDecryptTooLargeError extends Error {
    readonly outcome = 'too-large' as const;

    constructor(cause: unknown) {
        super(getErrorMessage(cause), { cause });
        this.name = 'PdfDecryptTooLargeError';
    }
}

function failureOutcome(error: unknown): TPdfDecryptFailureOutcome | 'too-large' | null {
    if (!hasNativeErrorCode(error)) {
        return null;
    }
    if (error.code === 'needs-password') {
        return 'needs-password';
    }
    if (error.code === 'unsupported-filter' || error.code === 'encrypted') {
        return 'unsupported-encryption';
    }
    if (error.code === 'too-large') {
        return 'too-large';
    }
    return null;
}

function assertPasswordSize(byteLength: number) {
    if (byteLength > PDF_DECRYPT_PASSWORD_MAX_BYTES) {
        throw new Error(`PDF password exceeds the ${PDF_DECRYPT_PASSWORD_MAX_BYTES}-byte limit`);
    }
}

/**
 * The exact UTF-8 bytes of a password the renderer submitted, made once at
 * Main IPC ingress. The caller owns them and zeros them once every consumer
 * settled; the renderer's string itself has no wipe guarantee.
 */
export function encodePdfPasswordBytes(password: string): Uint8Array {
    const bytes = utf8Encoder.encode(password);
    try {
        assertPasswordSize(bytes.byteLength);
    } catch (error) {
        bytes.fill(0);
        throw error;
    }
    return bytes;
}

/**
 * Runs the native engine against a disposable working copy. The input is
 * never used as the output, so a failed password attempt cannot replace the
 * encrypted source. A plain or refused source stays as it is. The caller owns
 * `passwordBytes` and zeros them.
 */
export async function decryptWorkingCopyWithWriter(
    workingPath: string,
    passwordBytes?: Uint8Array,
    signal?: AbortSignal,
): Promise<TWorkingCopyDecryptionResult> {
    if (passwordBytes !== undefined) {
        assertPasswordSize(passwordBytes.byteLength);
    }

    try {
        return await usingManagedScratchScope(
            'pdf-page-ops-',
            getAppTempDir(),
            async (scratchPath): Promise<TWorkingCopyDecryptionResult> => {
                const outputPath = join(scratchPath, 'decrypted.pdf');
                const password = passwordBytes === undefined ? undefined : utf8Decoder.decode(passwordBytes);
                const { report } = await runDesktopEngine(
                    {
                        kind: 'pdf-operation',
                        options: {
                            operation: 'decryptFile',
                            ...(password === undefined ? {} : { payload: password }),
                        },
                    },
                    [workingPath],
                    { outputPath, signal },
                );
                signal?.throwIfAborted();
                const receipt = v.parse(DECRYPT_OUTCOME_SCHEMA, report.data);
                if (receipt.outcome === 'opened') {
                    return { outcome: 'plain', wasEncrypted: false, revision: null };
                }
                await stat(outputPath);
                await atomicReplace(outputPath, workingPath, {
                    markMutationCommitStarted: false,
                    assertDestinationCurrent: async () => signal?.throwIfAborted(),
                });
                return { outcome: 'decrypted', wasEncrypted: true, revision: receipt.revision };
            },
        );
    } catch (error) {
        if (getUnprovenNativeTerminationDetail(error) !== undefined) {
            throw error;
        }
        const outcome = failureOutcome(error);
        if (outcome === 'too-large') {
            throw new PdfDecryptTooLargeError(error);
        }
        if (outcome === 'needs-password' || outcome === 'unsupported-encryption') {
            return {
                outcome: outcome === 'unsupported-encryption' ? 'unsupported' : outcome,
                wasEncrypted: true,
                revision: null,
            };
        }
        throw error instanceof Error ? error : new Error(`Native PDF decrypt failed: ${getErrorMessage(error)}`);
    }
}
