import { vi } from 'vitest';
import type { TDocumentRef } from '@contracts/documentRef';
import { requireDocumentRevisionToken, type IDocumentRevisionInfo, type TDocumentRevisionToken } from '@contracts/documentRevision';
import { createStaleRevisionError } from '@contracts/documentMutationErrors';
import type { IPdfPageImageOptions, IPdfViewerDataOptions } from '@contracts/documentsPlatformFeatureNativePageSchemas';
import type { TPdfPageImageRequest, TPdfPageImageResult } from '@contracts/pdfPageImage';
import type { TPdfViewerData, TPdfViewerQuery } from '@contracts/pdfViewerData';
import { requireEpochMs } from '@contracts/timestamps';
import type { IPdfDocument, IPdfPage } from '@app/types/pdfDocument';
import type { ILoadBrowserPdfDocumentOptions } from '@app/platform/browser-api/loadBrowserPdfDocument';
import { openPdfEngineDocument } from '@app/modules/pdf-viewer/engine/pdf-document-source/createPdfEngineDocument';

export interface IMockPdfPageSpec {
    /** Viewport width at scale 1 (after rotation and userUnit). Default: 100. */
    readonly width?: number;
    /** Viewport height at scale 1 (after rotation and userUnit). Default: 200. */
    readonly height?: number;
    /** Explicit raw PDF viewBox `[x0, y0, x1, y1]`. Derived from `width`/`height` when omitted. */
    readonly view?: readonly [number, number, number, number];
    readonly rotation?: 0 | 90 | 180 | 270;
    readonly userUnit?: number;
    readonly hasAnnotations?: boolean;
    readonly hasStructure?: boolean;
    readonly stampSize?: { readonly width: number; readonly height: number };
}

export interface IMockPdfDocumentSpec {
    readonly pageCount?: number;
    readonly page?: (pageNumber: number) => IMockPdfPageSpec;
    readonly hasLabels?: boolean;
    readonly hasDestinations?: boolean;
}

export interface IMockRustQueryContext {
    readonly path: TDocumentRef;
    readonly expectedDocumentRevisionToken: TDocumentRevisionToken;
    readonly signal?: AbortSignal | undefined;
    readonly defaultResolve: () => TPdfViewerData;
}

export interface IMockRustPageImageContext {
    readonly path: TDocumentRef;
    readonly expectedDocumentRevisionToken: TDocumentRevisionToken;
    readonly signal?: AbortSignal | undefined;
    readonly defaultResolve: () => TPdfPageImageResult;
}

export interface IMockRustPdfDocumentConfig extends IMockPdfDocumentSpec {
    readonly revision: TDocumentRevisionToken;
    readonly onQuery?: (query: TPdfViewerQuery, context: IMockRustQueryContext) => Promise<TPdfViewerData> | TPdfViewerData;
    readonly onPageImage?: (
        request: TPdfPageImageRequest,
        context: IMockRustPageImageContext,
    ) => Promise<TPdfPageImageResult> | TPdfPageImageResult;
}

interface IStoredRustDocumentEntry {
    config: IMockRustPdfDocumentConfig;
    contentRevision: number;
}

function createAbortError(signal?: AbortSignal) {
    if (signal?.reason instanceof Error) {
        return signal.reason;
    }
    return new DOMException('The operation was aborted.', 'AbortError');
}

function resolvePageView(spec: IMockPdfPageSpec): [number, number, number, number] {
    if (spec.view) {
        return [...spec.view];
    }
    const rotation = spec.rotation ?? 0;
    const userUnit = spec.userUnit ?? 1;
    const width = spec.width ?? 100;
    const height = spec.height ?? 200;
    const swapsAxes = rotation === 90 || rotation === 270;
    const rawWidth = (swapsAxes ? height : width) / userUnit;
    const rawHeight = (swapsAxes ? width : height) / userUnit;
    return [0, 0, rawWidth, rawHeight];
}

export function buildMockPdfPageData(pageNumber: number, spec: IMockPdfPageSpec = {}): Extract<TPdfViewerData, { kind: 'page' }> {
    return {
        kind: 'page',
        pageNumber,
        ref: { num: pageNumber, gen: 0 },
        view: resolvePageView(spec),
        rotation: spec.rotation ?? 0,
        userUnit: spec.userUnit ?? 1,
        hasAnnotations: spec.hasAnnotations ?? false,
        hasStructure: spec.hasStructure ?? false,
    };
}

