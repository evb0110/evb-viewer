import { isAbortError } from '@contracts/isAbortError';
import { getErrorMessage } from '@app/utils/error';
import { uniq } from 'es-toolkit/array';
import type { IDjvuConvertOptions, IDjvuInfo, IDjvuProgress, IDjvuSizeEstimate } from '@contracts/electronApiDjvu';
import type { TDocumentRevisionToken } from '@contracts/documentRevision';
import type { TDocumentRef } from '@contracts/documentRef';
import { storeEngineResult } from '@contracts/engine';
import { createJobId, type TJobId } from '@contracts/shared';
import { browserDocumentStore, isBrowserDocumentRef } from '@app/platform/browserDocumentStore';
import type { IDjvuWorker } from '@app/platform/browser-api/browserDjvuWorkerClient';
import { createDjvuWorkerFromPath, getDjvuWorkerPageSizes } from '@app/platform/browser-api/createDjvuWorkerFromPath';
import { detectBrowserDjvuHasText } from '@app/platform/browser-api/detectBrowserDjvuHasText';
import { yieldToBrowser } from '@app/utils/yieldToBrowser';
import { BrowserLogger } from '@app/utils/browserLogger';
import { type IExpectedOutcome, type TExpectedOutcomeCode, getFailureReceipt } from '@contracts/diagnostics/failureReceipt';
import { PdfCombineCapabilityError } from '@contracts/pdfCombineErrors';
import { getRawElectronPlatformApi } from '@app/utils/electronPlatformBridge';
import { DjvuCanceledError, renderDjvuPage } from '@app/platform/browser-api/browserDjvuRasterizer';
import { runBrowserEngine } from './runBrowserEngine';

const DJVU_DIRECT_PDF_JPEG_QUALITY = 0.92;
const DJVU_ESTIMATE_PRESETS = [1, 2, 4] as const;
const DJVU_ESTIMATE_SAMPLE_PAGES = 3;

type TBrowserDjvuBoundaryOperation =
    'convert' | 'estimate' | 'info' | 'open' | 'page-source-info' | 'page-sizes' | 'preview' | 'text-search' | 'worker';

function createBrowserDjvuExpectedOutcome(code: TExpectedOutcomeCode): IExpectedOutcome {
    return {
        kind: 'expected',
        code,
    };
}

function classifyBrowserDjvuExpectedOutcome(error: unknown): IExpectedOutcome | undefined {
    if (error instanceof DjvuCanceledError || isAbortError(error)) {
        return createBrowserDjvuExpectedOutcome('canceled');
    }

    if (error instanceof PdfCombineCapabilityError && error.code === 'native-unavailable') {
        return createBrowserDjvuExpectedOutcome('temporarily-unavailable');
    }

    if (error instanceof Error && 'code' in error && error.code === 'too-large') {
        return createBrowserDjvuExpectedOutcome('validation-rejected');
    }

    if (error instanceof Error && getErrorMessage(error).trim().toLowerCase() === 'djvu conversion canceled') {
        return createBrowserDjvuExpectedOutcome('canceled');
    }
    return undefined;
}

function hasNativeDjvuBridge() {
    const electronApi = getRawElectronPlatformApi() as { djvu?: unknown } | undefined;
    const djvu = electronApi?.djvu;
    if (!djvu || typeof djvu !== 'object') {
        return false;
    }

    const bridge = djvu as Record<string, unknown>;
    return ['getInfo', 'getPageSizes', 'estimateSizes', 'renderPagePreview', 'searchText'].every(
        (method) => typeof bridge[method] === 'function',
    );
}

export function assertBrowserDjvuSource(path: TDocumentRef, operation: TBrowserDjvuBoundaryOperation) {
    if (isBrowserDocumentRef(path)) {
        return;
    }

    // Conversion accepts only browser documents.
    // Other browser DjVu capabilities may retain their desktop compatibility
    // worker when a native bridge exists, but they must refuse the path before
    // any file read when that bridge is absent.
    if (operation === 'convert' || !hasNativeDjvuBridge()) {
        const operationDescription = operation === 'convert' ? 'conversion' : `${operation} worker access`;
        throw new PdfCombineCapabilityError(
            'native-unavailable',
            `Native DjVu ${operationDescription} capability is unavailable for desktop path: ${path}`,
            { operation: `djvu-${operation}` },
        );
    }
}

