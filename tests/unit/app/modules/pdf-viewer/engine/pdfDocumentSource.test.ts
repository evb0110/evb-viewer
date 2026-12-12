import {afterEach, beforeEach, describe, expect, it, vi} from 'vitest';
import {requireDocumentRef} from '@contracts/documentRef';
import {requireDocumentRevisionToken} from '@contracts/documentRevision';
import {isStaleRevisionError} from '@contracts/documentMutationErrors';
import type {TPdfViewerQuery} from '@contracts/pdfViewerData';
import {
    createPdfDocumentPageCache,
    createPdfjsDocumentSourceLoader,
} from '@app/modules/pdf-viewer/engine/pdf-document-source/pdfDocumentSource';
import {renderPdfDocumentThumbnail} from '@app/modules/pdf-viewer/runtime/renderPdfDocumentThumbnail';
import {createPdfPageRasterScheduler} from '@app/modules/pdf-viewer/engine/pdf-page-raster-scheduler/pdfPageRasterScheduler';
import type {IPdfDocument, IPdfPage} from '@app/types/pdfDocument';
import {cast} from '@tests/helpers/cast';
import {pdfjsDocumentTeardownCoordinator} from '@app/modules/pdf-viewer/engine/pdf-document-source/pdfjsDocumentTeardownCoordinator';

const mocks = vi.hoisted(() => {
    class MockPdfDataRangeTransport {
        public readonly abort = vi.fn();
        public readonly onDataRange = vi.fn();
        public requestDataRange: ((begin: number, end: number) => void) | null = null;

        constructor(
            public readonly length: number,
            public readonly initialData: Uint8Array,
        ) {}
    }

    return {
        MockPdfDataRangeTransport,
        createObjectURL: vi.fn(() => 'blob:overlap'),
        createPdfjsDocumentOptions: vi.fn(() => ({})),
        documentFiles: {readFileRange: vi.fn(), getPdfViewerData: vi.fn(), getDocumentRevision: vi.fn()},
        getDocument: vi.fn(),
        logPdfRenderTrace: vi.fn(),
        onRangeReadFailure: vi.fn(),
        preparePdfjsBrowserRuntime: vi.fn(async () => {}),
        revokeObjectURL: vi.fn(),
        browserLogger: {
            debug: vi.fn(),
            warn: vi.fn(),
        },
    };
});

vi.mock('@app/services/pdfjs/runtimeLib', () => ({
    default: {
        getDocument: mocks.getDocument,
        PDFDataRangeTransport: mocks.MockPdfDataRangeTransport,
    },
    AnnotationMode: {
        DISABLE: 0,
        ENABLE: 1,
        ENABLE_FORMS: 2,
        ENABLE_STORAGE: 3,
    },
    configurePdfjsWorkerSrc: vi.fn(),
    createPdfjsDocumentOptions: mocks.createPdfjsDocumentOptions,
    preparePdfjsBrowserRuntime: mocks.preparePdfjsBrowserRuntime,
}));
vi.mock('@app/utils/browserLogger', () => ({BrowserLogger: mocks.browserLogger}));
vi.mock('@app/utils/pdfRenderTrace', () => ({logPdfRenderTrace: mocks.logPdfRenderTrace}));
vi.mock('@app/utils/platform', async () => {
    const {createElectronPlatformApiFixture} = await import('@tests/helpers/createElectronPlatformApiFixture');
    const platformApi = createElectronPlatformApiFixture({documentFiles: mocks.documentFiles});
    return {getPlatformAPI: () => platformApi};
});

interface IMockTask {
    destroy: ReturnType<typeof vi.fn>;
    promise: Promise<Record<string, unknown>>;
}

interface IMockPendingTask {
    resolve: (document: Record<string, unknown>) => void;
    task: IMockTask;
}

interface IPdfjsDocumentOptions {
    range?: InstanceType<typeof mocks.MockPdfDataRangeTransport>;
    url?: string;
}

const CHUNK_BYTES = 1024 * 1024;