export function resolveMockPdfViewerData(query: TPdfViewerQuery, spec: IMockPdfDocumentSpec = {}): TPdfViewerData {
    const pageCount = spec.pageCount ?? 1;
    switch (query.kind) {
        case 'document':
            return {
                kind: 'document',
                pageCount,
                hasLabels: spec.hasLabels ?? false,
                hasDestinations: spec.hasDestinations ?? false,
            };
        case 'page':
            return buildMockPdfPageData(query.pageNumber, spec.page?.(query.pageNumber));
        case 'text':
            return {
                kind: 'text',
                content: {
                    items: [],
                    styles: {},
                    lang: null,
                },
            };
        case 'annotations':
            return {
                kind: 'annotations',
                annotations: [],
            };
        case 'structure':
            return {
                kind: 'structure',
                tree: null,
            };
        case 'sourceDpi':
            return {
                kind: 'sourceDpi',
                dpi: null,
            };
        case 'stampSize': {
            const stampSize = spec.page?.(query.pageNumber)?.stampSize ?? { width: 4, height: 4 };
            return {
                kind: 'stampSize',
                width: stampSize.width,
                height: stampSize.height,
            };
        }
        case 'labels':
            return {
                kind: 'labels',
                labels: null,
            };
        case 'labelRanges':
            return {
                kind: 'labelRanges',
                ranges: null,
            };
        case 'destination':
            return {
                kind: 'destination',
                destination: null,
            };
        case 'pageIndex':
            return {
                kind: 'pageIndex',
                pageIndex: null,
            };
    }
}

function defaultPageImageResult(request: TPdfPageImageRequest): TPdfPageImageResult {
    return { pixels: new Uint8Array(request.width * request.height * 4) };
}

/**
 * Revision-bound mock of Electron/Rust document queries (`getDocumentRevision`,
 * `getPdfViewerData`, `getPdfPageImage`) exercising the real `pdfDocumentSource`
 * and `createPdfEngineDocument` stack.
 */