async function publishPdf(outputPath: TDocumentRef, token: TDocumentRevisionToken, pdf: Blob, signal: AbortSignal) {
    const { saveHandle, saveName } = await browserDocumentStore.getSaveTarget(outputPath);
    signal.throwIfAborted();
    if (!saveHandle) {
        // No file has it, so it stays unsaved and recoverable until the workspace has its own copy.
        await browserDocumentStore.write(outputPath, pdf, { expectedDocumentRevisionToken: token });
        // Keep the output classification until the workspace opens this copy.
        await browserDocumentStore.setRetention(outputPath, 'durable');
        return;
    }
    await browserDocumentStore.assertDocumentRevisionCurrent(outputPath, token);
    const writable = await saveHandle.createWritable();
    try {
        signal.throwIfAborted();
        await writable.write(pdf);
        signal.throwIfAborted();
        await browserDocumentStore.assertDocumentRevisionCurrent(outputPath, token);
        await writable.close();
    } catch (error) {
        await writable.abort().catch(() => undefined);
        throw error;
    }
    // Attaching a durable entry persists its handle before the first reopen.
    await browserDocumentStore.setRetention(outputPath, 'durable');
    try {
        await browserDocumentStore.replaceWithHandleBackedDocument(outputPath, { fileSize: pdf.size, saveHandle, saveName });
    } catch (error) {
        await browserDocumentStore.setRetention(outputPath, 'transient').catch(() => undefined);
        throw error;
    }
    browserDocumentStore.unload(outputPath);
}

const progressListeners = new Set<(progress: IDjvuProgress) => void>();
const activeJobs = new Map<string, AbortController>();

function emitProgress(progress: IDjvuProgress) {
    progressListeners.forEach((listener) => {
        listener(progress);
    });
}

export async function withBrowserDjvuWorker<T>(
    djvuPath: TDocumentRef,
    run: (worker: IDjvuWorker) => Promise<T>,
    operation: TBrowserDjvuBoundaryOperation = 'worker',
) {
    assertBrowserDjvuSource(djvuPath, operation);
    const worker = await createDjvuWorkerFromPath(djvuPath);
    try {
        return await run(worker);
    } finally {
        worker.terminate();
    }
}

function pickSamplePageNumbers(pageCount: number, maxSamples: number) {
    if (pageCount <= 0) {
        return [];
    }

    const candidates = [1, Math.ceil(pageCount / 2), pageCount];

    return uniq(candidates).slice(0, maxSamples);
}

export async function getBrowserDjvuInfo(djvuPath: TDocumentRef): Promise<IDjvuInfo> {
    return withBrowserDjvuWorker(
        djvuPath,
        async (worker) => {
            const pageSizes = await getDjvuWorkerPageSizes(worker);
            const [contents, metadata] = await Promise.all([worker.getOutline().catch(() => null), worker.getMetadata().catch(() => ({}))]);
            return {
                pageCount: pageSizes.length,
                sourceDpi: pageSizes[0]?.dpi ?? 300,
                hasBookmarks: Boolean(contents && contents.length > 0),
                hasText: await detectBrowserDjvuHasText(djvuPath, worker, pageSizes.length),
                metadata,
            };
        },
        'info',
    );
}

export async function estimateBrowserDjvuSizes(djvuPath: TDocumentRef): Promise<IDjvuSizeEstimate[]> {
    return withBrowserDjvuWorker(
        djvuPath,
        async (worker) => {
            const pageSizes = await getDjvuWorkerPageSizes(worker);
            const pageCount = pageSizes.length;
            const sourceDpi = pageSizes[0]?.dpi ?? 300;
            const samplePages = pickSamplePageNumbers(pageCount, DJVU_ESTIMATE_SAMPLE_PAGES);

            return Promise.all(
                DJVU_ESTIMATE_PRESETS.map(async (subsample) => {
                    let estimatedBytes = 0;

                    if (samplePages.length > 0) {
                        let sampleBytes = 0;
                        for (const pageNumber of samplePages) {
                            const renderedPage = await renderDjvuPage(
                                worker,
                                pageNumber,
                                pageSizes[pageNumber - 1]?.dpi ?? sourceDpi,
                                subsample,
                                DJVU_DIRECT_PDF_JPEG_QUALITY,
                            );
                            sampleBytes += renderedPage.bytes.byteLength;
                            await yieldToBrowser();
                        }

                        estimatedBytes = Math.round((sampleBytes / samplePages.length) * pageCount);
                    }

                    await yieldToBrowser();

                    return {
                        subsample,
                        label: '',
                        description: '',
                        resultingDpi: Math.max(1, Math.round(sourceDpi / subsample)),
                        estimatedBytes,
                    } satisfies IDjvuSizeEstimate;
                }),
            );
        },
        'estimate',
    );
}

/**
 * Converts a DjVu to PDF. `pageNumbers` writes only those source pages, in
 * that order, as printing a selection does; without it every page is written.
 */