function createPathSource(path: string, size = CHUNK_BYTES * 2) {
    return {
        kind: 'path' as const,
        path: requireDocumentRef(path),
        size,
    };
}

describe('createPdfjsDocumentSourceLoader', () => {
    beforeEach(() => {
        vi.clearAllMocks();
        mocks.documentFiles.readFileRange.mockReset();
        mocks.documentFiles.getPdfViewerData.mockReset();
        mocks.documentFiles.getDocumentRevision.mockReset();
        mocks.getDocument.mockReset();
        mocks.createObjectURL.mockReset();
        mocks.createObjectURL.mockReturnValue('blob:overlap');
        mocks.revokeObjectURL.mockReset();
        mocks.preparePdfjsBrowserRuntime.mockReset();
        mocks.preparePdfjsBrowserRuntime.mockResolvedValue(undefined);
        mocks.createPdfjsDocumentOptions.mockReset();
        mocks.createPdfjsDocumentOptions.mockReturnValue({});
        mocks.documentFiles.readFileRange.mockImplementation(
            async (_path: string, _offset: number, length: number) => new Uint8Array(length),
        );
        vi.stubGlobal('URL', {
            createObjectURL: mocks.createObjectURL,
            revokeObjectURL: mocks.revokeObjectURL,
        });
    });

    afterEach(() => {
        vi.unstubAllGlobals();
    });

    const revision = requireDocumentRevisionToken('file-1');
    const source = createPathSource('/tmp/native.pdf');
    const binding = {path: source.path, revision};
    const documentInfo = {kind: 'document', pageCount: 2, hasLabels: true, hasDestinations: true};
    const pageInfo = {
        kind: 'page',
        pageNumber: 1,
        view: [10, 20, 210, 120],
        rotation: 90,
        userUnit: 2,
        ref: {num: 7, gen: 2},
        hasAnnotations: true,
        hasStructure: true,
    };
    const makeLoader = () => createPdfjsDocumentSourceLoader({getRenderVersion: () => 1, onRangeReadFailure: mocks.onRangeReadFailure});

    it('reads geometry, navigation, text, accessible content, and links without a second document open', async () => {
        const text = {lang: 'he', styles: {}, items: [{type: 'beginMarkedContentProps', id: 'p7R2_mc1'}]};
        const tree = {role: 'Root', children: [{role: 'H2', children: [{type: 'content', id: 'p7R2_mc1'}]}]};
        const annotations = [{id: '8R', subtype: 'Link', dest: 'start'}];
        const queries: TPdfViewerQuery[] = [];
        mocks.documentFiles.getPdfViewerData.mockImplementation(
            (
                _path: string,
                {
                    query,
                    expectedDocumentRevisionToken,
                }: {
                    query: TPdfViewerQuery;
                    expectedDocumentRevisionToken: string;
                },
            ) => {
                expect(expectedDocumentRevisionToken).toBe(revision);
                queries.push(query);
                return Promise.resolve(
                    {
                        document: documentInfo,
                        page: pageInfo,
                        labels: {kind: 'labels', labels: ['i', '1']},
                        text: {kind: 'text', content: text},
                        structure: {kind: 'structure', tree},
                        annotations: {kind: 'annotations', annotations},
                        pageIndex: {kind: 'pageIndex', pageIndex: 0},
                        destination: {kind: 'destination', destination: [pageInfo.ref, {name: 'Fit'}]},
                    }[query.kind],
                );
            },
        );
        const document = (await makeLoader().open(source, 1, binding))!;
        expect(document.numPages).toBe(2);
        await expect(document.getPage(0)).rejects.toThrow(RangeError);
        await expect(document.getPage(3)).rejects.toThrow(RangeError);
        const [page, linked] = await Promise.all([document.getPage(1), document.getPage(1)]);
        expect(page).toBe(linked);
        expect(queries.filter(({kind}) => kind === 'page')).toHaveLength(1);
        const viewport = page.getViewport({scale: 1.5});
        expect([viewport.width, viewport.height]).toEqual([300, 600]);
        expect(viewport.convertToViewportPoint(10, 20)).toEqual([0, 0]);
        await expect(document.getPageLabels()).resolves.toEqual(['i', '1']);
        await expect(document.getDestination('start')).resolves.toEqual([pageInfo.ref, {name: 'Fit'}]);
        await expect(document.getPageIndex(pageInfo.ref)).resolves.toBe(0);
        await expect(page.getAnnotations()).resolves.toEqual(annotations);
        await expect(page.getStructTree?.()).resolves.toEqual(tree);
        const reader = page.streamTextContent({includeMarkedContent: true}).getReader();
        await expect(reader.read()).resolves.toEqual({done: false, value: {...text, last: true}});
        await expect(reader.read()).resolves.toMatchObject({done: true});
        expect(queries).toContainEqual({kind: 'text', pageNumber: 1, options: {includeMarkedContent: true}});
        expect(queries).toContainEqual({kind: 'annotations', pageNumber: 1, intent: 'display'});
        await document.cleanup();
        await expect(document.getPage(1)).resolves.toBe(page);
        await document.loadingTask.destroy();
        await expect(page.getTextContent()).rejects.toMatchObject({name: 'AbortError'});
        expect(mocks.documentFiles.readFileRange).not.toHaveBeenCalled();
        expect(mocks.getDocument).not.toHaveBeenCalled();
    });

    it('cancels pending native opens and page operations, including a reader ignoring abort', async () => {
        const loader = makeLoader();
        mocks.documentFiles.getPdfViewerData.mockImplementation(() => new Promise(() => {}));
        const opening = loader.open(source, 1, binding);
        loader.cancelPendingOpen();
        await expect(opening).resolves.toBeNull();
        mocks.documentFiles.getPdfViewerData.mockResolvedValueOnce(documentInfo);
        const document = (await loader.open(source, 1, binding))!;
        const pending = document.getPage(1);
        const rejection = expect(pending).rejects.toMatchObject({name: 'AbortError'});
        await document.loadingTask.destroy();
        await rejection;
        expect(mocks.getDocument).not.toHaveBeenCalled();
    });

    it('refuses to mix a newer path revision into an open document on unsupported content', async () => {
        mocks.documentFiles.getPdfViewerData
            .mockResolvedValueOnce(documentInfo)
            .mockResolvedValueOnce(pageInfo)
            .mockResolvedValue({kind: 'unsupported'});
        mocks.documentFiles.getDocumentRevision.mockResolvedValue({token: requireDocumentRevisionToken('file-2')});
        const document = (await makeLoader().open(source, 1, binding))!;
        const page = await document.getPage(1);
        expect(isStaleRevisionError(await page.getTextContent().catch((error: unknown) => error))).toBe(true);
        expect(mocks.documentFiles.readFileRange).not.toHaveBeenCalled();
        expect(mocks.getDocument).not.toHaveBeenCalled();
        await document.loadingTask.destroy();
    });

    it('retires every prior source handle before installing the latest open', async () => {
        const pendingTasks: IMockPendingTask[] = [];
        mocks.getDocument.mockImplementation((_options: IPdfjsDocumentOptions) => {
            let resolve!: (document: Record<string, unknown>) => void;
            const promise = new Promise<Record<string, unknown>>((resolveDocument) => {
                resolve = resolveDocument;
            });
            const task: IMockTask = {
                destroy: vi.fn(async () => {}),
                promise,
            };
            pendingTasks.push({
                resolve,
                task,
            });
            return task;
        });

        let renderVersion = 1;
        const loader = createPdfjsDocumentSourceLoader({
            getRenderVersion: () => renderVersion,
            onRangeReadFailure: mocks.onRangeReadFailure,
        });

        const firstOpen = loader.open(createPathSource('/tmp/first.pdf'), renderVersion);
        await vi.waitFor(() => expect(mocks.getDocument).toHaveBeenCalledTimes(1));
        const firstOptions = mocks.getDocument.mock.calls[0]?.[0] as IPdfjsDocumentOptions;
        const firstTransport = firstOptions.range;
        const firstTask = pendingTasks[0]?.task;
        expect(firstTransport).toBeInstanceOf(mocks.MockPdfDataRangeTransport);
        expect(firstTask).toBeDefined();

        await expect(loader.open(createPathSource('/tmp/stale.pdf'), 0)).resolves.toBeNull();
        await expect(loader.open(new Blob([new Uint8Array(16 * 1024 * 1024 + 1)]), renderVersion)).rejects.toThrow(
            'PDF.js blob loading is capped',
        );
        expect(firstTransport?.abort).not.toHaveBeenCalled();
        expect(firstTask?.destroy).not.toHaveBeenCalled();

        renderVersion = 2;
        const secondOpen = loader.open(new Blob(['second']), renderVersion);
        await vi.waitFor(() => expect(mocks.getDocument).toHaveBeenCalledTimes(2));
        await pdfjsDocumentTeardownCoordinator.waitForIdle('');

        expect(firstTransport?.abort).toHaveBeenCalledOnce();
        expect(firstTask?.destroy).toHaveBeenCalledOnce();
        expect(mocks.createObjectURL).toHaveBeenCalledWith(expect.any(Blob));

        // A worker may still request the PDF while its asynchronous teardown
        // is in progress. The URL has to outlive that final read.
        const secondTask = pendingTasks[1]!.task;
        const teardown = Promise.withResolvers<void>();
        secondTask.destroy.mockReturnValueOnce(teardown.promise);
        renderVersion = 3;
        const thirdOpen = loader.open(createPathSource('/tmp/latest.pdf'), renderVersion);
        try {
            await vi.waitFor(() => expect(mocks.getDocument).toHaveBeenCalledTimes(3));
            expect(secondTask.destroy).toHaveBeenCalledOnce();
            expect(mocks.revokeObjectURL).not.toHaveBeenCalled();
        } finally {
            teardown.resolve();
            await pdfjsDocumentTeardownCoordinator.waitForIdle('');
        }

        expect(mocks.revokeObjectURL).toHaveBeenCalledOnce();
        expect(mocks.revokeObjectURL).toHaveBeenCalledWith('blob:overlap');

        const latestOptions = mocks.getDocument.mock.calls[2]?.[0] as IPdfjsDocumentOptions;
        const latestTransport = latestOptions.range;
        const latestTask = pendingTasks[2]?.task;
        expect(latestTransport).toBeInstanceOf(mocks.MockPdfDataRangeTransport);
        expect(latestTransport).not.toBe(firstTransport);
        expect(latestTask).toBeDefined();

        loader.abortTransport('test cleanup');
        expect(latestTransport?.abort).toHaveBeenCalledOnce();
        loader.destroyLoadingTask('test cleanup rejected', 'test cleanup failed');
        await pdfjsDocumentTeardownCoordinator.waitForIdle('');
        expect(latestTask?.destroy).toHaveBeenCalledOnce();

        for (const pendingTask of pendingTasks) {
            pendingTask.resolve({});
        }
        await expect(Promise.all([firstOpen, secondOpen, thirdOpen])).resolves.toHaveLength(3);
    });

    it.each([
        {
            kind: 'blob',
            source: new Blob(['pending']),
        },
        {
            kind: 'path',
            source: createPathSource('/tmp/pending.pdf'),
        },
    ])('releases a submitted $kind open when cancelled and retains its teardown handle', async ({source}) => {
        const pending = Promise.withResolvers<Record<string, unknown>>();
        const task = {
            promise: pending.promise,
            destroy: vi.fn(async () => {}),
        };
        mocks.getDocument.mockReturnValue(task);
        const loader = createPdfjsDocumentSourceLoader({
            getRenderVersion: () => 1,
            onRangeReadFailure: mocks.onRangeReadFailure,
        });
        let completed: {document: unknown} | null = null;
        const opening = loader.open(source, 1).then((document) => {
            completed = {document};
            return document;
        });
        try {
            await vi.waitFor(() => expect(mocks.getDocument).toHaveBeenCalledOnce());
            loader.cancelPendingOpen();
            await vi.waitFor(() => expect(completed).toEqual({document: null}));
            loader.destroyLoadingTask('test teardown rejected', 'test teardown failed');
            await pdfjsDocumentTeardownCoordinator.waitForIdle('');
            expect(task.destroy).toHaveBeenCalledOnce();
        } finally {
            loader.abortTransport('test cleanup');
            loader.destroyLoadingTask('test cleanup rejected', 'test cleanup failed');
            pending.resolve({numPages: 1});
            await opening;
            await pdfjsDocumentTeardownCoordinator.waitForIdle('');
        }
    });

    it('preserves native tail range offsets above the signed 32-bit boundary', async () => {
        const size = 3_000_000_000;
        const path = '/tmp/large-document.pdf';
        const tailStart = size - CHUNK_BYTES;
        const requestedStart = tailStart - CHUNK_BYTES;
        const requestedEnd = requestedStart + 4096;
        mocks.getDocument.mockReturnValue({
            destroy: vi.fn(async () => {}),
            promise: Promise.resolve({numPages: 1}),
        });

        const loader = createPdfjsDocumentSourceLoader({
            getRenderVersion: () => 1,
            onRangeReadFailure: mocks.onRangeReadFailure,
        });

        await expect(loader.open(createPathSource(path, size), 1)).resolves.toEqual({numPages: 1});

        expect(tailStart).toBeGreaterThan(2 ** 31);
        expect(mocks.documentFiles.readFileRange).toHaveBeenNthCalledWith(1, path, 0, CHUNK_BYTES);
        expect(mocks.documentFiles.readFileRange).toHaveBeenNthCalledWith(2, path, tailStart, CHUNK_BYTES);

        const options = mocks.getDocument.mock.calls[0]?.[0] as IPdfjsDocumentOptions;
        const transport = options.range;
        expect(transport).toBeInstanceOf(mocks.MockPdfDataRangeTransport);
        expect(transport?.requestDataRange).not.toBeNull();

        transport?.requestDataRange?.(requestedStart, requestedEnd);
        await vi.waitFor(() => expect(transport?.onDataRange).toHaveBeenCalledWith(requestedStart, expect.any(Uint8Array)));

        const [observedStart, observedData] = transport!.onDataRange.mock.calls[0] as [number, Uint8Array];
        expect(observedStart).toBe(requestedStart);
        expect(observedData.byteLength).toBe(requestedEnd - requestedStart);
        expect(mocks.documentFiles.readFileRange).toHaveBeenNthCalledWith(3, path, requestedStart, requestedEnd - requestedStart);
    });
});