export function createMockRustPdfDocuments() {
    const documents = new Map<TDocumentRef, IStoredRustDocumentEntry>();
    let revisionCounter = 0;

    function nextAutoRevision(path: TDocumentRef) {
        revisionCounter += 1;
        return requireDocumentRevisionToken(`drt1:rust-${revisionCounter}:${path}`);
    }

    function ensureEntry(path: TDocumentRef): IStoredRustDocumentEntry {
        const existing = documents.get(path);
        if (existing) {
            return existing;
        }
        const entry: IStoredRustDocumentEntry = {
            config: {
                revision: nextAutoRevision(path),
                pageCount: 1,
            },
            contentRevision: 1,
        };
        documents.set(path, entry);
        return entry;
    }

    function setDocument(path: TDocumentRef, config: Omit<IMockRustPdfDocumentConfig, 'revision'> & { revision?: TDocumentRevisionToken }) {
        const previous = documents.get(path);
        const revision = config.revision ?? nextAutoRevision(path);
        const entry: IStoredRustDocumentEntry = {
            config: {
                ...config,
                revision,
            },
            contentRevision: (previous?.contentRevision ?? 0) + 1,
        };
        documents.set(path, entry);
        return revision;
    }

    function advanceRevision(
        path: TDocumentRef,
        nextRevision: TDocumentRevisionToken,
        updates?: Partial<Omit<IMockRustPdfDocumentConfig, 'revision'>>,
    ) {
        const current = ensureEntry(path);
        const entry: IStoredRustDocumentEntry = {
            config: {
                ...current.config,
                ...updates,
                revision: nextRevision,
            },
            contentRevision: current.contentRevision + 1,
        };
        documents.set(path, entry);
        return nextRevision;
    }

    function assertRevisionMatches(path: TDocumentRef, expectedDocumentRevisionToken: TDocumentRevisionToken) {
        const entry = documents.get(path);
        if (!entry) {
            throw new Error(`No mock Rust PDF document registered for ${path}`);
        }
        if (entry.config.revision !== expectedDocumentRevisionToken) {
            throw createStaleRevisionError({
                documentRef: path,
                expectedRevision: expectedDocumentRevisionToken,
                actualRevision: entry.config.revision,
            });
        }
        return entry;
    }

    const getDocumentRevision = vi.fn(async (path: TDocumentRef): Promise<IDocumentRevisionInfo> => {
        const entry = ensureEntry(path);
        return {
            version: 1,
            token: entry.config.revision,
            documentRef: path,
            authority: 'electron-working-copy',
            contentRevision: entry.contentRevision,
            mintedAt: requireEpochMs(1_700_000_000_000 + entry.contentRevision),
        };
    });

    const getPdfViewerData = vi.fn(async (path: TDocumentRef, options: IPdfViewerDataOptions): Promise<TPdfViewerData> => {
        if (options.signal?.aborted) {
            throw createAbortError(options.signal);
        }
        const entry = assertRevisionMatches(path, options.expectedDocumentRevisionToken);
        const defaultResolve = () => resolveMockPdfViewerData(options.query, entry.config);
        if (entry.config.onQuery) {
            return entry.config.onQuery(options.query, {
                path,
                expectedDocumentRevisionToken: options.expectedDocumentRevisionToken,
                signal: options.signal,
                defaultResolve,
            });
        }
        return defaultResolve();
    });

    const getPdfPageImage = vi.fn(async (path: TDocumentRef, options: IPdfPageImageOptions): Promise<TPdfPageImageResult> => {
        if (options.signal?.aborted) {
            throw createAbortError(options.signal);
        }
        const entry = assertRevisionMatches(path, options.expectedDocumentRevisionToken);
        const defaultResolve = () => defaultPageImageResult(options.request);
        if (entry.config.onPageImage) {
            return entry.config.onPageImage(options.request, {
                path,
                expectedDocumentRevisionToken: options.expectedDocumentRevisionToken,
                signal: options.signal,
                defaultResolve,
            });
        }
        return defaultResolve();
    });

    function countQueries(kind?: TPdfViewerQuery['kind']) {
        return getPdfViewerData.mock.calls.filter(([, options]) => kind === undefined || options.query.kind === kind).length;
    }

    function reset() {
        documents.clear();
        revisionCounter = 0;
        getDocumentRevision.mockClear();
        getPdfViewerData.mockClear();
        getPdfPageImage.mockClear();
    }

    return {
        setDocument,
        advanceRevision,
        getDocumentRevision,
        getPdfViewerData,
        getPdfPageImage,
        countQueries,
        reset,
    };
}

export interface IMockBrowserPdfOpenPlan extends IMockPdfDocumentSpec {
    readonly onQuery?: (
        query: TPdfViewerQuery,
        context: {
            readonly signal: AbortSignal;
            readonly defaultResolve: () => TPdfViewerData;
        },
    ) => Promise<TPdfViewerData> | TPdfViewerData;
    readonly onPageImage?: (
        request: TPdfPageImageRequest,
        context: {
            readonly signal: AbortSignal;
            readonly defaultResolve: () => TPdfPageImageResult;
        },
    ) => Promise<TPdfPageImageResult> | TPdfPageImageResult;
    readonly onDestroy?: (originalDestroy: () => Promise<void>) => Promise<void>;
    readonly onDocumentCleanup?: (originalCleanup: () => Promise<void>) => Promise<void>;
    readonly onPageCleanup?: (pageNumber: number, originalCleanup: () => void) => void;
    /** When true, a deferred open stays pending even after `options.signal` aborts until manually settled. */
    readonly ignoreAbort?: boolean;
}

export interface IMockBrowserPdfOpenHandle {
    readonly document: IPdfDocument | null;
    readonly signal: AbortSignal | null;
    readonly destroySpy: ReturnType<typeof vi.fn<() => Promise<void>>>;
    readonly cleanupSpy: ReturnType<typeof vi.fn<() => Promise<void>>>;
    readonly getPageSpy: ReturnType<typeof vi.fn<(pageNumber: number) => Promise<IPdfPage>>>;
    readonly pageCleanupSpies: Map<number, ReturnType<typeof vi.fn<() => void>>>;
    triggerRangeReadFailure: (error: Error) => void;
}

export interface IMockBrowserPdfDeferredOpenHandle extends IMockBrowserPdfOpenHandle {
    settle: () => void;
    reject: (error: Error) => void;
}

