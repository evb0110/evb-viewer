import { copyFile, rename, rm } from 'node:fs/promises';
import * as v from 'valibot';
import { PDF_APPEND_ADMISSION_SCHEMA, type TPdfAppendAdmission } from '@contracts/pdfAppendAdmission';
import { DocumentOpenRefusalError } from '@contracts/documentOpenErrors';
import { hasNativeErrorCode, NATIVE_ERROR_ENVELOPE_SCHEMA } from '@contracts/nativeErrors';
import { findSerializableErrorEnvelope } from '@contracts/serializableError';
import { runDesktopEngine } from '@electron/engine';
import { isAbortError } from '@electron/utils/abort';
import { createLogger } from '@electron/utils/createLogger';
import { getErrorMessage } from '@electron/utils/error';

const logger = createLogger('pdf-append-base');

export async function rewritePdf(inputPath: string, outputPath: string, operation?: { signal?: AbortSignal }) {
    await runDesktopEngine({ kind: 'pdf-structure', options: { kind: 'rewrite' } }, [inputPath], { outputPath, signal: operation?.signal });
}

/**
 * What the append path would make of this PDF. The native writer answers with
 * its append loaders' own structural acceptance.
 */
async function readPdfAppendAdmission(filePath: string, signal?: AbortSignal): Promise<TPdfAppendAdmission> {
    const { report } = await runDesktopEngine(
        { kind: 'pdf-operation', options: { operation: 'appendAdmission', afterPage: 1 } },
        [filePath],
        { signal },
    );
    return v.parse(PDF_APPEND_ADMISSION_SCHEMA, report.data);
}

export async function probePdfAppendAdmission(filePath: string, signal?: AbortSignal): Promise<TPdfAppendAdmission | null> {
    return readPdfAppendAdmission(filePath, signal);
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

async function repairPdfPageTree(inputPath: string, outputPath: string, signal?: AbortSignal) {
    const { output } = await runDesktopEngine({ kind: 'pdf-operation', options: { operation: 'repairPageTreeFile' } }, [inputPath], {
        outputPath,
        signal,
    });
    if (output === null && inputPath !== outputPath) {
        await copyFile(inputPath, outputPath);
    }
}

function isNoPagesNativeError(error: unknown) {
    return (
        (hasNativeErrorCode(error) && error.code === 'no-pages') ||
        findSerializableErrorEnvelope(error, NATIVE_ERROR_ENVELOPE_SCHEMA)?.code === 'no-pages'
    );
}

/**
 * Gives a new working copy a base that edits can be appended to. Damaged
 * cross-reference chains are rebuilt (`xref`), and eligible page-tree
 * defects are repaired natively (`page-tree`) before anything reads object
 * numbers from the file. Every object number the viewer later captures then
 * belongs to the file its edits are saved into. A resource ceiling is not
 * damage and is left to the save that meets it.
 *
 * Returns whether `workingPath` now holds a rewritten or repaired base.
 */
export async function normalizePdfAppendBase(sourcePath: string, workingPath: string, options: INormalizePdfAppendBaseOptions = {}) {
    const { signal } = options;
    const admission = options.initialAdmission ?? (await readPdfAppendAdmission(sourcePath, signal));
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
            await rewritePdf(currentPath, rewrittenPath, signal === undefined ? undefined : { signal });
            currentPath = rewrittenPath;
            currentAdmission = await readPdfAppendAdmission(currentPath, signal);
            if (currentAdmission.verdict === 'repairable' && currentAdmission.repairKind === 'xref') {
                throw new Error(`The rewritten PDF still cannot take an edit: ${currentAdmission.reason}`);
            }
        }

        if (currentAdmission.verdict === 'repairable' && currentAdmission.repairKind === 'page-tree') {
            await repairPdfPageTree(currentPath, pageTreePath, signal);
            ranNativeRepair = true;
            currentPath = pageTreePath;
            currentAdmission = await readPdfAppendAdmission(currentPath, signal);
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
