import { rename, rm } from 'fs/promises';
import type { TPdfAppendAdmission } from '@contracts/pdfAppendAdmission';
import { DocumentOpenRefusalError } from '@contracts/documentOpenErrors';
import { hasNativeErrorCode, NATIVE_ERROR_ENVELOPE_SCHEMA } from '@contracts/nativeErrors';
import { findSerializableErrorEnvelope } from '@contracts/serializableError';
import { resolveNativePageOpsPath } from '@electron/features/page-ops/public/nativePageOpsPath';
import { runDesktopQpdfWasm } from '@electron/native-tools/qpdfWasmWorkerClient';
import { runDesktopPageOpsWasm } from '@electron/native-tools/pdfPageOpsWorkerClient';
import { QPDF_SUCCESS_EXIT_CODES } from '@pdf-core/qpdfCommands';
import { isAbortError } from '@electron/utils/abort';
import { createLogger } from '@electron/utils/createLogger';
import { getErrorMessage } from '@electron/utils/error';

const logger = createLogger('pdf-append-base');

const QPDF_REWRITE_TIMEOUT_MS = 10 * 60 * 1000;
// Admission reads the file tail; only a base above the native eager-load
// ceiling runs qpdf's page-tree walk, which has its own 110-second bound.
const APPEND_ADMISSION_TIMEOUT_MS = 2 * 60 * 1000;
const APPEND_ADMISSION_MAX_OUTPUT_BYTES = 64 * 1024;

/** Rewrites a PDF through qpdf, which rebuilds a damaged cross-reference table. */
export async function rewritePdfWithQpdf(
    inputPath: string,
    outputPath: string,
    operation?: {
        signal: AbortSignal;
        cancelGroup?: string;
    },
) {
    await runDesktopQpdfWasm(
        { command: 'rewrite', inputPath, outputPath },
        {
            allowedExitCodes: QPDF_SUCCESS_EXIT_CODES,
            commandLabel: 'qpdf(rewrite)',
            timeoutMs: QPDF_REWRITE_TIMEOUT_MS,
            ...(operation === undefined
                ? {}
                : {
                      signal: operation.signal,
                      ...(operation.cancelGroup === undefined ? {} : { cancelGroup: operation.cancelGroup }),
                  }),
        },
    );
}

/**
 * What the append path would make of this PDF. The native writer answers with
 * its append loaders' own structural acceptance.
 */
function readPdfAppendAdmission(binaryPath: string, filePath: string, signal?: AbortSignal): Promise<TPdfAppendAdmission> {
    return runDesktopPageOpsWasm(
        binaryPath,
        { kind: 'appendAdmission', inputPath: filePath },
        {
            timeoutMs: APPEND_ADMISSION_TIMEOUT_MS,
            maxResponseBytes: APPEND_ADMISSION_MAX_OUTPUT_BYTES,
            commandLabel: 'evb-pdf-page-ops(append-admission)',
            ...(signal === undefined ? {} : { signal }),
        },
    );
}

export async function probePdfAppendAdmission(filePath: string, signal?: AbortSignal): Promise<TPdfAppendAdmission | null> {
    const binaryPath = resolveNativePageOpsPath();
    if (!binaryPath) {
        return null;
    }
    return readPdfAppendAdmission(binaryPath, filePath, signal);
}

export interface INormalizePdfAppendBaseOptions {
    /** Takes the resources a whole-file rewrite needs before it starts. */
    admitRewrite?: () => Promise<void>;
    signal?: AbortSignal;
    /**
     * Verified append-admission verdict already computed on byte-identical input bytes,
     * avoiding a redundant pre-repair probe on the staged working copy.
     */
    initialAdmission?: TPdfAppendAdmission;
}

async function repairPdfPageTree(binaryPath: string, inputPath: string, outputPath: string, signal?: AbortSignal) {
    await runDesktopPageOpsWasm(
        binaryPath,
        { kind: 'repairPageTree', inputPath, outputPath },
        {
            timeoutMs: QPDF_REWRITE_TIMEOUT_MS,
            commandLabel: 'evb-pdf-page-ops(repair-page-tree)',
            ...(signal === undefined ? {} : { signal }),
        },
    );
}