interface IQueuedBrowserOpen {
    readonly plan: IMockBrowserPdfOpenPlan;
    readonly gate?: Promise<void>;
    readonly rejectError?: Error;
    readonly triggerRangeReadFailureOnReject?: boolean;
    readonly attach: (state: {
        document?: IPdfDocument;
        signal: AbortSignal | undefined;
        controller: AbortController;
        onRangeReadFailure: ((error: Error) => void) | undefined;
    }) => void;
    readonly handle: IMockBrowserPdfOpenHandle;
}

function createOpenHandle(): {
    handle: IMockBrowserPdfOpenHandle;
    bindRuntime: (state: {
        document?: IPdfDocument;
        signal: AbortSignal | undefined;
        controller: AbortController;
        onRangeReadFailure: ((error: Error) => void) | undefined;
    }) => void;
} {
    let boundDocument: IPdfDocument | null = null;
    let boundSignal: AbortSignal | null = null;
    let boundController: AbortController | null = null;
    let boundRangeFailure: ((error: Error) => void) | undefined;
    const destroySpy = vi.fn<() => Promise<void>>(async () => undefined);
    const cleanupSpy = vi.fn<() => Promise<void>>(async () => undefined);
    const getPageSpy = vi.fn<(pageNumber: number) => Promise<IPdfPage>>();
    const pageCleanupSpies = new Map<number, ReturnType<typeof vi.fn<() => void>>>();

    const handle: IMockBrowserPdfOpenHandle = {
        get document() {
            return boundDocument;
        },
        get signal() {
            return boundSignal;
        },
        destroySpy,
        cleanupSpy,
        getPageSpy,
        pageCleanupSpies,
        triggerRangeReadFailure(error: Error) {
            boundRangeFailure?.(error);
            boundController?.abort(error);
        },
    };

    return {
        handle,
        bindRuntime(state) {
            if (state.document) {
                boundDocument = state.document;
            }
            boundSignal = state.signal ?? null;
            boundController = state.controller;
            boundRangeFailure = state.onRangeReadFailure;
        },
    };
}

function instrumentEngineDocument(document: IPdfDocument, plan: IMockBrowserPdfOpenPlan, handle: IMockBrowserPdfOpenHandle): IPdfDocument {
    const originalDestroy = document.loadingTask.destroy.bind(document.loadingTask);
    const originalCleanup = document.cleanup.bind(document);
    const originalGetPage = document.getPage.bind(document);
    const instrumentedPages = new WeakSet<IPdfPage>();

    handle.destroySpy.mockImplementation(() => (plan.onDestroy ? plan.onDestroy(originalDestroy) : originalDestroy()));
    handle.cleanupSpy.mockImplementation(() => (plan.onDocumentCleanup ? plan.onDocumentCleanup(originalCleanup) : originalCleanup()));
    handle.getPageSpy.mockImplementation(async (pageNumber: number) => {
        const page = await originalGetPage(pageNumber);
        if (!instrumentedPages.has(page)) {
            instrumentedPages.add(page);
            const originalPageCleanup = page.cleanup.bind(page);
            const pageCleanupSpy = vi.fn<() => void>(() => {
                if (plan.onPageCleanup) {
                    plan.onPageCleanup(pageNumber, originalPageCleanup);
                    return;
                }
                originalPageCleanup();
            });
            page.cleanup = pageCleanupSpy;
            handle.pageCleanupSpies.set(pageNumber, pageCleanupSpy);
        }
        return page;
    });

    return {
        ...document,
        get destroyed() {
            return document.destroyed === true;
        },
        loadingTask: {
            destroy: () => handle.destroySpy(),
        },
        cleanup: () => handle.cleanupSpy(),
        getPage: (pageNumber: number) => handle.getPageSpy(pageNumber),
    };
}

/**
 * Mock of `@app/platform/browser-api/public.loadBrowserPdfDocument` backed by
 * the real `openPdfEngineDocument` / `createPdfEngineDocument` engine adapter.
 */
