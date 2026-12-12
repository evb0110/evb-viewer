import type { TDocumentRef } from '@contracts/documentRef';
import type { IOverlayTextInstructions, ISplitPagesInstructions } from '@contracts/browserPageOpsWriters';
import type { IBrowserPageOpsWorkerResultMap } from '@contracts/browserPageOpsWorker';
import { PdfPageOpsCapabilityError } from '@contracts/pageOpsErrors';
import { browserDocumentStore } from '@app/platform/browserDocumentStore';
import {
    runBrowserPageOpsWorkerRequest,
    type IRunBrowserPageOpsWorkerRequestOptions,
} from '@app/platform/browser-api/browserPageOpsWorkerClient';

type TPageOpsFileResult = Extract<IBrowserPageOpsWorkerResultMap['splitPagesFile'], { status: 'written' }>;
type TPageOpsFileOptions = Pick<IRunBrowserPageOpsWorkerRequestOptions, 'signal' | 'admissionPriority' | 'onEngineIdentity'>;

export interface IBrowserScanCleanupScratchPdf {
    /** The whole output PDF, readable until the scratch is released. */
    pdf: Blob;
    pageCount: number;
    report: TPageOpsFileResult['report'];
}

function storageFull() {
    return new DOMException("The browser's storage is full. Free space for this site and try again.", 'QuotaExceededError');
}

/**
 * The intermediate and final PDFs of one browser Scan Cleanup run, written by workers straight into transient
 * store documents instead of buffers, as desktop writes its scratch files. A store without files takes each
 * output from its worker's bounded memory instead. Every document lives until `release`, which the run's
 * owner calls once its output is published or the run failed; a document a canceled worker still held is
 * left to the store's transient sweep.
 */
export function createBrowserScanCleanupScratch() {
    const refs: TDocumentRef[] = [];
    let writesFiles = false;

    /**
     * A new scratch document `fileName` holding what `writeOutput` writes to the store path it is given, or the
     * bytes it returns when it is given none.
     */
    const write = async (fileName: string, writeOutput: (output: string | null) => Promise<Uint8Array | undefined>): Promise<Blob> => {
        const ref = await browserDocumentStore.createStoredDocument(fileName, new Uint8Array(), {
            kind: 'output',
            retention: 'transient',
            mimeType: 'application/pdf',
            saveKind: 'pdf',
        });
        refs.push(ref);
        await browserDocumentStore.rewrite(
            ref,
            null,
            (_empty, output) => {
                writesFiles ||= output !== null;
                return writeOutput(output);
            },
            { imported: true },
        );
        return browserDocumentStore.readableBlob(ref);
    };

    /**
     * A file-backed page operation's output as a whole PDF: the document it wrote, or, when it appended to
     * its first source, that source followed by the revisions it wrote, joined by reference.
     */
    const runPageOpsFile = async (
        fileName: string,
        base: Blob,
        operation: string,
        run: (output: string | null) => Promise<IBrowserPageOpsWorkerResultMap['splitPagesFile' | 'overlayTextFile']>,
    ): Promise<IBrowserScanCleanupScratchPdf> => {
        let written: TPageOpsFileResult | null = null;
        const file = await write(fileName, async (output) => {
            const result = await run(output);
            if (result.status === 'storage-full') {
                throw storageFull();
            }
            if (result.status === 'failed') {
                throw new PdfPageOpsCapabilityError(
                    result.error.code === 'too-large' ? 'too-large' : 'native-failure',
                    result.error.message,
                    {
                        operation,
                    },
                );
            }
            written = result;
            return result.data;
        });
        const result = written as TPageOpsFileResult | null;
        if (result === null || (result.appendedTo !== 0 && result.appendedTo !== base.size)) {
            throw new PdfPageOpsCapabilityError('native-failure', `The ${operation} reported an output it did not write`, { operation });
        }
        const pdf = new Blob(result.appendedTo === 0 ? [file] : [base, file], { type: 'application/pdf' });
        if (pdf.size !== result.length) {
            throw new PdfPageOpsCapabilityError(
                'native-failure',
                `The ${operation} output holds ${String(pdf.size)} bytes, not the ${String(result.length)} it wrote`,
                { operation },
            );
        }
        return { pdf, pageCount: result.pageCount, report: result.report };
    };

    return {
        write,
        /**
         * Whether a worker wrote any of the run's documents into a store file. Such outputs can exceed what memory
         * holds, so they are published to the store's files or not at all.
         */
        get writesFiles() {
            return writesFiles;
        },
        /** Desktop's `split-pages` (op 38) over `source` by range. */
        splitPages(source: Blob, instructions: ISplitPagesInstructions, options: TPageOpsFileOptions) {
            return runPageOpsFile('scan-cleanup-split.pdf', source, 'page split', (output) =>
                runBrowserPageOpsWorkerRequest('splitPagesFile', { source, instructions, output }, { ...options, requireWorker: true }),
            );
        },
        /** Desktop's `overlay-text` (op 39): the text of `source` laid over `target`, both read by range. */
        overlayText(target: Blob, source: Blob, instructions: IOverlayTextInstructions, options: TPageOpsFileOptions) {
            return runPageOpsFile('scan-cleanup-overlay.pdf', target, 'text overlay', (output) =>
                runBrowserPageOpsWorkerRequest(
                    'overlayTextFile',
                    { target, source, instructions, output },
                    { ...options, requireWorker: true },
                ),
            );
        },
        /** Removes every scratch document; safe to call more than once. */
        async release() {
            for (const ref of refs.splice(0)) {
                await browserDocumentStore.remove(ref).catch(() => undefined);
            }
        },
    };
}

export type TBrowserScanCleanupScratch = ReturnType<typeof createBrowserScanCleanupScratch>;
