import { AsyncLocalStorage } from 'node:async_hooks';
import { getUnprovenNativeTerminationDetail } from '@contracts/nativeErrors';
import type { IPdfPageSize, IPdfPageSizeCallerContext, IPdfPageSizeStore } from '@electron/pdf/pdfPageSizes';
import { resolveScanCleanupRasterPageSizeStore } from '@electron/features/scan-cleanup/resolveScanCleanupRasterPageSizeStore';
import { claimScanCleanupDetectionResultStore } from '@electron/features/scan-cleanup/detectionResultStoreRegistry';
import { getActiveJobBrokerLease, type IJobBrokerRunContext } from '@electron/resources/jobBroker';
import { detectPageRasterFromPageSize } from '@evb/scan-cleanup/core/types';
import { createScanCleanupDetectionSignature } from '@contracts/scan-cleanup/createScanCleanupDetectionSignature';
import type { IScanCleanupPreviewRequest } from '@contracts/scan-cleanup/electronApiScanCleanup';
import {
    accumulateScanCleanupCanvasLeaves,
    resolveScanCleanupPreviewCanvasLeafEvidence,
} from '@evb/scan-cleanup/core/scanCleanupConversionPlan';
import {
    createScanCleanupPreviewDocumentFacts,
    type IScanCleanupPreviewDocumentFacts,
    resolveScanCleanupPreviewPageFacts,
} from '@evb/scan-cleanup/core/policy/scanCleanupPreviewPolicy';
import {
    createScanCleanupDocumentCanvasAccumulator,
    type IScanCleanupDocumentCanvasAccumulator,
} from '@evb/scan-cleanup/core/policy/documentCanvas';
import type {
    IBoundedPreviewGeometry,
    IRetainedDocument,
    IScanCleanupRasterDependencies,
} from '@electron/features/scan-cleanup/scanCleanupRasterRetentionContracts';
import { PAGE_MEASUREMENT_CACHE_MAX_ENTRIES } from '@electron/features/scan-cleanup/scanCleanupRasterRetentionContracts';
export interface IScanCleanupMeasurementProbeObserver {
    trackProbe: (probePromise: Promise<unknown>) => void;
}

const measurementProbeObserver = new AsyncLocalStorage<IScanCleanupMeasurementProbeObserver>();

export function runWithScanCleanupMeasurementProbeObserver<T>(
    observer: IScanCleanupMeasurementProbeObserver,
    work: () => Promise<T>,
): Promise<T> {
    return measurementProbeObserver.run(observer, work);
}

export function resolveScanCleanupDocumentMeasurement<TValue>(
    slot: {
        read: () => Promise<TValue> | null;
        write: (value: Promise<TValue> | null) => void;
    },
    signal: AbortSignal,
    measure: () => Promise<TValue>,
) {
    signal.throwIfAborted();
    let pending = slot.read();
    if (!pending) {
        pending = measure();
        slot.write(pending);
        const started = pending;
        measurementProbeObserver.getStore()?.trackProbe(started);
        void started.catch(() => {
            if (slot.read() === started) {
                slot.write(null);
            }
        });
    }
    const shared = pending;
    return new Promise<TValue>((resolve, reject) => {
        const onAbort = () => {
            reject(
                signal.reason instanceof Error
                    ? signal.reason
                    : new DOMException('Scan cleanup document measurement was abandoned', 'AbortError'),
            );
        };
        signal.addEventListener('abort', onAbort, { once: true });
        shared.then(resolve, reject).finally(() => signal.removeEventListener('abort', onAbort));
    });
}

