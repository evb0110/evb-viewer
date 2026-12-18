import { beforeEach, describe, expect, it, vi } from 'vitest';
import { requireDocumentRef } from '@contracts/documentRef';
import { requireDocumentRevisionToken } from '@contracts/documentRevision';
import { createStaleRevisionError } from '@contracts/documentMutationErrors';
import type { TPdfViewerQuery } from '@contracts/pdfViewerData';
import {
    createPdfDocumentPageCache,
    createPdfDocumentSourceLoader,
} from '@app/modules/pdf-viewer/engine/pdf-document-source/pdfDocumentSource';
import { renderPdfDocumentThumbnail } from '@app/modules/pdf-viewer/runtime/renderPdfDocumentThumbnail';
import { createPdfPageRasterScheduler } from '@app/modules/pdf-viewer/engine/pdf-page-raster-scheduler/pdfPageRasterScheduler';
import type { IPdfDocument, IPdfPage } from '@app/types/pdfDocument';
import { cast } from '@tests/helpers/cast';

const mocks = vi.hoisted(() => ({
    documentFiles: {
        readFileRange: vi.fn(),
        getPdfViewerData: vi.fn(),
        getPdfPageImage: vi.fn(),
        getDocumentRevision: vi.fn(),
    },
    loadBlob: vi.fn(),
    logPdfRenderTrace: vi.fn(),
    onRangeReadFailure: vi.fn(),
    browserLogger: { debug: vi.fn(), warn: vi.fn() },
}));

vi.mock('@app/platform/browser-api/public', () => ({ loadBrowserPdfDocument: mocks.loadBlob }));
vi.mock('@app/utils/browserLogger', () => ({ BrowserLogger: mocks.browserLogger }));
vi.mock('@app/utils/pdfRenderTrace', () => ({ logPdfRenderTrace: mocks.logPdfRenderTrace }));
vi.mock('@app/utils/platform', async () => {
    const { createElectronPlatformApiFixture } = await import('@tests/helpers/createElectronPlatformApiFixture');
    const platformApi = createElectronPlatformApiFixture({ documentFiles: mocks.documentFiles });
    return { getPlatformAPI: () => platformApi };
});

const CHUNK_BYTES = 1024 * 1024;

function createPathSource(path: string, size = CHUNK_BYTES * 2) {
    return {
        kind: 'path' as const,
        path: requireDocumentRef(path),
        size,
    };
}

