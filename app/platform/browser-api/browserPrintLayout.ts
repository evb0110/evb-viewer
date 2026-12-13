import { getBrowserHostPrinter } from '@app/platform/browser/externalDocuments';
import type { TPdfViewMode, TPrintOrientation } from '@contracts/shared';
import type { TDocumentRef } from '@contracts/documentRef';
import type { IBrowserPageOpsWorkerResultMap } from '@contracts/browserPageOpsWorker';
import { PdfPageOpsCapabilityError } from '@contracts/pageOpsErrors';
import { browserDocumentStore } from '@app/platform/browserDocumentStore';
import { runBrowserPageOpsWorkerRequest } from '@app/platform/browser-api/browserPageOpsWorkerClient';
import { preparePdfPrintAppearances } from '@app/platform/browser-api/browserPageOpsCore';

type TPrintLayoutReport = Extract<IBrowserPageOpsWorkerResultMap['printLayoutFile'], { status: 'written' }>['report'];

export interface IBrowserPrintLayoutOptions {
    /** 1-based source pages; none lays out every page. */
    pageNumbers?: readonly number[] | undefined;
    viewMode: TPdfViewMode;
    orientation: TPrintOrientation;
    signal?: AbortSignal | undefined;
}

/**
 * Lays out `source` on print sheets into a new transient store document `fileName`. A worker runs operation 40
 * over `source` by range and writes the sheets straight into the document's store file; a store without files
 * takes the sheets from the worker's bounded memory instead. The caller removes the returned document.
 */
export async function writeBrowserPrintLayoutDocument(fileName: string, source: Blob, options: IBrowserPrintLayoutOptions) {
    const ref = await browserDocumentStore.createStoredDocument(fileName, new Uint8Array(), {
        kind: 'output',
        retention: 'transient',
        mimeType: 'application/pdf',
        saveKind: 'pdf',
    });
    try {
        let laidOut: { pageCount: number; report: TPrintLayoutReport } | null = null;
        await browserDocumentStore.rewrite(
            ref,
            null,
            async (_empty, output) => {
                const result = await runBrowserPageOpsWorkerRequest(
                    'printLayoutFile',
                    {
                        source,
                        pageNumbers: [...(options.pageNumbers ?? [])],
                        viewMode: options.viewMode,
                        orientation: options.orientation,
                        output,
                    },
                    { dedicated: true, requireWorker: true, ...(options.signal ? { signal: options.signal } : {}) },
                );
                if (result.status === 'storage-full') {
                    throw new DOMException("The browser's storage is full. Free space for this site and try again.", 'QuotaExceededError');
                }
                if (result.status === 'failed') {
                    throw new PdfPageOpsCapabilityError(
                        result.error.code === 'too-large' ? 'too-large' : 'native-failure',
                        result.error.message,
                        { operation: 'print layout' },
                    );
                }
                laidOut = { pageCount: result.pageCount, report: result.report };
                return result.data;
            },
            { imported: true },
        );
        options.signal?.throwIfAborted();
        return { ref: ref as TDocumentRef, ...laidOut! };
    } catch (error) {
        await browserDocumentStore.remove(ref).catch(() => undefined);
        throw error;
    }
}

export type TPreparedBrowserPrintPdf =
    | {
          kind: 'source';
          blob: Blob;
          pageNumbers?: number[];
          pageCount: number;
          report: TPrintLayoutReport;
      }
    | {
          kind: 'composed';
          /** The laid-out sheets, readable until `release`. */
          blob: Blob;
          pageCount: number;
          report: TPrintLayoutReport;
          release: () => Promise<void>;
      };

export type TPreparePdfForBrowserPrintRequest =
    | {
          mode: 'original-size';
          source: Blob;
          pageNumbers?: number[] | undefined;
          signal?: AbortSignal;
      }
    | ({
          mode: 'composed';
          source: Blob;
      } & IBrowserPrintLayoutOptions);

/**
 * The PDF a browser print renders. Original size keeps `source` and adds its print appearances; a composed
 * print lays the selected pages out on sheets in a transient store document, released by the caller once
 * printed. Operation 40 reads single automatic sheets with no page list as the appearance pass, so a composed
 * print of single automatic sheets names its pages.
 */
export async function prepareBrowserPdfForPrint(request: TPreparePdfForBrowserPrintRequest): Promise<TPreparedBrowserPrintPdf> {
    if (request.mode === 'original-size') {
        // A host spooler receives the whole PDF, unlike the iframe renderer.
        // Materialize any selected pages *before* handing it to the system.
        if (request.pageNumbers?.length && getBrowserHostPrinter()) {
            return prepareBrowserPdfForPrint({
                mode: 'composed',
                source: request.source,
                pageNumbers: request.pageNumbers,
                viewMode: 'single',
                orientation: 'auto',
                signal: request.signal,
            });
        }
        const prepared = await preparePdfPrintAppearances(request.source, request.signal ? { signal: request.signal } : {});
        return {
            kind: 'source',
            blob: prepared.blob,
            ...(request.pageNumbers ? { pageNumbers: request.pageNumbers } : {}),
            pageCount: prepared.pageCount,
            report: prepared.report,
        };
    }
    const laidOut = await writeBrowserPrintLayoutDocument('print-layout.pdf', request.source, request);
    const release = () => browserDocumentStore.remove(laidOut.ref).then(() => undefined);
    try {
        return {
            kind: 'composed',
            blob: await browserDocumentStore.readableBlob(laidOut.ref),
            pageCount: laidOut.pageCount,
            report: laidOut.report,
            release,
        };
    } catch (error) {
        await release().catch(() => undefined);
        throw error;
    }
}