export function resolveScanCleanupDocumentPageMeasurement<TValue>(
    slots: Map<number, Promise<TValue>>,
    pageNumber: number,
    signal: AbortSignal,
    measure: () => Promise<TValue>,
) {
    return resolveScanCleanupDocumentMeasurement(
        {
            read: () => {
                const pending = slots.get(pageNumber);
                if (pending !== undefined) {
                    slots.delete(pageNumber);
                    slots.set(pageNumber, pending);
                }
                return pending ?? null;
            },
            write: (value) => {
                if (value === null) {
                    slots.delete(pageNumber);
                } else {
                    slots.delete(pageNumber);
                    slots.set(pageNumber, value);
                    while (slots.size > PAGE_MEASUREMENT_CACHE_MAX_ENTRIES) {
                        const oldest = slots.keys().next().value;
                        if (oldest === undefined) {
                            break;
                        }
                        slots.delete(oldest);
                    }
                }
            },
        },
        signal,
        measure,
    );
}

export class ScanCleanupOwnerAbandonedProbeError extends Error {
    readonly originalError: unknown;

    constructor(originalError: unknown) {
        super('Scan cleanup probe owner canceled');
        this.originalError = originalError;
    }
}

export function wrapScanCleanupOwnerAbandonedError(error: unknown) {
    if (getUnprovenNativeTerminationDetail(error) !== undefined) {
        return error;
    }
    return error instanceof ScanCleanupOwnerAbandonedProbeError ? error : new ScanCleanupOwnerAbandonedProbeError(error);
}

export function unwrapScanCleanupOwnerAbandonedError(error: unknown) {
    return error instanceof ScanCleanupOwnerAbandonedProbeError ? error.originalError : error;
}

export function createScanCleanupOwnerBoundProbeLifecycle(
    documentSignal: AbortSignal,
    owner: { brokerRun?: IJobBrokerRunContext; signal: AbortSignal } | undefined,
    onOwnerAbort: () => void,
) {
    const probeBrokerRun = owner !== undefined && getActiveJobBrokerLease(owner.brokerRun) !== undefined ? owner.brokerRun : undefined;
    if (probeBrokerRun === undefined || owner === undefined) {
        return {
            probeSignal: documentSignal,
            probeBrokerRun: undefined,
            abandonedByOwner: () => false,
            cleanup: () => undefined,
        };
    }
    const probeAbort = new AbortController();
    let ownerAbandoned = false;
    const onDocumentAbort = () => {
        if (!probeAbort.signal.aborted) {
            probeAbort.abort(documentSignal.reason);
        }
    };
    const onOwnerSignalAbort = () => {
        if (!documentSignal.aborted) {
            ownerAbandoned = true;
            onOwnerAbort();
        }
        if (!probeAbort.signal.aborted) {
            probeAbort.abort(owner.signal.reason);
        }
    };
    if (documentSignal.aborted) {
        onDocumentAbort();
    } else {
        documentSignal.addEventListener('abort', onDocumentAbort, { once: true });
    }
    if (owner.signal.aborted) {
        onOwnerSignalAbort();
    } else {
        owner.signal.addEventListener('abort', onOwnerSignalAbort, { once: true });
    }
    return {
        probeSignal: probeAbort.signal,
        probeBrokerRun,
        abandonedByOwner: () => ownerAbandoned && !documentSignal.aborted,
        cleanup: () => {
            documentSignal.removeEventListener('abort', onDocumentAbort);
            owner.signal.removeEventListener('abort', onOwnerSignalAbort);
        },
    };
}

const pageSizeStoreCallerContext = new AsyncLocalStorage<IPdfPageSizeCallerContext>();

function linkCallerAbortSignal(documentSignal: AbortSignal, callerSignal: AbortSignal): { signal: AbortSignal; cleanup: () => void } {
    if (callerSignal === documentSignal) {
        return { signal: documentSignal, cleanup: () => undefined };
    }
    const controller = new AbortController();
    const onDocumentAbort = () => {
        if (!controller.signal.aborted) {
            controller.abort(documentSignal.reason);
        }
    };
    const onCallerAbort = () => {
        if (!controller.signal.aborted) {
            controller.abort(callerSignal.reason);
        }
    };
    if (documentSignal.aborted) {
        onDocumentAbort();
    } else {
        documentSignal.addEventListener('abort', onDocumentAbort, { once: true });
    }
    if (callerSignal.aborted) {
        onCallerAbort();
    } else {
        callerSignal.addEventListener('abort', onCallerAbort, { once: true });
    }
    return {
        signal: controller.signal,
        cleanup: () => {
            documentSignal.removeEventListener('abort', onDocumentAbort);
            callerSignal.removeEventListener('abort', onCallerAbort);
        },
    };
}