describe('createPdfDocumentSourceLoader', () => {
    beforeEach(() => {
        vi.resetAllMocks();
    });

    const revision = requireDocumentRevisionToken('file-1');
    const source = createPathSource('/tmp/native.pdf');
    const documentInfo = { kind: 'document', pageCount: 2, hasLabels: true, hasDestinations: true };
    const pageInfo = {
        kind: 'page',
        pageNumber: 1,
        view: [10, 20, 210, 120],
        rotation: 90,
        userUnit: 2,
        ref: { num: 7, gen: 2 },
        hasAnnotations: true,
        hasStructure: true,
    };
    const makeLoader = () => createPdfDocumentSourceLoader({ getRenderVersion: () => 1, onRangeReadFailure: mocks.onRangeReadFailure });

    it('reads geometry, navigation, text, accessible content, and links without a second document open', async () => {
        const text = { lang: 'he', styles: {}, items: [{ type: 'beginMarkedContentProps', id: 'p7R2_mc1' }] };
        const tree = { role: 'Root', children: [{ role: 'H2', children: [{ type: 'content', id: 'p7R2_mc1' }] }] };
        const annotations = [{ id: '8R', subtype: 'Link', dest: 'start' }];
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
                        sourceDpi: { kind: 'sourceDpi', dpi: 144 },
                        stampSize: { kind: 'stampSize', width: 2, height: 1 },
                        document: documentInfo,
                        page: pageInfo,
                        labels: { kind: 'labels', labels: ['i', '1'] },
                        labelRanges: {
                            kind: 'labelRanges',
                            ranges: [
                                { pageIndex: 0, style: 'r' },
                                { pageIndex: 1, style: 'D', prefix: 'P-', start: 4_294_967_295 },
                            ],
                        },
                        text: { kind: 'text', content: text },
                        structure: { kind: 'structure', tree },
                        annotations: { kind: 'annotations', annotations },
                        pageIndex: { kind: 'pageIndex', pageIndex: 0 },
                        destination: { kind: 'destination', destination: [pageInfo.ref, { name: 'Fit' }] },
                    }[query.kind],
                );
            },
        );
        const document = (await makeLoader().open(source, 1, revision))!;
        expect(document.numPages).toBe(2);
        await expect(document.getPage(0)).rejects.toThrow(RangeError);
        await expect(document.getPage(3)).rejects.toThrow(RangeError);
        const [page, linked] = await Promise.all([document.getPage(1), document.getPage(1)]);
        expect(page).toBe(linked);
        expect(page.hasAnnotations).toBe(true);
        expect(queries.filter(({ kind }) => kind === 'page')).toHaveLength(1);
        const viewport = page.getViewport({ scale: 1.5 });
        expect([viewport.width, viewport.height]).toEqual([300, 600]);
        expect(viewport.convertToViewportPoint(10, 20)).toEqual([0, 0]);
        await expect(document.getPageLabels()).resolves.toEqual(['i', '1']);
        await expect(document.getPageLabelRanges?.()).resolves.toEqual([
            { startPage: 1, style: 'r', prefix: '', startNumber: 1 },
            { startPage: 2, style: 'D', prefix: 'P-', startNumber: 4_294_967_295 },
        ]);
        await expect(document.getDestination('start')).resolves.toEqual([pageInfo.ref, { name: 'Fit' }]);
        await expect(document.getPageIndex(pageInfo.ref)).resolves.toBe(0);
        await expect(page.getAnnotations()).resolves.toEqual(annotations);
        await expect(page.getStructTree?.()).resolves.toEqual(tree);
        await expect(page.getSourceDpi()).resolves.toBe(144);
        const stamp = { num: 12, gen: 0 };
        const pixels = new Uint8Array([1, 2, 3, 255, 4, 5, 6, 7]);
        mocks.documentFiles.getPdfPageImage.mockResolvedValueOnce({ pixels });
        await expect(page.getStampImage(stamp, new AbortController().signal)).resolves.toEqual({ width: 2, height: 1, pixels });
        expect(mocks.documentFiles.getPdfPageImage).toHaveBeenCalledWith(
            source.path,
            expect.objectContaining({
                expectedDocumentRevisionToken: revision,
                request: { pageNumber: 1, width: 2, height: 1, matrix: [1, 0, 0, -1, 0, 1], opaque: false, intent: 'none', stamp },
            }),
        );
        expect('streamTextContent' in page).toBe(false);
        await expect(page.getTextContent({ includeMarkedContent: true })).resolves.toEqual(text);
        expect(queries).toContainEqual({ kind: 'text', pageNumber: 1, options: { includeMarkedContent: true } });
        expect(queries).toContainEqual({ kind: 'annotations', pageNumber: 1, intent: 'display', startIndex: 0, includeLinkText: true });
        await document.cleanup();
        await expect(document.getPage(1)).resolves.toBe(page);
        await document.loadingTask.destroy();
        await expect(page.getTextContent()).rejects.toMatchObject({ name: 'AbortError' });
        expect(mocks.documentFiles.readFileRange).not.toHaveBeenCalled();
        expect(mocks.loadBlob).not.toHaveBeenCalled();
    });

    it('reads complete annotations across batches on one revision and rejects stalled or incomplete replies', async () => {
        const note = { id: '9R', subtype: 'Text', contentsObj: { str: 'Long note. '.repeat(500) } };
        const link = { id: 'inline_1_5', subtype: 'Link', dest: 'start' };
        const first = { kind: 'annotations', annotations: [note], nextIndex: 4 };
        const read = mocks.documentFiles.getPdfViewerData;
        read.mockResolvedValueOnce(documentInfo)
            .mockResolvedValueOnce(pageInfo)
            .mockResolvedValueOnce(first)
            .mockResolvedValueOnce({ kind: 'annotations', annotations: [note, link] });
        const document = (await makeLoader().open(source, 1, revision))!;
        const page = await document.getPage(1);
        await expect(page.getAnnotations()).resolves.toEqual([note, link]);
        expect(read).toHaveBeenCalledWith(
            source.path,
            expect.objectContaining({
                query: { kind: 'annotations', pageNumber: 1, intent: 'display', startIndex: 4, includeLinkText: true },
                expectedDocumentRevisionToken: revision,
            }),
        );
        for (const tail of [first, { kind: 'unsupported' }]) {
            read.mockResolvedValueOnce(first).mockResolvedValueOnce(tail);
            await expect(page.getAnnotations()).rejects.toThrow('read annotations');
        }
        const stale = createStaleRevisionError({ expectedRevision: revision, actualRevision: requireDocumentRevisionToken('file-2') });
        read.mockResolvedValueOnce(first).mockRejectedValueOnce(stale);
        await expect(page.getAnnotations()).rejects.toBe(stale);
        await document.loadingTask.destroy();
    });

    it('bounds annotation metadata by bytes when sparse reads return many small batches', async () => {
        const read = mocks.documentFiles.getPdfViewerData;
        read.mockResolvedValueOnce(documentInfo).mockResolvedValueOnce(pageInfo);
        const document = (await makeLoader().open(source, 1, revision))!;
        const page = await document.getPage(1);
        const notes = Array.from({ length: 81 }, (_, index) => ({
            id: `${index + 1}R`,
            subtype: 'Text',
            contentsObj: { str: 'Minutes of the meeting, pasted in full. '.repeat(1_500) },
        }));
        notes.forEach((note, index) =>
            read.mockResolvedValueOnce({
                kind: 'annotations',
                annotations: [note],
                ...(index + 1 < notes.length ? { nextIndex: index + 1 } : {}),
            }),
        );
        await expect(page.getAnnotations()).resolves.toEqual(notes);

        // Repeated indirect references count towards the limit even if deduplicated.
        const batch = notes.slice(0, 17);
        for (let index = 0; index < 34; index++) {
            read.mockResolvedValueOnce({
                kind: 'annotations',
                annotations: batch,
                ...(index < 33 ? { nextIndex: (index + 1) * batch.length } : {}),
            });
        }
        await expect(page.getAnnotations()).rejects.toThrow('read annotations');
        await document.loadingTask.destroy();
    });

    it('cancels pending native opens and page operations, including a reader ignoring abort', async () => {
        const loader = makeLoader();
        mocks.documentFiles.getPdfViewerData.mockImplementation(() => new Promise(() => {}));
        const opening = loader.open(source, 1, revision);
        loader.cancelPendingOpen();
        await expect(opening).resolves.toBeNull();
        mocks.documentFiles.getPdfViewerData.mockResolvedValueOnce(documentInfo);
        const document = (await loader.open(source, 1, revision))!;
        const pending = document.getPage(1);
        const rejection = expect(pending).rejects.toMatchObject({ name: 'AbortError' });
        await document.loadingTask.destroy();
        await rejection;
        expect(mocks.loadBlob).not.toHaveBeenCalled();
    });

    it('keeps unsupported content distinct from blank text without reading a new revision', async () => {
        mocks.documentFiles.getPdfViewerData
            .mockResolvedValueOnce(documentInfo)
            .mockResolvedValueOnce(pageInfo)
            .mockResolvedValue({ kind: 'unsupported' });
        const document = (await makeLoader().open(source, 1, revision))!;
        const page = await document.getPage(1);
        await expect(page.getTextContent()).rejects.toThrow('extract complete text');
        await expect(page.getAnnotations()).rejects.toThrow('read annotations');
        await expect(document.getPageLabelRanges?.()).rejects.toThrow('read PDF page label ranges');
        expect(mocks.documentFiles.getDocumentRevision).not.toHaveBeenCalled();
        expect(mocks.documentFiles.readFileRange).not.toHaveBeenCalled();
        expect(mocks.loadBlob).not.toHaveBeenCalled();
        await document.loadingTask.destroy();
    });

    it('fast-paths absent page label ranges with zero query and distinguishes empty from null', async () => {
        const read = mocks.documentFiles.getPdfViewerData;
        read.mockResolvedValueOnce({ kind: 'document', pageCount: 100_001, hasLabels: false, hasDestinations: false });
        const noLabelsDoc = (await makeLoader().open(source, 1, revision))!;
        await expect(noLabelsDoc.getPageLabelRanges?.()).resolves.toBeNull();
        expect(read).toHaveBeenCalledTimes(1);
        await noLabelsDoc.loadingTask.destroy();

        read.mockResolvedValueOnce(documentInfo)
            .mockResolvedValueOnce({ kind: 'labelRanges', ranges: null })
            .mockResolvedValueOnce({ kind: 'labelRanges', ranges: [] });
        const hasLabelsDoc = (await makeLoader().open(source, 1, revision))!;
        await expect(hasLabelsDoc.getPageLabelRanges?.()).resolves.toBeNull();
        await expect(hasLabelsDoc.getPageLabelRanges?.()).resolves.toEqual([]);
        await hasLabelsDoc.loadingTask.destroy();
        await expect(hasLabelsDoc.getPageLabelRanges?.()).rejects.toMatchObject({ name: 'AbortError' });
    });

    it('pins an unbound path once and invalidates every handle when the source changes', async () => {
        const stale = createStaleRevisionError({ expectedRevision: revision, actualRevision: requireDocumentRevisionToken('file-2') });
        mocks.documentFiles.getDocumentRevision.mockResolvedValue({ token: revision });
        mocks.documentFiles.getPdfViewerData
            .mockResolvedValueOnce(documentInfo)
            .mockResolvedValueOnce(pageInfo)
            .mockRejectedValueOnce(stale);
        const document = (await makeLoader().open(source, 1))!;
        const page = await document.getPage(1);
        await expect(page.getTextContent()).rejects.toBe(stale);
        expect(mocks.onRangeReadFailure).toHaveBeenCalledWith(stale, 1);
        expect(document.destroyed).toBe(true);
        await expect(document.getPage(1)).rejects.toBe(stale);
        expect(mocks.documentFiles.getDocumentRevision).toHaveBeenCalledOnce();
        expect(mocks.documentFiles.getPdfViewerData.mock.calls.map(([, request]) => request.expectedDocumentRevisionToken)).toEqual([
            revision,
            revision,
            revision,
        ]);
    });

    it('retires superseded path and Blob requests without publishing stale data or destroying the latest document', async () => {
        const pending = Promise.withResolvers<typeof documentInfo>();
        const loader = makeLoader();
        const blob = new Blob(['second']);
        const blobRequested = Promise.withResolvers<AbortSignal>();
        const late = Promise.withResolvers<IPdfDocument>();
        const destroy = vi.fn(async () => {});
        mocks.loadBlob.mockImplementationOnce((_blob, { signal }: { signal: AbortSignal }) => {
            blobRequested.resolve(signal);
            return late.promise;
        });
        mocks.documentFiles.getPdfViewerData.mockReturnValueOnce(pending.promise).mockResolvedValueOnce(documentInfo);
        const first = loader.open(source, 1, revision);
        const firstSignal = mocks.documentFiles.getPdfViewerData.mock.calls[0]![1].signal;
        await expect(loader.open(source, 0, revision)).resolves.toBeNull();
        expect(firstSignal.aborted).toBe(false);
        const second = loader.open(blob, 1);
        const secondSignal = await blobRequested.promise;
        expect(firstSignal.aborted).toBe(true);
        await expect(first).resolves.toBeNull();
        const latest = await loader.open(source, 1, revision);
        expect(secondSignal.aborted).toBe(true);
        late.resolve(cast<IPdfDocument>({ loadingTask: { destroy } }));
        pending.resolve(documentInfo);
        await expect(second).resolves.toBeNull();
        expect(destroy).toHaveBeenCalledOnce();
        loader.cancelPendingOpen();
        expect(latest?.destroyed).toBe(false);
        await latest?.loadingTask.destroy();
        expect(latest?.destroyed).toBe(true);
    });

    it('does not materialize or read large immutable Blobs in the viewer and cancels pending work', async () => {
        const source = new Blob([new Uint8Array(16 * 1024 * 1024 + 1)]);
        const wholeRead = vi.spyOn(source, 'arrayBuffer');
        const started = Promise.withResolvers<AbortSignal>();
        mocks.loadBlob.mockImplementationOnce((input, { signal }: { signal: AbortSignal }) => {
            expect(input).toBe(source);
            started.resolve(signal);
            return new Promise((_, reject) => signal.addEventListener('abort', () => reject(signal.reason), { once: true }));
        });
        const loader = makeLoader();
        const result = loader.open(source, 1);
        const active = await started.promise;
        loader.cancelPendingOpen();
        await expect(result).resolves.toBeNull();
        expect(active.aborted).toBe(true);
        expect(wholeRead).not.toHaveBeenCalled();
        expect(mocks.documentFiles.readFileRange).not.toHaveBeenCalled();
    });
});

