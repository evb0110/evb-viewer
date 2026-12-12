import { getErrorMessage } from '@app/utils/error';
import type { DJVU_PLATFORM_FEATURE } from '@contracts/djvuPlatformFeature';
import type { IDjvuConvertResult, IDjvuOpenResult } from '@contracts/electronApiDjvu';
import type { TDocumentRef } from '@contracts/documentRef';
import { DOCUMENT_OPEN_ERROR_ENVELOPE_SCHEMA } from '@contracts/documentOpenErrors';
import { findSerializableErrorEnvelope, SerializableError } from '@contracts/serializableError';
import { createJobId, createRequestId, requireJobId, type TJobId } from '@contracts/shared';
import type { TFeatureBrowserBindings } from '@contracts/platformFeature';
import { requirePageNumber } from '@contracts/pageNumbers';
import { createEpochMs } from '@contracts/timestamps';
import { browserDocumentStore, isBrowserDocumentRef } from '@app/platform/browserDocumentStore';
import {
    releaseBrowserDjvuViewingWorker,
    resolveDjvuPreviewTargetWidth,
    retainBrowserDjvuViewingWorker,
    getBrowserDjvuWorkerSource,
    getDjvuWorkerPageSizes,
} from '@app/platform/browser-api/createDjvuWorkerFromPath';
import { completeBrowserDjvuOpeningLease, failBrowserDjvuOpeningLease } from '@app/platform/browser-api/browserDjvuComponents';
import { renderDjvuPagePreviewPng } from '@app/platform/browser-api/browserDjvuRasterizer';
import { cancelBrowserDjvuPrint, prepareBrowserDjvuPrint } from '@app/platform/browser-api/prepareBrowserDjvuPrint';
import { browserDjvuTextSearchCapability } from '@app/platform/browser-api/browserDjvuTextSearchCapability';
import { noopUnsubscribe } from '@app/platform/browser-api/browserMenuHelpers';
import { browserDurableDjvuJobs } from '@app/platform/browser-api/browserDurableDjvuJobs';
import {
    cancelBrowserDjvuConversion,
    estimateBrowserDjvuSizes,
    getBrowserDjvuInfo,
    onBrowserDjvuConversionProgress,
    runBrowserDjvuConversion,
    withBrowserDjvuWorker,
} from '@app/platform/browser-api/browserDjvuConversionPipeline';

// The browser open reports the typed reason a page or document was refused,
// whichever worker route it took, and keeps the diagnostic message.
async function openBrowserDjvuForViewing(djvuPath: TDocumentRef): Promise<IDjvuOpenResult> {
    const browserRef = isBrowserDocumentRef(djvuPath);
    let retainedWorker = false;
    try {
        const worker = browserRef ? await retainBrowserDjvuViewingWorker(djvuPath) : null;
        retainedWorker = worker !== null;
        const pageSizes = worker
            ? await getDjvuWorkerPageSizes(worker)
            : await withBrowserDjvuWorker(djvuPath, getDjvuWorkerPageSizes, 'open');
        if (pageSizes.length <= 0) {
            throw new SerializableError({
                code: 'invalid-djvu',
                message: 'DjVu document has no pages',
            });
        }
        if (browserRef) {
            completeBrowserDjvuOpeningLease(djvuPath);
        }
        // Like the desktop open, the result describes the first page and the
        // file the worker opened, so the status bar can show the file size.
        const source = worker ? getBrowserDjvuWorkerSource(worker) : undefined;
        return {
            success: true,
            pageCount: pageSizes.length,
            ...(source
                ? {
                      pageSourceInfo: {
                          pageCount: pageSizes.length,
                          pageNumber: requirePageNumber(1, pageSizes.length),
                          pageSize: pageSizes[0]!,
                          sourceSize: source.size,
                          sourceModifiedAt: createEpochMs(source.modifiedAt),
                      },
                  }
                : {}),
        };
    } catch (error: unknown) {
        if (browserRef) {
            if (retainedWorker) {
                releaseBrowserDjvuViewingWorker(djvuPath);
            }
            await failBrowserDjvuOpeningLease(djvuPath);
        }
        const errorEnvelope = findSerializableErrorEnvelope(error, DOCUMENT_OPEN_ERROR_ENVELOPE_SCHEMA);
        return {
            success: false,
            error: getErrorMessage(error),
            ...(errorEnvelope ? { errorEnvelope } : {}),
        };
    }
}

const openCompleteListeners = new Set<(result: IDjvuOpenResult) => void>();
const convertCompleteListeners = new Set<(result: IDjvuConvertResult) => void>();