export async function runWithScanCleanupPageSizeCallerContext<T>(
    context: {
        documentSignal: AbortSignal;
        callerSignal: AbortSignal;
        brokerRun?: IJobBrokerRunContext;
    },
    work: () => Promise<T>,
): Promise<T> {
    const activeBrokerRun = getActiveJobBrokerLease(context.brokerRun) !== undefined ? context.brokerRun : undefined;
    const linked = linkCallerAbortSignal(context.documentSignal, context.callerSignal);
    try {
        return await pageSizeStoreCallerContext.run(
            {
                ...(activeBrokerRun === undefined ? {} : { brokerRun: activeBrokerRun }),
                signal: linked.signal,
            },
            work,
        );
    } finally {
        linked.cleanup();
    }
}

function scopePageSizeStoreForCaller(
    store: IPdfPageSizeStore,
    documentSignal: AbortSignal,
    callerSignal: AbortSignal,
    brokerRun: IJobBrokerRunContext | undefined,
): IPdfPageSizeStore {
    const runScoped = <T>(work: () => Promise<T>): Promise<T> => {
        if (documentSignal.aborted) {
            return Promise.reject(
                documentSignal.reason instanceof Error
                    ? documentSignal.reason
                    : new DOMException('Scan cleanup document measurement was abandoned', 'AbortError'),
            );
        }
        if (callerSignal.aborted) {
            return Promise.reject(
                callerSignal.reason instanceof Error
                    ? callerSignal.reason
                    : new DOMException('Scan cleanup document measurement was abandoned', 'AbortError'),
            );
        }
        return runWithScanCleanupPageSizeCallerContext(
            {
                documentSignal,
                callerSignal,
                ...(brokerRun === undefined ? {} : { brokerRun }),
            },
            work,
        );
    };
    const fork =
        store.fork === undefined ? undefined : () => scopePageSizeStoreForCaller(store.fork!(), documentSignal, callerSignal, brokerRun);
    return {
        get pageCount() {
            return store.pageCount;
        },
        get dominantImageAnalysis() {
            return store.dominantImageAnalysis;
        },
        getPage: (pageNumber) => runScoped(() => store.getPage(pageNumber)),
        readRange: (firstPageNumber, lastPageNumberExclusive) => runScoped(() => store.readRange(firstPageNumber, lastPageNumberExclusive)),
        forEachChunk: (onChunk) => runScoped(() => store.forEachChunk(onChunk)),
        close: () => store.close(),
        ...(fork === undefined ? {} : { fork }),
    };
}