function isNoPagesNativeError(error: unknown) {
    return (
        (hasNativeErrorCode(error) && error.code === 'no-pages') ||
        findSerializableErrorEnvelope(error, NATIVE_ERROR_ENVELOPE_SCHEMA)?.code === 'no-pages'
    );
}

/**
 * Gives a new working copy a base that edits can be appended to. Damaged
 * cross-reference chains are rebuilt with qpdf (`xref`), and eligible page-tree
 * defects are repaired natively (`page-tree`) before anything reads object
 * numbers from the file. Every object number the viewer later captures then
 * belongs to the file its edits are saved into. A resource ceiling is not
 * damage and is left to the save that meets it.
 *
 * Returns whether `workingPath` now holds a rewritten or repaired base.
 */
export async function normalizePdfAppendBase(sourcePath: string, workingPath: string, options: INormalizePdfAppendBaseOptions = {}) {
    const { signal } = options;
    const binaryPath = resolveNativePageOpsPath();
    if (!binaryPath) {
        return false;
    }
    const admission = options.initialAdmission ?? (await readPdfAppendAdmission(binaryPath, sourcePath, signal));
    if (admission.verdict !== 'repairable') {
        return false;
    }
    await options.admitRewrite?.();
    const rewrittenPath = `${workingPath}.rewritten.pdf`;
    const pageTreePath = `${workingPath}.page-tree.pdf`;
    try {
        let currentPath = sourcePath;
        let currentAdmission: TPdfAppendAdmission = admission;
        let ranNativeRepair = false;

        if (currentAdmission.verdict === 'repairable' && currentAdmission.repairKind === 'xref') {
            await rewritePdfWithQpdf(currentPath, rewrittenPath, signal === undefined ? undefined : { signal });
            currentPath = rewrittenPath;
            currentAdmission = await readPdfAppendAdmission(binaryPath, currentPath, signal);
            if (currentAdmission.verdict === 'repairable' && currentAdmission.repairKind === 'xref') {
                throw new Error(`The rewritten PDF still cannot take an edit: ${currentAdmission.reason}`);
            }
        }

        if (currentAdmission.verdict === 'repairable' && currentAdmission.repairKind === 'page-tree') {
            await repairPdfPageTree(binaryPath, currentPath, pageTreePath, signal);
            ranNativeRepair = true;
            currentPath = pageTreePath;
            currentAdmission = await readPdfAppendAdmission(binaryPath, currentPath, signal);
        }

        if (currentAdmission.verdict === 'repairable') {
            throw new Error(`The rewritten PDF still cannot take an edit: ${currentAdmission.reason}`);
        }
        if (ranNativeRepair && currentAdmission.verdict === 'limited') {
            throw new Error(`The repaired PDF exceeded append limits: ${currentAdmission.reason}`);
        }
        await rename(currentPath, workingPath);
    } catch (error) {
        if (signal?.aborted || isAbortError(error)) {
            throw error;
        }
        if (isNoPagesNativeError(error)) {
            throw new DocumentOpenRefusalError('no-pages', 'This PDF has no pages', { cause: error });
        }
        throw new DocumentOpenRefusalError('invalid-pdf', `PDF rewrite failed: ${getErrorMessage(error)}`, { cause: error });
    } finally {
        // Leftovers sit in the working-copy directory, which is removed with
        // the copy; a failed removal must not replace the outcome above.
        for (const scratchPath of [rewrittenPath, pageTreePath]) {
            await rm(scratchPath, { force: true }).catch((error: unknown) => {
                logger.warn('Could not remove a PDF rewrite leftover', { error: getErrorMessage(error) });
            });
        }
    }
    logger.warn('Repaired a PDF whose base could not take an edit', {
        repairKind: admission.repairKind,
        reason: admission.reason,
    });
    return true;
}
