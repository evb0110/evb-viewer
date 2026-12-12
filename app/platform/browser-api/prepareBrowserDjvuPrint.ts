import type { IDjvuPrintOptions, IDjvuPrintResult } from '@contracts/electronApiDjvu';
import type { TDocumentRef } from '@contracts/documentRef';
import type { TJobId } from '@contracts/shared';
import { browserDocumentStore } from '@app/platform/browserDocumentStore';
import { getDocumentRefBaseName } from '@app/utils/documentRef';
import { runBrowserDjvuConversion } from '@app/platform/browser-api/browserDjvuConversionPipeline';
import { writeBrowserPrintLayoutDocument } from '@app/platform/browser-api/browserPrintLayout';

// Each print's cancellation, from conversion through layout and publication.
const printCancellations = new Map<string, AbortController>();

/** Cancels the print preparation of `jobId`, if one is running. */
export function cancelBrowserDjvuPrint(jobId: string) {
    const controller = printCancellations.get(jobId);
    controller?.abort();
    return controller !== undefined;
}

function createPrintDocument(name: string) {
    return browserDocumentStore.createStoredDocument(name, new Uint8Array(), {
        kind: 'output',
        retention: 'transient',
        mimeType: 'application/pdf',
        saveKind: 'pdf',
    });
}

/**
 * Prepares a DjVu for printing as desktop does (runDjvuPrintPath): the
 * selected pages are converted to PDF, then laid out on print sheets when
 * the view mode or orientation asks for it, read by range from the converted
 * document and written into the laid-out one. Conversion already selected the
 * pages, so layout takes every page of the converted document. A browser has
 * no print dialog of its own, so the prepared PDF is returned for the
 * workspace's browser print, which removes it through cleanupTemp once printed.
 */
export async function prepareBrowserDjvuPrint(
    djvuPath: TDocumentRef,
    options: IDjvuPrintOptions,
    jobId: TJobId,
): Promise<IDjvuPrintResult> {
    const baseName = (getDocumentRefBaseName(djvuPath) ?? 'document').replace(/\.[^.]+$/u, '');
    const cancellation = new AbortController();
    printCancellations.set(jobId, cancellation);
    const { signal } = cancellation;
    // Every ref this print owns until it is published; creation is inside, so a rejection still unregisters cancellation.
    let convertedPath: TDocumentRef | null = null;
    let printablePath: TDocumentRef | null = null;
    let published = false;
    try {
        convertedPath = await createPrintDocument(`${baseName}-print.pdf`);
        // Canceled while its output was being created: no conversion starts.
        signal.throwIfAborted();
        const converted = await runBrowserDjvuConversion(
            djvuPath,
            convertedPath,
            {
                jobId,
                pdfStrategy: options.pdfStrategy ?? 'compact-djvu-aware',
                ...(options.subsample === undefined ? {} : { subsample: options.subsample }),
                preserveBookmarks: false,
            },
            options.pageNumbers,
        );
        if (!converted.success) {
            return {
                success: false,
                jobId,
                ...(converted.expected?.code === 'canceled' ? { canceled: true } : {}),
                error: converted.error,
            };
        }
        if (options.viewMode === 'single' && options.orientation === 'auto') {
            printablePath = convertedPath;
        } else {
            signal.throwIfAborted();
            const laidOut = await writeBrowserPrintLayoutDocument(
                `${baseName}-print-layout.pdf`,
                await browserDocumentStore.readableBlob(convertedPath),
                {
                    viewMode: options.viewMode,
                    orientation: options.orientation,
                    signal,
                },
            );
            printablePath = laidOut.ref;
        }
        signal.throwIfAborted();
        published = true;
        return {
            success: true,
            jobId,
            printablePdfPath: printablePath,
        };
    } catch (error) {
        if (!signal.aborted) {
            throw error;
        }
        return {
            success: false,
            jobId,
            canceled: true,
            error: 'DjVu print was canceled',
        };
    } finally {
        printCancellations.delete(jobId);
        // The conversion sink promotes its output to durable, so every owned ref but the published one is removed here:
        // a failed or canceled print publishes nothing, and a laid-out print outlives only as its laid-out copy.
        for (const path of new Set([convertedPath, printablePath])) {
            if (path && !(published && path === printablePath)) {
                await browserDocumentStore.remove(path).catch(() => undefined);
            }
        }
    }
}