export const browserDjvuCapability = {
    startOpenForViewing(djvuPath, requestId) {
        const jobId = createJobId('djvu-open');
        const handle = browserDurableDjvuJobs.startOpen(jobId, requestId, () => openBrowserDjvuForViewing(djvuPath));
        void browserDurableDjvuJobs.awaitOpen(jobId).then((result) => {
            for (const listener of openCompleteListeners) {
                listener({
                    ...result,
                    requestId,
                });
            }
        });
        return Promise.resolve(handle);
    },
    releaseViewingPath(djvuPath) {
        if (isBrowserDocumentRef(djvuPath)) {
            completeBrowserDjvuOpeningLease(djvuPath);
            releaseBrowserDjvuViewingWorker(djvuPath);
        }
        return Promise.resolve();
    },
    cancelPagePreview(_requestId) {
        return Promise.resolve({ canceled: false });
    },
    ...browserDjvuTextSearchCapability,
    startConvertToPdf(djvuPath, outputPath, options) {
        const requestId = options.requestId ?? createRequestId('djvu-convert');
        const jobId: TJobId = options.jobId ?? createJobId('djvu-convert');
        const handle = browserDurableDjvuJobs.startConvert(jobId, requestId, () =>
            runBrowserDjvuConversion(
                djvuPath,
                outputPath,
                {
                    ...options,
                    jobId,
                    requestId,
                },
                undefined,
                { reportSourceText: true },
            ),
        );
        void browserDurableDjvuJobs.awaitConvert(jobId).then((result) => {
            for (const listener of convertCompleteListeners) {
                listener({
                    ...result,
                    requestId,
                });
            }
        });
        return Promise.resolve(handle);
    },
    printDjvuPath(djvuPath, options) {
        // The job id the print driver cancels and reads, as desktop names it.
        const jobId = requireJobId(`djvu-print-${options.requestId ?? createRequestId('djvu-print')}`);
        return browserDurableDjvuJobs.runPrint(jobId, () => prepareBrowserDjvuPrint(djvuPath, options, jobId));
    },
    cancel(jobId) {
        const printCanceled = cancelBrowserDjvuPrint(jobId);
        const conversion = cancelBrowserDjvuConversion(jobId);
        return Promise.resolve({ canceled: printCanceled || conversion.canceled });
    },
    getJobState(jobId) {
        return Promise.resolve(browserDurableDjvuJobs.getState(jobId));
    },
    getInfo: getBrowserDjvuInfo,
    getPageSourceInfo(djvuPath, pageNumber) {
        return withBrowserDjvuWorker(
            djvuPath,
            async (worker) => {
                const pageSizes = await getDjvuWorkerPageSizes(worker);
                const effectivePageNumber = requirePageNumber(Math.min(pageNumber, pageSizes.length), pageSizes.length);
                const pageSize = pageSizes[effectivePageNumber - 1];
                if (!pageSize) {
                    throw new RangeError(`DjVu page ${pageNumber} is outside 1..${pageSizes.length}`);
                }
                return {
                    pageCount: pageSizes.length,
                    pageNumber: effectivePageNumber,
                    pageSize,
                };
            },
            'page-source-info',
        );
    },
    getPageSizes(djvuPath) {
        return withBrowserDjvuWorker(djvuPath, (worker) => getDjvuWorkerPageSizes(worker), 'page-sizes');
    },
    renderPagePreview(djvuPath, pageNumber, options) {
        return withBrowserDjvuWorker(
            djvuPath,
            async (worker) => {
                const pageSizes = await getDjvuWorkerPageSizes(worker);
                const requestedPageNumber = requirePageNumber(pageNumber, pageSizes.length);
                const pageSize = pageSizes[requestedPageNumber - 1];
                if (!pageSize) {
                    throw new RangeError(`DjVu page ${pageNumber} is outside the document`);
                }
                return renderDjvuPagePreviewPng(
                    worker,
                    requestedPageNumber,
                    resolveDjvuPreviewTargetWidth(pageSize, options),
                    undefined,
                    options?.targetHeightPx,
                );
            },
            'preview',
        );
    },
    estimateSizes: estimateBrowserDjvuSizes,
    async cleanupTemp(tempPdfPath) {
        if (!isBrowserDocumentRef(tempPdfPath)) {
            return;
        }

        if (await browserDocumentStore.exists(tempPdfPath)) {
            await browserDocumentStore.remove(tempPdfPath);
        }
    },
    onProgress: onBrowserDjvuConversionProgress,
    onOpenComplete(listener) {
        openCompleteListeners.add(listener);
        return () => openCompleteListeners.delete(listener);
    },
    onConvertComplete(listener) {
        convertCompleteListeners.add(listener);
        return () => {
            convertCompleteListeners.delete(listener);
        };
    },
    onMenuConvertToPdf: noopUnsubscribe,
} satisfies TFeatureBrowserBindings<typeof DJVU_PLATFORM_FEATURE>;