export function createScanCleanupRasterMeasurements(input: {
    dependencies: IScanCleanupRasterDependencies;
    documentGenerations: WeakMap<IRetainedDocument, number>;
    disposed: () => boolean;
}) {
    const resolvePageCount = async (
        document: IRetainedDocument,
        signal: AbortSignal,
        brokerRun?: IJobBrokerRunContext,
    ): Promise<number> => {
        for (;;) {
            try {
                return await resolveScanCleanupDocumentMeasurement(
                    {
                        read: () => document.pageCount,
                        write: (value) => {
                            document.pageCount = value;
                        },
                    },
                    signal,
                    () => {
                        let startedPromise: Promise<number> | null = null;
                        const probeLifecycle = createScanCleanupOwnerBoundProbeLifecycle(
                            document.lifetime.signal,
                            { ...(brokerRun === undefined ? {} : { brokerRun }), signal },
                            () => {
                                if (startedPromise !== null && document.pageCount === startedPromise) {
                                    document.pageCount = null;
                                }
                            },
                        );
                        startedPromise = (async () => {
                            try {
                                return await input.dependencies.getPageCount(document.sourcePdfPath, {
                                    signal: probeLifecycle.probeSignal,
                                    ...(probeLifecycle.probeBrokerRun === undefined ? {} : { brokerRun: probeLifecycle.probeBrokerRun }),
                                });
                            } catch (error) {
                                if (probeLifecycle.abandonedByOwner()) {
                                    throw wrapScanCleanupOwnerAbandonedError(error);
                                }
                                throw error;
                            } finally {
                                probeLifecycle.cleanup();
                            }
                        })();
                        return startedPromise;
                    },
                );
            } catch (error) {
                if (error instanceof ScanCleanupOwnerAbandonedProbeError && !signal.aborted && !document.lifetime.signal.aborted) {
                    continue;
                }
                throw unwrapScanCleanupOwnerAbandonedError(error);
            }
        }
    };
    const observePageSize = (document: IRetainedDocument, page: IPdfPageSize) => {
        const raster = detectPageRasterFromPageSize(page);
        if (raster !== undefined) {
            document.pageGeometryDpi = Math.max(document.pageGeometryDpi ?? 0, raster.dpi);
        }
    };
    const observePageSizeStore = (document: IRetainedDocument, store: IPdfPageSizeStore): IPdfPageSizeStore => {
        const fork = store.fork === undefined ? undefined : () => observePageSizeStore(document, store.fork!());
        return {
            get pageCount() {
                return store.pageCount;
            },
            get dominantImageAnalysis() {
                return store.dominantImageAnalysis;
            },
            getPage: async (pageNumber) => {
                const page = await store.getPage(pageNumber);
                observePageSize(document, page);
                return page;
            },
            readRange: async (firstPageNumber, lastPageNumberExclusive) => {
                const pages = await store.readRange(firstPageNumber, lastPageNumberExclusive);
                for (const page of pages) {
                    observePageSize(document, page);
                }
                return pages;
            },
            forEachChunk: async (onChunk) => {
                await store.forEachChunk(async (chunk) => {
                    for (const page of chunk.pages) {
                        observePageSize(document, page);
                    }
                    await onChunk(chunk);
                });
            },
            close: () => store.close(),
            ...(fork === undefined ? {} : { fork }),
        };
    };
    const resolveBasePageSizeStore = async (
        document: IRetainedDocument,
        signal: AbortSignal,
        brokerRun?: IJobBrokerRunContext,
    ): Promise<IPdfPageSizeStore> => {
        for (;;) {
            try {
                return await resolveScanCleanupDocumentMeasurement(
                    {
                        read: () => document.pageSizeStore,
                        write: (value) => {
                            document.pageSizeStore = value;
                        },
                    },
                    signal,
                    () => {
                        let startedPromise: Promise<IPdfPageSizeStore> | null = null;
                        const probeLifecycle = createScanCleanupOwnerBoundProbeLifecycle(
                            document.lifetime.signal,
                            { ...(brokerRun === undefined ? {} : { brokerRun }), signal },
                            () => {
                                if (startedPromise !== null && document.pageSizeStore === startedPromise) {
                                    document.pageSizeStore = null;
                                }
                            },
                        );
                        startedPromise = (async () => {
                            try {
                                return await resolveScanCleanupRasterPageSizeStore({
                                    dependencies: input.dependencies,
                                    document,
                                    signal,
                                    probeSignal: probeLifecycle.probeSignal,
                                    ...(probeLifecycle.probeBrokerRun === undefined ? {} : { brokerRun: probeLifecycle.probeBrokerRun }),
                                    resolveCallerContext: () => pageSizeStoreCallerContext.getStore(),
                                    disposed: input.disposed,
                                    generation: input.documentGenerations.get(document) ?? 0,
                                    currentGeneration: () => input.documentGenerations.get(document) ?? 0,
                                    observePageSizeStore,
                                });
                            } catch (error) {
                                if (probeLifecycle.abandonedByOwner()) {
                                    throw wrapScanCleanupOwnerAbandonedError(error);
                                }
                                throw error;
                            } finally {
                                probeLifecycle.cleanup();
                            }
                        })();
                        return startedPromise;
                    },
                );
            } catch (error) {
                if (error instanceof ScanCleanupOwnerAbandonedProbeError && !signal.aborted && !document.lifetime.signal.aborted) {
                    continue;
                }
                throw unwrapScanCleanupOwnerAbandonedError(error);
            }
        }
    };
    const resolvePageSizeStore = async (
        document: IRetainedDocument,
        signal: AbortSignal,
        brokerRun?: IJobBrokerRunContext,
    ): Promise<IPdfPageSizeStore> => {
        const baseStore = await resolveBasePageSizeStore(document, signal, brokerRun);
        return scopePageSizeStoreForCaller(baseStore, document.lifetime.signal, signal, brokerRun);
    };
    return {
        resolveBasePageSizeStore,
        resolvePageCount,
        resolvePageSizeStore,
    };
}