export function createMockBrowserPdfLoader() {
    let defaultPlan: IMockBrowserPdfOpenPlan = { pageCount: 1 };
    const queue: IQueuedBrowserOpen[] = [];
    const openedHandles: IMockBrowserPdfOpenHandle[] = [];

    function enqueueOpen(plan: IMockBrowserPdfOpenPlan = {}): IMockBrowserPdfOpenHandle {
        const { handle, bindRuntime } = createOpenHandle();
        queue.push({
            plan,
            attach: bindRuntime,
            handle,
        });
        return handle;
    }

    function enqueueDeferredOpen(plan: IMockBrowserPdfOpenPlan = {}): IMockBrowserPdfDeferredOpenHandle {
        const gate = Promise.withResolvers<void>();
        const { handle, bindRuntime } = createOpenHandle();
        queue.push({
            plan,
            gate: gate.promise,
            attach: bindRuntime,
            handle,
        });
        return Object.assign(handle, {
            settle: () => gate.resolve(),
            reject: (error: Error) => gate.reject(error),
        });
    }

    function enqueueRejectedOpen(error: Error, options?: { triggerRangeReadFailure?: boolean }) {
        const { handle, bindRuntime } = createOpenHandle();
        queue.push({
            plan: {},
            rejectError: error,
            triggerRangeReadFailureOnReject: options?.triggerRangeReadFailure === true,
            attach: bindRuntime,
            handle,
        });
        return handle;
    }

    function setDefaultOpen(plan: IMockBrowserPdfOpenPlan) {
        defaultPlan = plan;
    }

    const loadBrowserPdfDocument = vi.fn(
        async (_stored: string | Blob, options: ILoadBrowserPdfDocumentOptions = {}): Promise<IPdfDocument> => {
            const queued = queue.shift();
            const plan = queued?.plan ?? defaultPlan;
            const fallback = queued ? null : createOpenHandle();
            const handle = queued?.handle ?? fallback!.handle;
            const bindRuntime = queued?.attach ?? fallback!.bindRuntime;
            openedHandles.push(handle);

            const controller = new AbortController();
            const { signal } = controller;
            const onCallerAbort = () => controller.abort(options.signal?.reason);
            if (!plan.ignoreAbort) {
                options.signal?.throwIfAborted();
                options.signal?.addEventListener('abort', onCallerAbort, { once: true, signal });
            }
            bindRuntime({
                signal: options.signal,
                controller,
                onRangeReadFailure: options.onRangeReadFailure,
            });

            if (queued?.rejectError) {
                if (queued.triggerRangeReadFailureOnReject && !signal.aborted) {
                    options.onRangeReadFailure?.(queued.rejectError);
                    controller.abort(queued.rejectError);
                }
                throw queued.rejectError;
            }

            if (queued?.gate) {
                if (plan.ignoreAbort) {
                    await queued.gate;
                } else {
                    await new Promise<void>((resolve, reject) => {
                        const abort = () => reject(createAbortError(signal));
                        if (signal.aborted) {
                            abort();
                            return;
                        }
                        signal.addEventListener('abort', abort, { once: true });
                        void queued.gate!.then(
                            () => {
                                signal.removeEventListener('abort', abort);
                                resolve();
                            },
                            (error: unknown) => {
                                signal.removeEventListener('abort', abort);
                                reject(error);
                            },
                        );
                    });
                }
            }

            const engineController = plan.ignoreAbort ? new AbortController() : controller;
            const document = await openPdfEngineDocument({
                controller: engineController,
                read: async (query) => {
                    const defaultResolve = () => resolveMockPdfViewerData(query, plan);
                    if (plan.onQuery) {
                        return plan.onQuery(query, {
                            signal: engineController.signal,
                            defaultResolve,
                        });
                    }
                    return defaultResolve();
                },
                readTile: async (request, active) => {
                    const defaultResolve = () => defaultPageImageResult(request);
                    if (plan.onPageImage) {
                        return plan.onPageImage(request, {
                            signal: active,
                            defaultResolve,
                        });
                    }
                    return defaultResolve();
                },
            });

            const instrumented = instrumentEngineDocument(document, plan, handle);
            bindRuntime({
                document: instrumented,
                signal: options.signal,
                controller: engineController,
                onRangeReadFailure: options.onRangeReadFailure,
            });
            return instrumented;
        },
    );

    function reset() {
        defaultPlan = { pageCount: 1 };
        queue.length = 0;
        openedHandles.length = 0;
        loadBrowserPdfDocument.mockClear();
    }

    return {
        loadBrowserPdfDocument,
        enqueueOpen,
        enqueueDeferredOpen,
        enqueueRejectedOpen,
        setDefaultOpen,
        openedHandles,
        reset,
    };
}
