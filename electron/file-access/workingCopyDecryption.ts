import {stat} from 'fs/promises';
import {join} from 'path';
import {PDF_DECRYPT_PASSWORD_MAX_BYTES, type TPdfDecryptFailureOutcome} from '@contracts/pdfDecryptSchemas';
import {hasNativeErrorCode} from '@contracts/nativeErrors';
import {atomicReplace} from '@electron/utils/atomicReplace';
import {captureManagedScratchTerminationProofSink, usingManagedScratchScope} from '@electron/utils/managedScratchTemp';
import {getAppTempDir} from '@electron/utils/appTempDir';
import {resolveNativePageOpsPath} from '@electron/features/page-ops/public/nativePageOpsPath';
import {runDesktopPageOpsWasm} from '@electron/native-tools/pdfPageOpsWorkerClient';
import {getErrorMessage} from '@electron/utils/error';
import {getUnprovenNativeTerminationDetail} from '@electron/utils/nativeTerminationProof';

const DECRYPT_TIMEOUT_MS = 2 * 60 * 1000;
const utf8Encoder = new TextEncoder();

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
        super(getErrorMessage(cause), {cause});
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
 * Runs the native writer against a disposable working copy. The input is
 * never used as the output, so a failed password attempt cannot replace the
 * encrypted source. The password travels as request bytes exactly as given,
 * NUL, CR and LF included (the retired password file dropped a final CRLF or
 * LF); nothing writes it to disk. An absent password and an empty one stay
 * distinct. A plain or refused source stays as it is.
 */
export async function decryptWorkingCopyWithWriter(
    workingPath: string,
    password?: Uint8Array | string,
    signal?: AbortSignal,
): Promise<TWorkingCopyDecryptionResult> {
    // PW-09b: the string form remains only for legacy test callers; production passes bytes it owns.
    const ownedBytes = typeof password === 'string' ? encodePdfPasswordBytes(password) : undefined;
    try {
        return await decryptWithPasswordBytes(workingPath, ownedBytes ?? (password as Uint8Array | undefined), signal);
    } finally {
        ownedBytes?.fill(0);
    }
}

async function decryptWithPasswordBytes(
    workingPath: string,
    passwordBytes: Uint8Array | undefined,
    signal: AbortSignal | undefined,
): Promise<TWorkingCopyDecryptionResult> {
    if (passwordBytes !== undefined) {
        assertPasswordSize(passwordBytes.byteLength);
    }
    const binaryPath = resolveNativePageOpsPath();
    if (!binaryPath) {
        throw new Error('Native PDF decrypt operation is unavailable');
    }

    try {
        // A worker whose exit is unproven keeps the scratch until its proof settles (K1).
        return await usingManagedScratchScope(
            'pdf-page-ops-',
            getAppTempDir(),
            async (scratchPath): Promise<TWorkingCopyDecryptionResult> => {
                const outputPath = join(scratchPath, 'decrypted.pdf');
                const scratchProofSink = captureManagedScratchTerminationProofSink();
                const receipt = await runDesktopPageOpsWasm(
                    binaryPath,
                    {kind: 'decrypt', inputPath: workingPath, outputPath, ...(passwordBytes === undefined ? {} : {passwordBytes})},
                    {
                        timeoutMs: DECRYPT_TIMEOUT_MS,
                        commandLabel: 'evb-pdf-page-ops(decrypt)',
                        ...(signal === undefined ? {} : {signal}),
                        ...(scratchProofSink === undefined ? {} : {onTerminationProof: scratchProofSink}),
                    },
                );
                signal?.throwIfAborted();
                if (receipt.outcome === 'opened') {
                    return {outcome: 'plain', wasEncrypted: false, revision: null};
                }
                await stat(outputPath);
                await atomicReplace(outputPath, workingPath, {
                    markMutationCommitStarted: false,
                    assertDestinationCurrent: async () => signal?.throwIfAborted(),
                });
                return {outcome: 'decrypted', wasEncrypted: true, revision: receipt.revision};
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