export async function runBrowserDjvuConversion(
    djvuPath: TDocumentRef,
    outputPath: TDocumentRef,
    options: IDjvuConvertOptions,
    pageNumbers?: readonly number[],
    // Only a caller that presents the source-text notice pays for the page scan.
    { reportSourceText = false }: { reportSourceText?: boolean } = {},
) {
    const jobId: TJobId = options.jobId ?? createJobId('djvu-convert');
    const controller = new AbortController();
    const { signal } = controller;
    activeJobs.set(jobId, controller);
    // The caller's job runner keeps only progress that names its request.
    const reportProgress = (phase: IDjvuProgress['phase'], percent: number) =>
        emitProgress({
            jobId,
            ...(options.requestId ? { requestId: options.requestId } : {}),
            documentRef: djvuPath,
            phase,
            percent,
        });

    try {
        assertBrowserDjvuSource(djvuPath, 'convert');
        if (!isBrowserDocumentRef(outputPath)) {
            return {
                success: false as const,
                jobId,
                error: 'Invalid browser DjVu output target',
                expected: createBrowserDjvuExpectedOutcome('validation-rejected'),
            };
        }

        reportProgress('loading', 0);
        const { token: destinationToken } = await browserDocumentStore.getDocumentRevision(outputPath);
        const { blob, token } = await browserDocumentStore.readableRevision(djvuPath);
        // The viewer already admits indirect files against the index digest and
        // reads the page table used to display the converted PDF at native scale.
        let components: Array<{ id: string; file: File }> = [];
        const worker = await createDjvuWorkerFromPath(djvuPath, {
            signal,
            priority: 'batch',
            onIndirectComponents: (files) => {
                components = files;
            },
        });
        const pageSizes = await getDjvuWorkerPageSizes(worker).finally(() => worker.terminate());
        const selected =
            pageNumbers && uniq(pageNumbers.filter((page) => Number.isSafeInteger(page) && page >= 1 && page <= pageSizes.length));
        if (selected?.length === 0 || pageSizes.length === 0) {
            return {
                success: false as const,
                jobId,
                error: 'No DjVu pages are selected',
                expected: createBrowserDjvuExpectedOutcome('validation-rejected'),
            };
        }
        reportProgress('converting', 0);
        const { report, output, hold } = await runBrowserEngine<'djvu-to-pdf'>(
            {
                kind: 'djvu-to-pdf',
                options: {
                    ...(selected ? { pageNumbers: selected } : {}),
                    pdfStrategy: options.pdfStrategy ?? 'direct',
                    subsample: options.subsample ?? 1,
                    preserveBookmarks: options.preserveBookmarks !== false,
                    reportSourceText,
                    components: components.map(({ id }) => id),
                },
            },
            [blob, ...components.map(({ file }) => file)],
            {
                signal,
                onProgress: (done, total) => reportProgress('converting', Math.round((done * 98) / total)),
                hold: true,
            },
        );
        await storeEngineResult(hold, signal, async () => {
            if (!output) {
                throw new Error('DjVu conversion did not produce a PDF');
            }
            signal.throwIfAborted();
            await browserDocumentStore.assertDocumentRevisionCurrent(djvuPath, token);
            reportProgress('assembling', 99);
            await publishPdf(outputPath, destinationToken, output, signal);
        });
        await hold?.release({ stored: outputPath });
        reportProgress('assembling', 100);
        return {
            success: true as const,
            pdfPath: outputPath,
            jobId,
            pageSizes: selected ? selected.map((page) => pageSizes[page - 1]!) : pageSizes,
            ...(report.sourceTextNotPreserved ? { notice: 'source-text-not-preserved' as const } : {}),
        };
    } catch (error) {
        const expected = classifyBrowserDjvuExpectedOutcome(error);
        if (expected !== undefined) {
            return {
                success: false as const,
                jobId,
                error: error instanceof Error ? getErrorMessage(error) : 'DjVu conversion failed',
                expected,
            };
        }

        const failure =
            getFailureReceipt(error) ??
            BrowserLogger.error('djvu-browser', 'DjVu conversion failed', error, { code: 'RENDERER_DJVU_OPERATION_FAILED' });
        return {
            success: false as const,
            jobId,
            error: error instanceof Error ? getErrorMessage(error) : 'DjVu conversion failed',
            failure,
        };
    } finally {
        activeJobs.delete(jobId);
    }
}

export function cancelBrowserDjvuConversion(jobId: string) {
    const job = activeJobs.get(jobId);
    if (!job) {
        return { canceled: false };
    }

    job.abort();
    activeJobs.delete(jobId);
    return { canceled: true };
}

export function onBrowserDjvuConversionProgress(callback: (progress: IDjvuProgress) => void) {
    progressListeners.add(callback);
    return () => {
        progressListeners.delete(callback);
    };
}