describe('createPdfDocumentPageCache rail-only thumbnail isolation', () => {
    function createMockPdfDocument() {
        const pages = new Map<number, { page: IPdfPage; cleanup: ReturnType<typeof vi.fn> }>();
        const getPage = vi.fn(async (pageNumber: number) => {
            let entry = pages.get(pageNumber);
            if (!entry) {
                const cleanup = vi.fn();
                const page = cast<IPdfPage>({
                    pageNumber,
                    cleanup,
                    getViewport: vi.fn(() => ({ width: 200, height: 300, rotation: 0, userUnit: 1 })),
                });
                entry = { page, cleanup };
                pages.set(pageNumber, entry);
            }
            return entry.page;
        });
        const document = cast<IPdfDocument>({
            numPages: 200,
            getPage,
            loadingTask: { destroy: vi.fn(async () => {}) },
        });
        return { document, pages, getPage };
    }

    it('never evicts main-viewport LRU entries during long thumbnail sweeps and cleans up each uncached rail page on last lease release', async () => {
        const { document, pages } = createMockPdfDocument();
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
        const { document, pages } = createMockPdfDocument();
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

    it.each([
        { name: 'a current unannotated drawing', reuse: true },
        { name: 'an ordinary page', largeContentSpan: false },
        { name: 'a page with annotations', hasAnnotations: true },
        { name: 'a different rotation', rotation: 180 },
        { name: 'a smaller canvas', width: 80 },
        { name: 'a stale page', stale: true },
        { name: 'a native appearance', appearance: true },
        { name: 'a lost source canvas', lost: true },
        { name: 'an unsaved annotation', edited: true },
    ])('renders a transient thumbnail for $name with matching page content', async (scenario) => {
        const renderSpy = vi.fn(() => ({
            cancel: vi.fn(),
            promise: Promise.resolve(),
        }));
        const pageCleanup = vi.fn();
        const mockPage = cast<IPdfPage>({
            pageNumber: 7,
            largeContentSpan: scenario.largeContentSpan ?? true,
            hasAnnotations: scenario.hasAnnotations ?? false,
            cleanup: pageCleanup,
            getViewport: vi.fn(() => ({ width: 200, height: 300, rotation: 0, userUnit: 1 })),
            render: renderSpy,
        });
        const leasePage = vi.fn(async (_pageNumber, _retention) => ({
            page: mockPage,
            release: () => pageCleanup(),
        }));
        const scheduler = createPdfPageRasterScheduler({
            documentFence: { loadToken: 1, documentVersion: 1, documentRevision: 'rev-1' },
            leasePage,
            maxConcurrency: 1,
        });
        const drawImage = vi.fn();
        const sourceCanvas = {
            width: scenario.width ?? 1024,
            height: 1536,
            getContext: () => ({ isContextLost: () => scenario.lost === true }),
        };
        const fakeCanvas = {
            width: 0,
            height: 0,
            getContext: () => ({ drawImage }),
            addEventListener: vi.fn(),
            removeEventListener: vi.fn(),
        } as unknown as HTMLCanvasElement;
        vi.stubGlobal('window', {
            document: {
                createElement: vi.fn(() => fakeCanvas),
            },
        });
        const surfaceBudget = {
            reserve: vi.fn(() => ({ release: vi.fn(), resize: vi.fn(() => true), setPriority: vi.fn() })),
            tryReserve: vi.fn(() => ({ release: vi.fn(), resize: vi.fn(() => true), setPriority: vi.fn() })),
            enforceBudget: vi.fn(),
            snapshot: vi.fn(),
        };

        try {
            const lease = await renderPdfDocumentThumbnail({
                scheduler,
                getCommittedRender: () =>
                    scenario.stale
                        ? null
                        : cast({
                              canvas: sourceCanvas,
                              viewport: { rotation: scenario.rotation ?? 0 },
                              annotationInput: {
                                  nativeAnnotationAppearance: scenario.appearance ? {} : undefined,
                                  semanticInputs: scenario.edited ? [{}] : [],
                              },
                              paintCompleted: true,
                          }),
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
            if (scenario.reuse) {
                expect(drawImage).toHaveBeenCalledWith(sourceCanvas, 0, 0, 160, 240);
                expect(renderSpy).not.toHaveBeenCalled();
            } else {
                expect(drawImage).not.toHaveBeenCalled();
                expect(renderSpy).toHaveBeenCalledWith(expect.objectContaining({ annotations: 'include' }));
            }
            expect(pageCleanup).toHaveBeenCalledOnce();
            lease.release();
        } finally {
            await scheduler.dispose();
            vi.unstubAllGlobals();
        }
    });

    it('does not evict viewport cache or call cleanup() when a background metrics sample is aborted mid-flight', async () => {
        const { createPdfPageSource } = await import('@app/modules/document-viewer/source/createPdfPageSource');
        const pendingSample = Promise.withResolvers<IPdfPage>();
        const sampleCleanup = vi.fn();
        const sampleProxy = cast<IPdfPage>({
            pageNumber: 99,
            cleanup: sampleCleanup,
            getViewport: vi.fn(() => ({ width: 200, height: 300, rotation: 0, userUnit: 1 })),
        });
        const cachedPages = new Map<number, { page: IPdfPage; cleanup: ReturnType<typeof vi.fn> }>();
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
                            getViewport: vi.fn(() => ({ width: 200, height: 300, rotation: 0, userUnit: 1 })),
                        }),
                        cleanup,
                    };
                    cachedPages.set(pageNumber, entry);
                }
                return Promise.resolve(entry.page);
            }),
            loadingTask: { destroy: vi.fn(async () => {}) },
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
                    return { widthPoints: 200, heightPoints: 300, rotation: 0 };
                } catch {
                    return undefined;
                }
            },
            renderThumbnail: vi.fn(),
        });

        const metricPromise = pageSource.getPageMetrics(99, controller.signal);
        controller.abort();
        await expect(metricPromise).rejects.toMatchObject({ name: 'AbortError' });
        pendingSample.resolve(sampleProxy);
        await sampleRequestPromise;
        await Promise.resolve();

        expect(fallbackGetPage).not.toHaveBeenCalled();
        expect(cachedPages.get(1)?.cleanup).not.toHaveBeenCalled();
        expect(cachedPages.get(2)?.cleanup).not.toHaveBeenCalled();
        expect(sampleCleanup).not.toHaveBeenCalled();
    });
});