/** Matched-canvas summaries kept per retained document. */
const PREVIEW_CANVAS_SIGNATURES_RETAINED = 4;

async function forEachDocumentPage(store: IPdfPageSizeStore, totalPages: number, visit: (page: IPdfPageSize) => void) {
    let expectedPageNumber = 1;
    await store.forEachChunk((chunk) => {
        if (chunk.pageCount !== totalPages) {
            throw new Error(
                `Scan cleanup page-size store reported ${String(chunk.pageCount)} pages for ${String(totalPages)} document pages`,
            );
        }
        for (const page of chunk.pages) {
            if (page.pageNumber !== expectedPageNumber) {
                throw new Error(
                    `Scan cleanup page-size store returned page ${String(page.pageNumber)} where page ${String(expectedPageNumber)} was expected`,
                );
            }
            visit(page);
            expectedPageNumber += 1;
        }
    });
    if (expectedPageNumber - 1 !== totalPages) {
        throw new Error(
            `Scan cleanup page-size store returned ${String(expectedPageNumber - 1)} pages for ${String(totalPages)} document pages`,
        );
    }
}

/**
 * The geometry one preview needs: the requested page and its source DPI, the
 * document's preview DPI and, for a matched preview, the canvas summary.
 * Document-wide values come from the retained document, which measures each
 * of them in one bounded pass and keeps them for later previews.
 */
export async function readBoundedPreviewGeometry(
    document: IRetainedDocument,
    store: IPdfPageSizeStore,
    totalPages: number,
    request: Pick<
        IScanCleanupPreviewRequest,
        | 'pageNumber'
        | 'layoutByPage'
        | 'options'
        | 'detectionResultStoreId'
        | 'pagePlanEvidenceByPage'
        | 'pagePlanEvidence'
        | 'documentRevision'
        | 'ownerId'
        | 'sourcePdfPath'
    >,
    signal: AbortSignal,
): Promise<IBoundedPreviewGeometry> {
    let facts: IScanCleanupPreviewDocumentFacts;
    for (;;) {
        try {
            facts = await resolveScanCleanupDocumentMeasurement<IScanCleanupPreviewDocumentFacts>(
                {
                    read: () => document.previewDocumentFacts,
                    write: (value) => {
                        document.previewDocumentFacts = value;
                    },
                },
                signal,
                async () => {
                    try {
                        const documentFacts = createScanCleanupPreviewDocumentFacts();
                        await forEachDocumentPage(store, totalPages, (page) => documentFacts.add(page));
                        return documentFacts.seal();
                    } catch (error) {
                        if (signal.aborted && !document.lifetime.signal.aborted) {
                            throw wrapScanCleanupOwnerAbandonedError(error);
                        }
                        throw error;
                    }
                },
            );
            break;
        } catch (error) {
            if (error instanceof ScanCleanupOwnerAbandonedProbeError && !signal.aborted && !document.lifetime.signal.aborted) {
                continue;
            }
            throw unwrapScanCleanupOwnerAbandonedError(error);
        }
    }
    const accumulator = request.options.matchPageSize
        ? await resolvePreviewCanvas(document, store, totalPages, request, signal)
        : createScanCleanupDocumentCanvasAccumulator();
    const pageSize = request.pageNumber >= 1 && request.pageNumber <= totalPages ? await store.getPage(request.pageNumber) : undefined;
    return {
        accumulator,
        pageSize,
        ...resolveScanCleanupPreviewPageFacts(facts, pageSize),
    };
}