describe('createPdfDocumentPageCache rail-only thumbnail isolation', () => {
    function createMockPdfDocument() {
        const pages = new Map<number, {page: IPdfPage; cleanup: ReturnType<typeof vi.fn>}>();
        const getPage = vi.fn(async (pageNumber: number) => {
            let entry = pages.get(pageNumber);
            if (!entry) {
                const cleanup = vi.fn();
                const page = cast<IPdfPage>({
                    pageNumber,
                    cleanup,
                    getViewport: vi.fn(() => ({width: 200, height: 300, rotation: 0, userUnit: 1})),
                });
                entry = {page, cleanup};
                pages.set(pageNumber, entry);
            }
            return entry.page;
        });
        const document = cast<IPdfDocument>({
            numPages: 200,
            getPage,
            loadingTask: {destroy: vi.fn(async () => {})},
        });
        return {document, pages, getPage};
    }

    it('never evicts main-viewport LRU entries during long thumbnail sweeps and cleans up each uncached rail page on last lease release', async () => {
        const {document, pages} = createMockPdfDocument();
        const cache = createPdfDocumentPageCache({
            getDocument: () => document,
            getRenderVersion: () => 1,
            maxCachedPages: 3,
        });

        // Main viewport populates its 3-entry LRU cache.
        await cache.getPage(1);
        await cache.getPage(2);
        await cache.getPage(3);

        // Long thumbnail rail sweep over pages 10..40 using transient-render leases.
        for (let pageNumber = 10; pageNumber <= 40; pageNumber += 1) {
            const lease = await cache.leaseTransientRenderPage(pageNumber);
            expect(pages.get(pageNumber)?.cleanup).not.toHaveBeenCalled();
            lease.release();
            expect(pages.get(pageNumber)?.cleanup).toHaveBeenCalledOnce();
        }

        // Active main-viewport LRU entries 1, 2, 3 must remain untouched and never cleaned.
        expect(pages.get(1)?.cleanup).not.toHaveBeenCalled();
        expect(pages.get(2)?.cleanup).not.toHaveBeenCalled();
        expect(pages.get(3)?.cleanup).not.toHaveBeenCalled();

        // A rail lease hitting an already-cached viewport entry reuses it without cleaning on release.
        const cachedRailLease = await cache.leaseTransientRenderPage(2);
        cachedRailLease.release();
        expect(pages.get(2)?.cleanup).not.toHaveBeenCalled();
    });

    it('waits for all concurrent transient leases on the same page and preserves pages promoted into the main-viewport cache', async () => {
        const {document, pages} = createMockPdfDocument();
        const cache = createPdfDocumentPageCache({
            getDocument: () => document,
            getRenderVersion: () => 1,
            maxCachedPages: 2,
        });

        // Two overlapping transient leases on uncached page 20: cleanup runs only when the last settles.
        const railLeaseA = await cache.leaseTransientRenderPage(20);
        const bgLeaseB = await cache.leaseTransientBackgroundPage(20);
        railLeaseA.release();
        expect(pages.get(20)?.cleanup).not.toHaveBeenCalled();
        bgLeaseB.release();
        expect(pages.get(20)?.cleanup).toHaveBeenCalledOnce();

        // Rail lease starts on page 25, then main viewport promotes page 25 into the render cache.
        const railLeaseC = await cache.leaseTransientRenderPage(25);
        await cache.getPage(25);
        railLeaseC.release();
        expect(pages.get(25)?.cleanup).not.toHaveBeenCalled();

        // Evicting page 25 while a promoted rail lease is still active defers cleanup until the rail lease settles.
        const railLeaseD = await cache.leaseTransientRenderPage(25);
        await cache.getPage(26);
        await cache.getPage(27);
        expect(pages.get(25)?.cleanup).not.toHaveBeenCalled();
        railLeaseD.release();
        expect(pages.get(25)?.cleanup).toHaveBeenCalledOnce();
    });

    it('renders PDF thumbnails with transient-render retention and preserves AnnotationMode.ENABLE_STORAGE', async () => {
        const renderSpy = vi.fn(() => ({
            cancel: vi.fn(),
            promise: Promise.resolve(),
        }));
        const pageCleanup = vi.fn();
        const mockPage = cast<IPdfPage>({
            pageNumber: 7,
            cleanup: pageCleanup,
            getViewport: vi.fn(() => ({width: 200, height: 300, rotation: 0, userUnit: 1})),
            render: renderSpy,
        });
        const leasePage = vi.fn(async (_pageNumber, _retention) => ({
            page: mockPage,
            release: () => pageCleanup(),
        }));
        const scheduler = createPdfPageRasterScheduler({
            documentFence: {loadToken: 1, documentVersion: 1, documentRevision: 'rev-1'},
            leasePage,
            maxConcurrency: 1,
        });
        const fakeCanvas = {
            width: 0,
            height: 0,
            getContext: () => ({}),
            addEventListener: vi.fn(),
            removeEventListener: vi.fn(),
        } as unknown as HTMLCanvasElement;
        vi.stubGlobal('window', {
            document: {
                createElement: vi.fn(() => fakeCanvas),
            },
        });
        const surfaceBudget = {
            reserve: vi.fn(() => ({release: vi.fn(), resize: vi.fn(() => true), setPriority: vi.fn()})),
            tryReserve: vi.fn(() => ({release: vi.fn(), resize: vi.fn(() => true), setPriority: vi.fn()})),
            enforceBudget: vi.fn(),
            snapshot: vi.fn(),
        };

        try {
            const lease = await renderPdfDocumentThumbnail({
                scheduler,
                sourceId: 'thumb-rail',
                request: {
                    pageNumber: 7,
                    widthPx: 160,
                    priority: 'visible',
                    signal: new AbortController().signal,
                },
                surfaceBudget: cast(surfaceBudget),
                rotation: undefined,
                hiddenAnnotationIds: new Set(),
            });

            expect(leasePage).toHaveBeenCalledWith(7, 'transient-render', expect.any(AbortSignal));
            expect(renderSpy).toHaveBeenCalledWith(expect.objectContaining({annotationMode: 3}));
            expect(pageCleanup).toHaveBeenCalledOnce();
            lease.release();
        } finally {
            await scheduler.dispose();
            vi.unstubAllGlobals();
        }
    });

    it('does not evict viewport cache or call cleanup() when a background metrics sample is aborted mid-flight', async () => {
        const {createPdfPageSource} = await import('@app/modules/document-viewer/source/createPdfPageSource');
        const pendingSample = Promise.withResolvers<IPdfPage>();
        const sampleCleanup = vi.fn();
        const sampleProxy = cast<IPdfPage>({
            pageNumber: 99,
            cleanup: sampleCleanup,
            getViewport: vi.fn(() => ({width: 200, height: 300, rotation: 0, userUnit: 1})),
        });
        const cachedPages = new Map<number, {page: IPdfPage; cleanup: ReturnType<typeof vi.fn>}>();
        let sampleRequestPromise: Promise<IPdfPage> | null = null;
        const document = cast<IPdfDocument>({
            numPages: 200,
            getPage: vi.fn((pageNumber: number) => {
                if (pageNumber === 99) {
                    sampleRequestPromise = pendingSample.promise;
                    return sampleRequestPromise;
                }
                let entry = cachedPages.get(pageNumber);
                if (!entry) {
                    const cleanup = vi.fn();
                    entry = {
                        page: cast<IPdfPage>({
                            pageNumber,
                            cleanup,
                            getViewport: vi.fn(() => ({width: 200, height: 300, rotation: 0, userUnit: 1})),
                        }),
                        cleanup,
                    };
                    cachedPages.set(pageNumber, entry);
                }
                return Promise.resolve(entry.page);
            }),
            loadingTask: {destroy: vi.fn(async () => {})},
        });

        const cache = createPdfDocumentPageCache({
            getDocument: () => document,
            getRenderVersion: () => 1,
            maxCachedPages: 2,
        });
        await cache.getPage(1);
        await cache.getPage(2);

        const controller = new AbortController();
        const fallbackGetPage = vi.fn((pageNumber: number) => cache.getPage(pageNumber));
        const pageSource = createPdfPageSource({
            documentRef: requireDocumentRef('/tmp/aborted-sample.pdf'),
            pdfDocument: document,
            getPage: fallbackGetPage,
            getPageMetrics: async (pageNumber, signal) => {
                try {
                    const lease = await cache.leaseTransientBackgroundPage(pageNumber, signal);
                    lease.release();
                    return {widthPoints: 200, heightPoints: 300, rotation: 0};
                } catch {
                    return undefined;
                }
            },
            renderThumbnail: vi.fn(),
        });

        const metricPromise = pageSource.getPageMetrics(99, controller.signal);
        controller.abort();
        await expect(metricPromise).rejects.toMatchObject({name: 'AbortError'});
        pendingSample.resolve(sampleProxy);
        await sampleRequestPromise;
        await Promise.resolve();

        expect(fallbackGetPage).not.toHaveBeenCalled();
        expect(cachedPages.get(1)?.cleanup).not.toHaveBeenCalled();
        expect(cachedPages.get(2)?.cleanup).not.toHaveBeenCalled();
        expect(sampleCleanup).not.toHaveBeenCalled();
    });
});