function resolvePreviewCanvas(
    document: IRetainedDocument,
    store: IPdfPageSizeStore,
    totalPages: number,
    request: Pick<
        IScanCleanupPreviewRequest,
        | 'layoutByPage'
        | 'options'
        | 'detectionResultStoreId'
        | 'pagePlanEvidenceByPage'
        | 'pagePlanEvidence'
        | 'documentRevision'
        | 'ownerId'
        | 'sourcePdfPath'
    >,
    signal: AbortSignal,
) {
    // The store owns every leaf's page view and layout, as it does for export.
    // The accumulator is retained under this signature, so it reads exactly
    // the evidence the signature names.
    const storeId = request.detectionResultStoreId ?? null;
    const leafEvidence = resolveScanCleanupPreviewCanvasLeafEvidence(request, storeId !== null);
    const signature = JSON.stringify([
        request.options,
        request.layoutByPage ?? null,
        storeId,
        leafEvidence.pagePlanEvidenceByPage ?? null,
        leafEvidence.pagePlanEvidence ?? null,
    ]);
    const canvases = document.previewCanvasBySignature;
    const retained = canvases.get(signature);
    if (retained !== undefined) {
        // Map order is the recency order.
        canvases.delete(signature);
        canvases.set(signature, retained);
    }
    return resolveScanCleanupDocumentMeasurement<IScanCleanupDocumentCanvasAccumulator>(
        {
            read: () => canvases.get(signature) ?? null,
            write: (value) => {
                if (value === null) {
                    canvases.delete(signature);
                    return;
                }
                canvases.set(signature, value);
                while (canvases.size > PREVIEW_CANVAS_SIGNATURES_RETAINED) {
                    canvases.delete(canvases.keys().next().value!);
                }
            },
        },
        signal,
        async () => {
            const lease =
                storeId === null
                    ? null
                    : claimScanCleanupDetectionResultStore(storeId, {
                          detectionSignature: createScanCleanupDetectionSignature(request.options),
                          documentRevision: request.documentRevision,
                          ownerId: request.ownerId,
                          sourcePdfPath: request.sourcePdfPath,
                      });
            try {
                const accumulator = createScanCleanupDocumentCanvasAccumulator();
                let expectedPageNumber = 1;
                await store.forEachChunk(async (chunk) => {
                    signal.throwIfAborted();
                    if (chunk.pageCount !== totalPages) {
                        throw new Error(
                            `Scan cleanup page-size store returned ${String(chunk.pageCount)} pages for ${String(totalPages)} document pages`,
                        );
                    }
                    for (const measuredPage of chunk.pages) {
                        if (measuredPage.pageNumber !== expectedPageNumber) {
                            throw new Error(
                                `Scan cleanup page-size store returned page ${String(measuredPage.pageNumber)} where page ${String(expectedPageNumber)} was expected`,
                            );
                        }
                        expectedPageNumber += 1;
                    }
                    await accumulateScanCleanupCanvasLeaves(accumulator, chunk.pages, leafEvidence, lease?.resultStore, signal);
                });
                if (expectedPageNumber - 1 !== totalPages) {
                    throw new Error(
                        `Scan cleanup page-size store returned ${String(expectedPageNumber - 1)} pages for ${String(totalPages)} document pages`,
                    );
                }
                return accumulator;
            } finally {
                await lease?.release();
            }
        },
    );
}
