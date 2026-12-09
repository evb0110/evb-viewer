import {existsSync} from 'node:fs';
import {mkdtemp, readFile, rm, writeFile} from 'node:fs/promises';
import {tmpdir} from 'node:os';
import {join} from 'node:path';
import {requirePageNumber, requirePageIndex} from '@contracts/pageNumbers';
import type {IPdfAnnotationParseResult} from '@contracts/pdfAnnotationParseTypes';
import {requireDocumentRef} from '@contracts/documentRef';
import {requireDocumentRevisionToken} from '@contracts/documentRevision';
import {beforeEach, describe, expect, it, vi} from 'vitest';
import {computed, nextTick, ref, shallowRef, watch} from 'vue';
import type {IPdfRenderTask} from '@app/types/pdfDocument';
import {createElectronPlatformApiFixture} from '@tests/helpers/createElectronPlatformApiFixture';

const loggerError = vi.fn();
const loggerWarn = vi.fn();
const loggerDebug = vi.fn();
const rangeReadFailureReceipt = {
    eventId: '0123456789abcdef0123456789abcdef',
    code: 'RENDERER_PDF_RANGE_READ_FAILED',
    occurredAt: 1,
    severity: 'error',
};
const createObjectURLMock = vi.fn(() => 'blob:pdf-load');
const revokeObjectURLMock = vi.fn();

vi.mock('@app/utils/browserLogger', () => ({
    BrowserLogger: {
        diagnostic: vi.fn(),
        diagnosticThrottled: vi.fn(),
        error: loggerError,
        warn: loggerWarn,
        warnThrottled: vi.fn(),
        debug: loggerDebug,
    },
}));

interface IPdfjsDataRangeTransport {
    onDataRange: ReturnType<typeof vi.fn>;
    abort: ReturnType<typeof vi.fn>;
    requestDataRange: ((begin: number, end: number) => void) | null;
}

class MockPdfDataRangeTransport implements IPdfjsDataRangeTransport {
    public onDataRange = vi.fn();
    public abort = vi.fn();
    public requestDataRange: ((begin: number, end: number) => void) | null = null;

    constructor(length: number, initialData: Uint8Array) {
        void length;
        void initialData;
    }
}

const pdfjsState: {
    version: string;
    GlobalWorkerOptions: {workerSrc: string};
    VerbosityLevel: {ERRORS: number};
    getDocument: ReturnType<typeof vi.fn>;
    PDFDataRangeTransport?: typeof MockPdfDataRangeTransport;
} = {
    version: '6.3.311',
    GlobalWorkerOptions: {workerSrc: ''},
    VerbosityLevel: {ERRORS: 0},
    getDocument: vi.fn(),
    PDFDataRangeTransport: MockPdfDataRangeTransport,
};

vi.mock('pdfjs-dist', () => pdfjsState);

const electronApi = createElectronPlatformApiFixture({documentFiles: {readFileRange: vi.fn()}});

vi.mock('@app/utils/platform', () => ({getPlatformAPI: () => electronApi}));

const {createPdfDocumentSession, PDF_LOW_TIER_FALLBACK_GEOMETRY_DENSE_LIMIT} =
    await import('@app/modules/pdf-viewer/runtime/sessions/pdfDocumentSession');
const {createPdfSourceJob} = await import('@app/modules/pdf-viewer/runtime/sessions/pdfDocumentSessionSlot');
const {PDF_PAGE_METRICS_DENSE_LIMIT, buildPageLayoutMetrics, isExplicitSparsePageMetrics, normalizePageMetrics} =
    await import('@app/modules/document-viewer/public');
const performanceProfileModule = await import('@app/utils/performanceProfile');
const {runCoordinatedPdfPageOperation} =
    await import('@app/modules/pdf-viewer/engine/pdf-page-render-coordinator/coordinatedPdfPageRender');
const {recordPdfDocumentLoadedRevision, recordPdfDocumentOriginalAnnotations} =
    await import('@app/modules/pdf-viewer/engine/pdf-document-source/pdfDocumentLoadedRevision');

function originalAnnotations(revision: IPdfAnnotationParseResult['documentRevisionToken']): IPdfAnnotationParseResult {
    return {
        documentRevisionToken: revision,
        pageCount: 1,
        foreign: [],
        entities: [
            {
                kind: 'text-box',
                pageIndex: requirePageIndex(0),
                objectNumber: 6,
                generationNumber: 0,
                name: 'large-original-appearance',
                author: null,
                createdAt: null,
                modifiedAt: null,
                text: 'Original text',
                rect: {
                    left: 0.1,
                    top: 0.2,
                    width: 0.3,
                    height: 0.1,
                },
                rotation: 0,
                fontSize: 12,
                color: '#000000',
            },
        ],
    };
}

function originalSourceDocumentTask(destroy: () => Promise<void> = async () => {}) {
    return {
        promise: Promise.resolve({
            numPages: 1,
            getPage: vi.fn(async () => ({
                cleanup: vi.fn(),
                getViewport: () => ({
                    width: 100,
                    height: 200,
                }),
            })),
            loadingTask: {destroy},
        }),
        destroy: vi.fn(),
    };
}

describe('PdfDocumentSession range loading', () => {
    const sparsePageCount = PDF_PAGE_METRICS_DENSE_LIMIT + 1;

    beforeEach(() => {
        vi.clearAllMocks();
        loggerError.mockReturnValue(rangeReadFailureReceipt);
        electronApi.documentFiles.readFileRange.mockReset();
        vi.stubGlobal('URL', {
            ...URL,
            createObjectURL: createObjectURLMock,
            revokeObjectURL: revokeObjectURLMock,
        });
        pdfjsState.PDFDataRangeTransport = MockPdfDataRangeTransport;
        pdfjsState.getDocument.mockReturnValue({
            promise: Promise.resolve({
                numPages: 1,
                getPage: vi.fn(async () => ({
                    cleanup: vi.fn(),
                    getViewport: vi.fn(() => ({
                        width: 100,
                        height: 200,
                    })),
                })),
                loadingTask: {destroy: vi.fn()},
            }),
            destroy: vi.fn(),
        });
    });

    it('waits for reading admission before exposing the accepted document and geometry', async () => {
        const countSeen = Promise.withResolvers<number | null>();
        const admitted = Promise.withResolvers<undefined>();
        const documentState = createPdfDocumentSession({
            workingCopyPath: ref(requireDocumentRef('/tmp/admitted-count.pdf')),
            admitOpeningSource: async (_source, readCount) => {
                countSeen.resolve(await readCount());
                await admitted.promise;
            },
        });
        const loading = documentState.loadPdf(new Blob(['pdf']));
        try {
            expect(await countSeen.promise).toBe(1);
            expect(documentState.pdfDocument.value).toBeNull();
            expect(documentState.acceptedSource.value).toBeNull();
            expect(documentState.numPages.value).toBe(0);
            expect(documentState.pageMetrics.value).toEqual([]);
            admitted.resolve(undefined);
            await expect(loading).resolves.not.toBeNull();
            expect(documentState.pageMetrics.value).toEqual([
                {
                    width: 100,
                    height: 200,
                },
            ]);
        } finally {
            admitted.resolve(undefined);
            await loading;
            await documentState.dispose();
        }
    });

    it('keeps a replacement when an older reading admission finishes late', async () => {
        const oldPath = requireDocumentRef('/tmp/older-count.pdf');
        const path = ref(oldPath);
        const reached = Promise.withResolvers<undefined>();
        const release = Promise.withResolvers<undefined>();
        const retired = Promise.withResolvers<undefined>();
        pdfjsState.getDocument.mockReturnValueOnce(originalSourceDocumentTask(async () => retired.resolve(undefined)));
        const documentState = createPdfDocumentSession({
            workingCopyPath: path,
            admitOpeningSource: async (source, readCount) => {
                await readCount();
                if (source === oldPath) {
                    reached.resolve(undefined);
                    await release.promise;
                }
            },
        });
        const older = documentState.loadPdf(new Blob(['old']));
        try {
            await reached.promise;
            path.value = requireDocumentRef('/tmp/replacement-count.pdf');
            const replacement = new Blob(['new']);
            await expect(documentState.loadPdf(replacement)).resolves.not.toBeNull();
            release.resolve(undefined);
            await expect(older).resolves.toBeNull();
            await retired.promise;
            expect(documentState.acceptedSource.value).toBe(replacement);
            expect(documentState.loadError.value).toBeNull();
            expect(documentState.pageMetrics.value).toEqual([
                {
                    width: 100,
                    height: 200,
                },
            ]);
        } finally {
            release.resolve(undefined);
            await older;
            await documentState.dispose();
        }
    });

    it.each([90, 45])('accepts readonly surface page tables only for right-angle rotation %s', (rotation) => {
        const documentState = createPdfDocumentSession();
        const pages = Object.freeze([
            Object.freeze({
                widthPoints: 600,
                heightPoints: 780,
                rotation,
                userUnit: 1,
            }),
        ]);

        expect(
            documentState.seedTrustedPageGeometry({
                pageNumber: requirePageNumber(1),
                pageCount: 1,
                pages,
            }),
        ).toBe(rotation !== 45);
        expect(documentState.pageMetrics.value).toEqual(
            rotation === 45
                ? []
                : [
                      {
                          width: rotation === 90 || rotation === 270 ? 780 : 600,
                          height: rotation === 90 || rotation === 270 ? 600 : 780,
                          rotation,
                          userUnit: 1,
                      },
                  ],
        );
        documentState.cleanup();
    });

    it('stages the full opening table but replaces it with the admitted revision and later rewrites', async () => {
        const path = requireDocumentRef('/tmp/seeded-native-geometry.pdf');
        const revision = requireDocumentRevisionToken('rev-admitted');
        const documentState = createPdfDocumentSession();
        expect(
            documentState.seedTrustedPageGeometry({
                pageNumber: requirePageNumber(1),
                pageCount: 2,
                pages: [
                    {
                        widthPoints: 600,
                        heightPoints: 780,
                        rotation: 0,
                        userUnit: 1,
                    },
                    {
                        widthPoints: 880,
                        heightPoints: 580,
                        rotation: 90,
                        userUnit: 1.25,
                    },
                ],
            }),
        ).toBe(true);
        expect(documentState.pageMetrics.value).toEqual([
            {
                width: 600,
                height: 780,
                rotation: 0,
                userUnit: 1,
            },
            {
                width: 725,
                height: 1100,
                rotation: 90,
                userUnit: 1.25,
            },
        ]);
        expect(documentState.basePageWidth.value).toBe(725);
        let currentWidth = 620;
        Reflect.set(
            electronApi.documentFiles,
            'getPdfNativePageSizes',
            async (_path: string, options: {expectedDocumentRevisionToken: string}) => ({
                kind: 'exact',
                documentRef: path,
                documentRevisionToken: options.expectedDocumentRevisionToken,
                pageCount: 2,
                pages: Array.from({length: 2}, (_, index) => ({
                    pageNumber: requirePageNumber(index + 1),
                    xPoints: 0,
                    yPoints: 0,
                    widthPoints: currentWidth,
                    heightPoints: 800,
                    rotation: 0,
                    userUnit: 1,
                })),
            }),
        );
        pdfjsState.getDocument.mockImplementation(() => ({
            promise: Promise.resolve({
                numPages: 2,
                getPage: async () => ({
                    cleanup: vi.fn(),
                    getViewport: () => ({
                        width: currentWidth,
                        height: 800,
                        rotation: 0,
                        userUnit: 1,
                    }),
                }),
                loadingTask: {destroy: vi.fn()},
            }),
            destroy: vi.fn(),
        }));
        electronApi.documentFiles.readFileRange.mockResolvedValue(new Uint8Array([1, 2, 3, 4]));
        try {
            const source = {
                kind: 'path' as const,
                path,
                size: 2048,
                revision,
            };
            await expect(documentState.loadPdf(source)).resolves.not.toBeNull();
            expect(documentState.pageMetrics.value.map((metric) => metric.width)).toEqual([620, 620]);
            expect(documentState.basePageWidth.value).toBe(620);

            currentWidth = 700;
            await expect(
                documentState.loadPdf({
                    ...source,
                    revision: requireDocumentRevisionToken('rev-rewritten'),
                }),
            ).resolves.not.toBeNull();
            expect(documentState.pageMetrics.value.map((metric) => metric.width)).toEqual([700, 700]);
            expect(documentState.basePageWidth.value).toBe(700);
        } finally {
            await documentState.dispose();
            Reflect.deleteProperty(electronApi.documentFiles, 'getPdfNativePageSizes');
        }
    });

    it('keeps original annotation bytes until the last linked view and its PDF teardown settle', async () => {
        const directory = await mkdtemp(join(tmpdir(), 'pdf-original-source-'));
        const snapshot = requireDocumentRef(join(directory, 'original.pdf'));
        const bytes = Buffer.from('immutable original annotation appearance');
        await writeFile(snapshot, bytes);
        const revision = requireDocumentRevisionToken('drt1:original-source');
        const destroyStarted = Promise.withResolvers<undefined>();
        const destruction = Promise.withResolvers<undefined>();
        pdfjsState.getDocument.mockReturnValue(
            originalSourceDocumentTask(() => {
                destroyStarted.resolve(undefined);
                return destruction.promise;
            }),
        );
        const documentState = createPdfDocumentSession();
        const left = documentState.attachView();
        const right = documentState.attachView();
        try {
            await documentState.loadPdf(new Blob(['pdf']));
            const document = documentState.pdfDocument.value!;
            recordPdfDocumentLoadedRevision(document, revision);
            await recordPdfDocumentOriginalAnnotations(document, originalAnnotations(revision), async () => ({
                ref: snapshot,
                release: () => rm(snapshot),
            }));
            await left.dispose();
            expect(await readFile(snapshot)).toEqual(bytes);
            expect(documentState.pdfDocument.value).toBe(document);
            await right.dispose();
            await destroyStarted.promise;
            expect(await readFile(snapshot)).toEqual(bytes);
            destruction.resolve(undefined);
            await vi.waitFor(() => expect(existsSync(snapshot), 'retired PDF source no longer occupies disk').toBe(false));
        } finally {
            destruction.resolve(undefined);
            await documentState.dispose();
            await rm(directory, {
                recursive: true,
                force: true,
            });
        }
    });

    it('uses authoritative PDF.js geometry after declining a provisional baseline', async () => {
        const documentState = createPdfDocumentSession();
        expect(
            documentState.seedTrustedPageGeometry({
                pageNumber: requirePageNumber(1),
                pageCount: 1,
            }),
        ).toBe(false);

        const result = await documentState.loadPdf(new Blob(['pdf'], {type: 'application/pdf'}));

        expect(result).not.toBeNull();
        expect(documentState.pageMetrics.value).toEqual([
            {
                width: 100,
                height: 200,
            },
        ]);
        expect(documentState.basePageWidth.value).toBe(100);
        expect(documentState.basePageHeight.value).toBe(200);
        expect(documentState.hasExactPageGeometry(requirePageNumber(1))).toBe(true);
    });

    it('publishes exact opening geometry before PDF.js loads and keeps it final', async () => {
        const pageCount = 6;
        const revision = requireDocumentRevisionToken('rev-native-geometry');
        const path = requireDocumentRef('/tmp/native-geometry.pdf');
        const getPage = vi.fn((pageNumber: number) =>
            pageNumber === 1
                ? Promise.resolve({
                      cleanup: vi.fn(),
                      getViewport: vi.fn(() => ({
                          width: 600,
                          height: 792,
                      })),
                  })
                : // The single PDF.js worker is still rasterizing another page.
                  new Promise(() => {}),
        );
        const document = {
            numPages: pageCount,
            getPage,
            loadingTask: {destroy: vi.fn()},
        };
        const ready = Promise.withResolvers<typeof document>();
        pdfjsState.getDocument.mockReturnValue({
            promise: ready.promise,
            destroy: vi.fn(),
        });
        electronApi.documentFiles.readFileRange.mockResolvedValue(new Uint8Array([1, 2, 3, 4]));
        const getPdfNativePageSizes = vi.fn(async () => ({
            kind: 'exact' as const,
            documentRef: path,
            documentRevisionToken: revision,
            pageCount,
            pages: Array.from({length: pageCount}, (_, index) => ({
                pageNumber: requirePageNumber(index + 1),
                xPoints: 0,
                yPoints: 0,
                widthPoints: 612,
                heightPoints: 792,
                rotation: 0 as const,
                userUnit: 1,
            })),
        }));
        Reflect.set(electronApi.documentFiles, 'getPdfNativePageSizes', getPdfNativePageSizes);
        try {
            const documentState = createPdfDocumentSession();
            const loading = documentState.loadPdf({
                kind: 'path',
                path,
                size: 2048,
                revision,
            });
            try {
                await vi.waitFor(() =>
                    expect(documentState.pageMetrics.value.map((metric) => metric.width)).toEqual(Array(pageCount).fill(612)),
                );
                expect(documentState.pdfDocument.value).toBeNull();
                expect(documentState.acceptedSource.value).toBeNull();
            } finally {
                ready.resolve(document);
            }
            const result = await loading;
            expect(result).not.toBeNull();
            expect(documentState.pageMetrics.value.map((metric) => metric.width)).toEqual(Array(pageCount).fill(612));
            expect(loggerWarn).toHaveBeenCalledWith('pdf-document', expect.stringContaining('disagrees with PDF.js'), expect.anything());
            // A range request needs no PDF.js page while another page renders.
            await expect(documentState.ensurePageMetricsInRange(4, 5)).resolves.toBe(false);
        } finally {
            Reflect.deleteProperty(electronApi.documentFiles, 'getPdfNativePageSizes');
        }
    });

    it('discards native geometry while the invalidated view is still cancelling', async () => {
        const path = requireDocumentRef('/tmp/invalidated-native-geometry.pdf');
        const revision = requireDocumentRevisionToken('rev-invalidated-native-geometry');
        const geometry = {
            kind: 'exact' as const,
            documentRef: path,
            documentRevisionToken: revision,
            pageCount: 1,
            pages: [
                {
                    pageNumber: requirePageNumber(1),
                    xPoints: 0,
                    yPoints: 0,
                    widthPoints: 612,
                    heightPoints: 792,
                    rotation: 0 as const,
                    userUnit: 1,
                },
            ],
        };
        const nativeStarted = Promise.withResolvers<undefined>();
        const nativeResult = Promise.withResolvers<typeof geometry>();
        const cancellation = Promise.withResolvers<undefined>();
        const cancelling = Promise.withResolvers<undefined>();
        const document = {
            numPages: 1,
            getPage: vi.fn(),
            loadingTask: {destroy: vi.fn()},
        };
        const ready = Promise.withResolvers<typeof document>();
        pdfjsState.getDocument.mockReturnValue({
            promise: ready.promise,
            destroy: vi.fn(),
        });
        electronApi.documentFiles.readFileRange.mockResolvedValue(Uint8Array.of(1, 2, 3, 4));
        Reflect.set(electronApi.documentFiles, 'getPdfNativePageSizes', async () => {
            nativeStarted.resolve(undefined);
            return nativeResult.promise;
        });
        const documentState = createPdfDocumentSession();
        const view = documentState.attachView();
        view.subscribe((transition) => {
            if (transition.phase !== 'invalidated') {
                return;
            }
            cancelling.resolve(undefined);
            return cancellation.promise;
        });
        let invalidating: Promise<void> | null = null;
        try {
            const loading = documentState.loadPdf({
                kind: 'path',
                path,
                size: 2048,
                revision,
            });
            await nativeStarted.promise;
            invalidating = documentState.invalidate('source-replaced');
            await cancelling.promise;
            nativeResult.resolve(geometry);
            ready.resolve(document);
            await expect(loading).resolves.toBeNull();
            expect(documentState.pageMetrics.value).toEqual([]);
            expect(documentState.numPages.value).toBe(0);
            expect(documentState.pdfDocument.value).toBeNull();
            expect(documentState.acceptedSource.value).toBeNull();
        } finally {
            cancellation.resolve(undefined);
            nativeResult.resolve(geometry);
            ready.resolve(document);
            await invalidating;
            await documentState.dispose();
            Reflect.deleteProperty(electronApi.documentFiles, 'getPdfNativePageSizes');
        }
    });

    it('rejects a native page-count mismatch before publishing or admitting the PDF.js document', async () => {
        const path = requireDocumentRef('/tmp/mismatched-native-count.pdf');
        const revision = requireDocumentRevisionToken('rev-mismatched-native-count');
        const pageCount = 2;
        const countSeen = Promise.withResolvers<number | null>();
        const document = {
            numPages: 1,
            getPage: vi.fn(),
            loadingTask: {destroy: vi.fn()},
        };
        const ready = Promise.withResolvers<typeof document>();
        pdfjsState.getDocument.mockReturnValue({
            promise: ready.promise,
            destroy: vi.fn(),
        });
        electronApi.documentFiles.readFileRange.mockResolvedValue(Uint8Array.of(1, 2, 3, 4));
        Reflect.set(electronApi.documentFiles, 'getPdfNativePageSizes', async () => ({
            kind: 'exact' as const,
            documentRef: path,
            documentRevisionToken: revision,
            pageCount,
            pages: Array.from({length: pageCount}, (_, index) => ({
                pageNumber: requirePageNumber(index + 1),
                xPoints: 0,
                yPoints: 0,
                widthPoints: 612,
                heightPoints: 792,
                rotation: 0 as const,
                userUnit: 1,
            })),
        }));
        const documentState = createPdfDocumentSession({
            workingCopyPath: ref(path),
            admitOpeningSource: async (_source, readCount) => {
                countSeen.resolve(await readCount());
            },
        });
        const publications: Array<{
            hasDocument: boolean;
            hasSource: boolean;
        }> = [];
        const stopWatching = watch(
            [documentState.pdfDocument, documentState.acceptedSource],
            ([publishedDocument, publishedSource]) => {
                if (publishedDocument || publishedSource) {
                    publications.push({
                        hasDocument: publishedDocument !== null,
                        hasSource: publishedSource !== null,
                    });
                }
            },
            {flush: 'sync'},
        );
        try {
            const loading = documentState.loadPdf({
                kind: 'path',
                path,
                size: 2048,
                revision,
            });
            await vi.waitFor(() => expect(documentState.pageMetrics.value).toHaveLength(pageCount));
            ready.resolve(document);
            await expect(loading).resolves.toBeNull();
            await expect(countSeen.promise).resolves.toBeNull();
            expect(publications).toEqual([]);
            expect(documentState.loadError.value).toBeInstanceOf(RangeError);
            expect(documentState.pdfDocument.value).toBeNull();
            expect(documentState.acceptedSource.value).toBeNull();
            expect(documentState.pageMetrics.value).toEqual([]);
            expect(documentState.numPages.value).toBe(0);
        } finally {
            ready.resolve(document);
            stopWatching();
            await documentState.dispose();
            Reflect.deleteProperty(electronApi.documentFiles, 'getPdfNativePageSizes');
        }
    });

    it.each(['matching', 'stale-revision'])('keeps Blob reading and admits only matching native geometry: %s', async (witness) => {
        const path = requireDocumentRef('/tmp/blob-native-geometry.pdf');
        const revision = requireDocumentRevisionToken('rev-blob-native');
        const workingCopyPath = ref(path);
        const documentRevisionToken = ref(revision);
        const pageCount = 1_001;
        const source = new Blob(['pdf'], {type: 'application/pdf'});
        pdfjsState.getDocument.mockReturnValue({
            promise: Promise.resolve({
                numPages: pageCount,
                getPage: vi.fn(async () => ({
                    cleanup: vi.fn(),
                    getViewport: vi.fn(() => ({
                        width: 100,
                        height: 200,
                    })),
                })),
                loadingTask: {destroy: vi.fn()},
            }),
            destroy: vi.fn(),
        });
        Reflect.set(electronApi.documentFiles, 'getPdfNativePageSizes', async () => {
            if (witness === 'stale-revision') {
                documentRevisionToken.value = requireDocumentRevisionToken('rev-newer');
            }
            return {
                kind: 'exact',
                documentRef: path,
                documentRevisionToken: revision,
                pageCount,
                pages: Array.from({length: pageCount}, (_, index) => ({
                    pageNumber: requirePageNumber(index + 1),
                    xPoints: 0,
                    yPoints: 0,
                    widthPoints: index === 1 ? 400 : 100,
                    heightPoints: 200,
                    rotation: 0,
                    userUnit: 1,
                })),
            };
        });
        const documentState = createPdfDocumentSession({
            workingCopyPath,
            documentRevisionToken,
        });
        try {
            await expect(documentState.loadPdf(source)).resolves.not.toBeNull();
            expect(documentState.acceptedSource.value).toBe(source);
            expect(documentState.pageMetrics.value.map((metric) => metric.width)).toEqual(
                Array.from({length: pageCount}, (_, index) => (witness === 'matching' && index === 1 ? 400 : 100)),
            );
        } finally {
            documentState.cleanup();
            Reflect.deleteProperty(electronApi.documentFiles, 'getPdfNativePageSizes');
        }
    });

    it('keeps million-page metric hydration sparse and cancels a far scroll', async () => {
        const pageCount = 1_000_000;
        const farPage = {
            cleanup: vi.fn(),
            getViewport: vi.fn(() => ({
                width: 320,
                height: 520,
            })),
        };
        const farPageReady = Promise.withResolvers<typeof farPage>();
        const getPage = vi.fn(async (pageNumber: number) => {
            if (pageNumber === 1) {
                return {
                    cleanup: vi.fn(),
                    getViewport: vi.fn(() => ({
                        width: 300,
                        height: 500,
                    })),
                };
            }
            return farPageReady.promise;
        });
        pdfjsState.getDocument.mockReturnValue({
            promise: Promise.resolve({
                numPages: pageCount,
                getPage,
                loadingTask: {destroy: vi.fn()},
            }),
            destroy: vi.fn(),
        });
        electronApi.documentFiles.readFileRange.mockResolvedValue(new Uint8Array([1, 2, 3, 4]));

        const documentState = createPdfDocumentSession();
        const result = await documentState.loadPdf({
            kind: 'path',
            path: requireDocumentRef('/tmp/million-pages.pdf'),
            size: 2048,
        });

        expect(result).not.toBeNull();
        expect(documentState.numPages.value).toBe(pageCount);
        expect(documentState.pageMetrics.value.length).toBe(1);
        expect(Object.keys(documentState.pageMetrics.value)).toEqual(['0']);

        const farScroll = documentState.ensurePageMetricsInRange(pageCount - 1, pageCount);
        await vi.waitFor(() => {
            expect(getPage).toHaveBeenCalledTimes(3);
        });

        documentState.cleanup();
        farPageReady.resolve(farPage);

        await expect(farScroll).resolves.toBe(false);
        expect(farPage.cleanup).toHaveBeenCalled();
        expect(documentState.pageMetrics.value).toEqual([]);
        expect(documentState.numPages.value).toBe(0);
    });

    it('settles metric hydration when PDF.js destroys its transport during cleanup', async () => {
        const pendingPage = Promise.withResolvers<never>();
        const getPage = vi.fn(async (pageNumber: number) => {
            if (pageNumber === 1) {
                return {
                    cleanup: vi.fn(),
                    getViewport: vi.fn(() => ({
                        width: 300,
                        height: 500,
                    })),
                };
            }
            return pendingPage.promise;
        });
        pdfjsState.getDocument.mockReturnValue({
            promise: Promise.resolve({
                numPages: sparsePageCount,
                getPage,
                loadingTask: {destroy: vi.fn()},
            }),
            destroy: vi.fn(),
        });
        electronApi.documentFiles.readFileRange.mockResolvedValue(new Uint8Array([1, 2, 3, 4]));

        const documentState = createPdfDocumentSession();
        await documentState.loadPdf({
            kind: 'path',
            path: requireDocumentRef('/tmp/transport-destroyed.pdf'),
            size: 2048,
        });

        const hydration = documentState.ensurePageMetricsInRange(2, 3);
        await vi.waitFor(() => {
            expect(getPage).toHaveBeenCalledTimes(3);
        });

        documentState.cleanup();
        pendingPage.reject(new Error('Transport destroyed'));

        await expect(hydration).resolves.toBe(false);
    });

    it('uses the largest measured page as the fit baseline when page sizes differ', async () => {
        const getPage = vi.fn(async (pageNumber: number) => {
            const metrics = [
                {
                    width: 180,
                    height: 240,
                },
                {
                    width: 612,
                    height: 792,
                },
                {
                    width: 320,
                    height: 640,
                },
            ];
            const metric = metrics[pageNumber - 1]!;
            return {getViewport: vi.fn(() => metric)};
        });
        pdfjsState.getDocument.mockReturnValue({
            promise: Promise.resolve({
                numPages: 3,
                getPage,
                loadingTask: {destroy: vi.fn()},
            }),
            destroy: vi.fn(),
        });
        electronApi.documentFiles.readFileRange.mockResolvedValue(new Uint8Array([1, 2, 3, 4]));

        const documentState = createPdfDocumentSession();
        const result = await documentState.loadPdf({
            kind: 'path',
            path: requireDocumentRef('/tmp/mixed-sizes.pdf'),
            size: 1024,
        });

        expect(result).not.toBeNull();
        expect(documentState.basePageWidth.value).toBe(612);
        expect(documentState.basePageHeight.value).toBe(792);
        expect(documentState.pageMetrics.value).toEqual([
            {
                width: 180,
                height: 240,
            },
            {
                width: 612,
                height: 792,
            },
            {
                width: 320,
                height: 640,
            },
        ]);
        expect(getPage).toHaveBeenCalledTimes(3);
        await expect(documentState.ensurePageMetricsInRange(2, 3)).resolves.toBe(false);
        expect(getPage).toHaveBeenCalledTimes(3);
    });

    it('returns null and clears loading when initial range read fails', async () => {
        electronApi.documentFiles.readFileRange.mockRejectedValue(new Error('read failed'));

        const documentState = createPdfDocumentSession();
        const result = await documentState.loadPdf({
            kind: 'path',
            path: requireDocumentRef('/tmp/b.pdf'),
            size: 7,
        });

        expect(result).toBeNull();
        expect(documentState.acceptedSource.value).toBeNull();
        expect(documentState.isLoading.value).toBe(false);
        expect(documentState.loadError.value).toBeInstanceOf(Error);
        expect((documentState.loadError.value as Error).message).toBe('read failed');
        expect(loggerError).toHaveBeenCalledWith('pdf-document', 'Failed to load PDF', expect.any(Error), {
            code: 'RENDERER_PDF_DOCUMENT_LOAD_FAILED',
        });
    });

    it('fails the load instead of hanging when a later range read rejects', async () => {
        const deferred = Promise.withResolvers<{
            numPages: number;
            getPage: ReturnType<typeof vi.fn>;
            loadingTask: {destroy: ReturnType<typeof vi.fn>};
        }>();
        const destroy = vi.fn(() => {
            deferred.reject(new Error('range load aborted'));
            return Promise.resolve();
        });

        pdfjsState.getDocument.mockReturnValue({
            promise: deferred.promise,
            destroy,
        });

        electronApi.documentFiles.readFileRange
            .mockResolvedValueOnce(new Uint8Array([1, 2, 3, 4]))
            .mockRejectedValueOnce(new Error('late range read failed'));

        const documentState = createPdfDocumentSession();
        const loadPromise = documentState.loadPdf({
            kind: 'path',
            path: requireDocumentRef('/tmp/late-failure.pdf'),
            size: 1024 * 1024 + 512,
        });

        await vi.waitFor(() => {
            expect(pdfjsState.getDocument).toHaveBeenCalledTimes(1);
        });

        const getDocumentArg = pdfjsState.getDocument.mock.calls[0]?.[0] as {range?: MockPdfDataRangeTransport} | undefined;
        expect(getDocumentArg?.range).toBeInstanceOf(MockPdfDataRangeTransport);

        getDocumentArg?.range?.requestDataRange?.(1024 * 1024, 1024 * 1024 + 512);

        await expect(loadPromise).resolves.toBeNull();
        expect(documentState.isLoading.value).toBe(false);
        expect(documentState.pdfDocument.value).toBeNull();
        expect(destroy).toHaveBeenCalledTimes(1);
        expect(getDocumentArg?.range?.abort).toHaveBeenCalledTimes(1);
        expect(loggerError).toHaveBeenNthCalledWith(1, 'pdf-document', 'Failed to read PDF range chunk', expect.any(Error), {
            code: 'RENDERER_PDF_RANGE_READ_FAILED',
        });
        expect(loggerError).toHaveBeenNthCalledWith(2, 'pdf-document', 'Failed to load PDF', expect.any(Error), rangeReadFailureReceipt);
    });

    it.each([{staleReadOutcome: 'resolves'}, {staleReadOutcome: 'rejects'}] as const)(
        'lets load B finish before stale load A $staleReadOutcome its pending range read',
        async ({staleReadOutcome}) => {
            const chunkLength = 1024 * 1024;
            const requestedStart = chunkLength;
            const requestedEnd = requestedStart + chunkLength;
            const fileSize = 4 * chunkLength;
            const staleRead = Promise.withResolvers<Uint8Array>();
            const stalePlatformReadSettled = Promise.withResolvers<undefined>();
            const createDocument = (id: string) => ({
                id,
                numPages: 1,
                getPage: vi.fn(async () => ({
                    cleanup: vi.fn(),
                    getViewport: vi.fn(() => ({
                        width: 100,
                        height: 200,
                    })),
                })),
                loadingTask: {destroy: vi.fn(() => Promise.resolve())},
            });
            const documentA = createDocument('a');
            const documentB = createDocument('b');
            const loadBResult = Promise.withResolvers<typeof documentB>();

            pdfjsState.getDocument
                .mockReturnValueOnce({
                    promise: Promise.resolve(documentA),
                    destroy: vi.fn(() => Promise.resolve()),
                })
                .mockReturnValueOnce({
                    promise: loadBResult.promise,
                    destroy: vi.fn(() => Promise.resolve()),
                });
            electronApi.documentFiles.readFileRange.mockImplementation(async (path: string, offset: number, length: number) => {
                if (path === '/tmp/range-session-a.pdf' && offset === requestedStart) {
                    return staleRead.promise.then(
                        (data) => {
                            stalePlatformReadSettled.resolve(undefined);
                            return data;
                        },
                        (error: unknown) => {
                            stalePlatformReadSettled.resolve(undefined);
                            throw error;
                        },
                    );
                }
                return new Uint8Array(length);
            });

            const documentState = createPdfDocumentSession();
            const sourceA = {
                kind: 'path',
                path: requireDocumentRef('/tmp/range-session-a.pdf'),
                size: fileSize,
            } as const;
            const sourceB = {
                kind: 'path',
                path: requireDocumentRef('/tmp/range-session-b.pdf'),
                size: fileSize,
            } as const;

            await expect(documentState.loadPdf(sourceA)).resolves.toEqual(expect.objectContaining({document: documentA}));
            const rangeA = (pdfjsState.getDocument.mock.calls[0]?.[0] as {range?: MockPdfDataRangeTransport} | undefined)?.range;
            expect(rangeA).toBeInstanceOf(MockPdfDataRangeTransport);
            rangeA?.onDataRange.mockClear();
            rangeA?.requestDataRange?.(requestedStart, requestedEnd);
            await vi.waitFor(() => {
                expect(electronApi.documentFiles.readFileRange).toHaveBeenCalledWith(sourceA.path, requestedStart, chunkLength);
            });

            const loadB = documentState.loadPdf(sourceB);
            await vi.waitFor(() => {
                expect(pdfjsState.getDocument).toHaveBeenCalledTimes(2);
            });
            const rangeB = (pdfjsState.getDocument.mock.calls[1]?.[0] as {range?: MockPdfDataRangeTransport} | undefined)?.range;
            expect(rangeB).toBeInstanceOf(MockPdfDataRangeTransport);
            rangeB?.onDataRange.mockClear();
            rangeB?.requestDataRange?.(requestedStart, requestedEnd);

            await vi.waitFor(() => {
                expect(rangeB?.onDataRange).toHaveBeenCalledOnce();
            });
            loadBResult.resolve(documentB);
            await expect(loadB).resolves.toEqual(expect.objectContaining({document: documentB}));
            expect(documentState.pdfDocument.value).toBe(documentB);
            expect(documentState.acceptedSource.value).toBe(sourceB);

            if (staleReadOutcome === 'resolves') {
                staleRead.resolve(new Uint8Array(chunkLength));
            } else {
                staleRead.reject(new Error('stale range A failed'));
            }
            await stalePlatformReadSettled.promise;
            await new Promise<void>((resolve) => {
                setTimeout(resolve, 0);
            });

            expect(rangeA?.onDataRange).not.toHaveBeenCalled();
            expect(rangeB?.onDataRange).toHaveBeenCalledOnce();
            expect(rangeB?.abort).not.toHaveBeenCalled();
            expect(documentB.loadingTask.destroy).not.toHaveBeenCalled();
            expect(documentState.pdfDocument.value).toBe(documentB);
            expect(documentState.acceptedSource.value).toBe(sourceB);
            expect(documentState.loadError.value).toBeNull();
            expect(loggerError).not.toHaveBeenCalledWith('pdf-document', 'Failed to read PDF range chunk', expect.anything());
        },
    );

    it('fulfills a PDF.js range request with multiple platform reads when a read is short', async () => {
        const deferred = Promise.withResolvers<{
            numPages: number;
            getPage: ReturnType<typeof vi.fn>;
            loadingTask: {destroy: ReturnType<typeof vi.fn>};
        }>();
        const destroy = vi.fn(() => Promise.resolve());

        pdfjsState.getDocument.mockReturnValue({
            promise: deferred.promise,
            destroy,
        });

        const requestedStart = 5 * 1024 * 1024;
        const requestedEnd = requestedStart + 12;
        electronApi.documentFiles.readFileRange.mockImplementation(async (_path: string, offset: number, length: number) => {
            if (offset === requestedStart) {
                expect(length).toBe(12);
                return new Uint8Array(8);
            }
            if (offset === requestedStart + 8) {
                expect(length).toBe(4);
                return new Uint8Array(4);
            }
            return new Uint8Array(Math.min(length, 4));
        });

        const documentState = createPdfDocumentSession();
        const loadPromise = documentState.loadPdf({
            kind: 'path',
            path: requireDocumentRef('/tmp/short-range-read.pdf'),
            size: 20 * 1024 * 1024,
        });

        await vi.waitFor(() => {
            expect(pdfjsState.getDocument).toHaveBeenCalledTimes(1);
        });

        const getDocumentArg = pdfjsState.getDocument.mock.calls[0]?.[0] as {range?: MockPdfDataRangeTransport} | undefined;
        const range = getDocumentArg?.range;
        expect(range).toBeInstanceOf(MockPdfDataRangeTransport);
        range?.onDataRange.mockClear();

        range?.requestDataRange?.(requestedStart, requestedEnd);
        await vi.waitFor(() => {
            expect(range?.onDataRange).toHaveBeenCalledTimes(1);
        });

        expect(electronApi.documentFiles.readFileRange).toHaveBeenCalledWith('/tmp/short-range-read.pdf', requestedStart, 12);
        expect(electronApi.documentFiles.readFileRange).toHaveBeenCalledWith('/tmp/short-range-read.pdf', requestedStart + 8, 4);
        expect(range?.onDataRange.mock.calls[0]?.[0]).toBe(requestedStart);
        expect(range?.onDataRange.mock.calls[0]?.[1]).toHaveLength(12);

        deferred.resolve({
            numPages: 1,
            getPage: vi.fn(async () => ({
                cleanup: vi.fn(),
                getViewport: vi.fn(() => ({
                    width: 100,
                    height: 200,
                })),
            })),
            loadingTask: {destroy: destroy},
        });

        await expect(loadPromise).resolves.not.toBeNull();
    });

    it('invalidates an accepted document when a later range read rejects', async () => {
        const documentDestroy = vi.fn();
        const taskDestroy = vi.fn(() => Promise.resolve());
        pdfjsState.getDocument.mockReturnValue({
            promise: Promise.resolve({
                numPages: 1,
                getPage: vi.fn(async () => ({
                    cleanup: vi.fn(),
                    getViewport: vi.fn(() => ({
                        width: 100,
                        height: 200,
                    })),
                })),
                loadingTask: {destroy: documentDestroy},
            }),
            destroy: taskDestroy,
        });
        electronApi.documentFiles.readFileRange.mockResolvedValue(new Uint8Array([1, 2, 3, 4]));

        const documentState = createPdfDocumentSession();
        await expect(
            documentState.loadPdf({
                kind: 'path',
                path: requireDocumentRef('/tmp/post-load-range-failure.pdf'),
                size: 1024 * 1024 * 2 + 512,
            }),
        ).resolves.not.toBeNull();

        const range = (pdfjsState.getDocument.mock.calls[0]?.[0] as {range?: MockPdfDataRangeTransport} | undefined)?.range;
        expect(documentState.pdfDocument.value).not.toBeNull();

        const postLoadReadError = new Error('post-load read failed');
        electronApi.documentFiles.readFileRange.mockRejectedValue(postLoadReadError);
        range?.requestDataRange?.(1024 * 1024, 1024 * 1024 + 512);

        await vi.waitFor(() => {
            expect(documentState.pdfDocument.value).toBeNull();
            expect(documentState.loadState.value.status).toBe('failed');
        });

        expect(documentState.loadError.value).toBe(postLoadReadError);
        expect(documentState.acceptedSource.value).toBeNull();
        expect(documentState.isLoading.value).toBe(false);
        expect(documentState.numPages.value).toBe(0);
        expect(taskDestroy).toHaveBeenCalledOnce();
        expect(documentDestroy).toHaveBeenCalledTimes(1);
        expect(range?.abort).toHaveBeenCalledTimes(1);
    });

    it('keeps the accepted source bound to load B when stale load A resolves afterward', async () => {
        const staleDocument = {
            numPages: 1,
            getPage: vi.fn(async () => ({
                getViewport: vi.fn(() => ({
                    width: 100,
                    height: 200,
                })),
            })),
            loadingTask: {destroy: vi.fn(() => Promise.resolve())},
        };
        const currentDocument = {
            numPages: 1,
            getPage: vi.fn(async () => ({
                getViewport: vi.fn(() => ({
                    width: 300,
                    height: 400,
                })),
            })),
            loadingTask: {destroy: vi.fn(() => Promise.resolve())},
        };
        const staleLoad = Promise.withResolvers<typeof staleDocument>();
        pdfjsState.getDocument
            .mockReturnValueOnce({
                promise: staleLoad.promise,
                ...staleDocument.loadingTask,
            })
            .mockReturnValueOnce({
                promise: Promise.resolve(currentDocument),
                ...currentDocument.loadingTask,
            });

        const documentState = createPdfDocumentSession();
        const sourceA = new Blob([Uint8Array.of(1)]);
        const sourceB = new Blob([Uint8Array.of(2)]);
        const loadA = documentState.loadPdf(sourceA);
        await vi.waitFor(() => {
            expect(pdfjsState.getDocument).toHaveBeenCalledTimes(1);
        });

        const loadB = documentState.loadPdf(sourceB);
        await expect(loadB).resolves.toEqual(expect.objectContaining({document: currentDocument}));
        expect(documentState.pdfDocument.value).toBe(currentDocument);
        expect(documentState.acceptedSource.value).toBe(sourceB);

        staleLoad.resolve(staleDocument);
        await expect(loadA).resolves.toBeNull();

        expect(documentState.pdfDocument.value).toBe(currentDocument);
        expect(documentState.acceptedSource.value).toBe(sourceB);
        expect(staleDocument.loadingTask.destroy).toHaveBeenCalledOnce();
    });

    it('reclaims nothing of an inactive document while a save runs', async () => {
        const pageCleanup = vi.fn();
        const documentCleanup = vi.fn();
        pdfjsState.getDocument.mockReturnValue({
            promise: Promise.resolve({
                numPages: 1,
                getPage: vi.fn(async () => ({
                    cleanup: pageCleanup,
                    getViewport: vi.fn(() => ({
                        width: 100,
                        height: 200,
                    })),
                })),
                cleanup: documentCleanup,
                loadingTask: {destroy: vi.fn()},
            }),
            destroy: vi.fn(),
        });
        const active = ref(true);
        const isAnySaving = ref(false);
        const documentState = createPdfDocumentSession({isAnySaving});
        const invalidation = vi.fn(async () => undefined);
        documentState
            .attachView({isActive: computed(() => active.value)})
            .subscribe((transition) => (transition.phase === 'invalidated' ? invalidation() : undefined));
        // Lets the deactivation finish its queued cleanup step. The same
        // flush must reclaim once the save is over, below, so it is long enough.
        const settleDeactivation = async (deactivations: number) => {
            active.value = false;
            await nextTick();
            await vi.waitFor(() => expect(invalidation).toHaveBeenCalledTimes(deactivations));
            for (let turn = 0; turn < 20; turn += 1) {
                await Promise.resolve();
            }
        };

        await documentState.loadPdf(new Blob([Uint8Array.of(1)]));
        await documentState.getPage(requirePageNumber(1, 1));
        isAnySaving.value = true;
        await settleDeactivation(1);

        expect(pageCleanup).not.toHaveBeenCalled();
        expect(documentCleanup).not.toHaveBeenCalled();

        isAnySaving.value = false;
        active.value = true;
        await nextTick();
        await documentState.getPage(requirePageNumber(1, 1));
        await settleDeactivation(2);

        expect(pageCleanup).toHaveBeenCalled();
        expect(documentCleanup).toHaveBeenCalledOnce();
    });

    it('finishes accepted document teardown before submitting the next PDF.js load', async () => {
        const firstDestroy = Promise.withResolvers<undefined>();
        const firstTaskDestroy = vi.fn(() => Promise.resolve());
        const firstDocumentDestroy = vi.fn(() => firstDestroy.promise);
        const secondDocumentDestroy = vi.fn(() => Promise.resolve());
        const createDocument = (destroy: ReturnType<typeof vi.fn>) => ({
            numPages: 1,
            getPage: vi.fn(async () => ({
                cleanup: vi.fn(),
                getViewport: vi.fn(() => ({
                    width: 100,
                    height: 200,
                })),
            })),
            loadingTask: {destroy: destroy},
        });

        pdfjsState.getDocument
            .mockReturnValueOnce({
                promise: Promise.resolve(createDocument(firstDocumentDestroy)),
                destroy: firstTaskDestroy,
            })
            .mockReturnValueOnce({
                promise: Promise.resolve(createDocument(secondDocumentDestroy)),
                destroy: vi.fn(() => Promise.resolve()),
            });
        electronApi.documentFiles.readFileRange.mockResolvedValue(Uint8Array.of(1, 2, 3, 4));

        const documentState = createPdfDocumentSession();
        await expect(
            documentState.loadPdf({
                kind: 'path',
                path: requireDocumentRef('/tmp/first.pdf'),
                size: 2048,
            }),
        ).resolves.not.toBeNull();

        documentState.cleanup();
        await vi.waitFor(() => {
            expect(firstDocumentDestroy).toHaveBeenCalledOnce();
        });

        electronApi.documentFiles.readFileRange.mockClear();
        const secondLoad = documentState.loadPdf({
            kind: 'path',
            path: requireDocumentRef('/tmp/second.pdf'),
            size: 2048,
        });
        await Promise.resolve();
        await Promise.resolve();

        expect(firstTaskDestroy).not.toHaveBeenCalled();
        expect(pdfjsState.getDocument).toHaveBeenCalledTimes(1);
        expect(electronApi.documentFiles.readFileRange).not.toHaveBeenCalled();

        firstDestroy.resolve(undefined);

        await expect(secondLoad).resolves.not.toBeNull();
        expect(pdfjsState.getDocument).toHaveBeenCalledTimes(2);
        expect(electronApi.documentFiles.readFileRange).toHaveBeenCalled();
    });

    it('settles invalidation cancellation and its page lease before destroying the PDF.js document', async () => {
        const events: string[] = [];
        const render = Promise.withResolvers<undefined>();
        const page = {
            cleanup: vi.fn(() => events.push('page-cleanup')),
            getViewport: vi.fn(() => ({
                width: 100,
                height: 200,
            })),
            pageNumber: requirePageNumber(1),
        };
        const documentDestroy = vi.fn(async () => {
            events.push('document-destroy');
        });
        pdfjsState.getDocument.mockReturnValue({
            promise: Promise.resolve({
                numPages: 1,
                getPage: vi.fn(async () => page),
                loadingTask: {destroy: documentDestroy},
            }),
            destroy: vi.fn(() => Promise.resolve()),
        });
        electronApi.documentFiles.readFileRange.mockResolvedValue(Uint8Array.of(1, 2, 3, 4));
        const source = shallowRef<Blob | null>(new Blob([Uint8Array.of(1)]));
        const documentState = createPdfDocumentSession({src: computed(() => source.value)});
        const view = documentState.attachView();
        await documentState.loadPdf(source.value!);
        const scheduler = documentState.rasterScheduler!;
        const demand = {
            consumerGeneration: 1,
            documentFence: scheduler.documentFence,
            estimatedPixels: 100,
            lane: 'viewport-visible',
            ordinal: 1,
            pageNumber: requirePageNumber(1),
            renderKey: 'initial',
            retention: 'render-cache',
        } as const;
        const cancel = vi.fn(() => {
            events.push('render-cancel');
        });
        const renderTask: IPdfRenderTask = {
            cancel,
            imageCoordinates: null,
            onContinue: vi.fn(),
            onError: vi.fn(),
            promise: render.promise,
            separateAnnots: false,
        };
        scheduler.setDemand({
            sourceId: 'viewport',
            input: [demand],
            policy: {
                expand: (input) => input,
                compareWithinLane: () => 0,
            },
            target: {
                id: 'viewport',
                prepare: async () => ({}),
                start: () => renderTask,
                commit: () => true,
                discard: vi.fn(),
                release: vi.fn(),
            },
        });
        await vi.waitFor(() => expect(scheduler.snapshot().inFlightPages).toHaveLength(1));
        view.subscribe(async (transition) => {
            if (transition.phase !== 'invalidated') {
                return;
            }
            await scheduler.cancelSource('viewport');
            events.push('invalidation-settled');
        });

        source.value = null;
        documentState.admit(createPdfSourceJob('clear', {src: source}));
        await vi.waitFor(() => expect(cancel).toHaveBeenCalledOnce());

        expect(documentDestroy).not.toHaveBeenCalled();
        expect(page.cleanup).not.toHaveBeenCalled();

        render.resolve(undefined);
        await vi.waitFor(() => expect(documentDestroy).toHaveBeenCalledOnce());

        expect(events).toEqual(['render-cancel', 'invalidation-settled', 'page-cleanup', 'document-destroy']);
    });

    it('does not destroy PDF.js while cancelled page preparation is still running', async () => {
        const events: string[] = [];
        const operatorList = Promise.withResolvers<{
            fnArray: number[];
            argsArray: unknown[][];
        }>();
        const prepareStarted = vi.fn();
        const startCalled = vi.fn();
        const page = {
            cleanup: vi.fn(() => events.push('page-cleanup')),
            getOperatorList: vi.fn(() => operatorList.promise),
            getViewport: vi.fn(() => ({
                width: 100,
                height: 200,
            })),
            pageNumber: 1,
        };
        const documentDestroy = vi.fn(async () => {
            events.push('document-destroy');
        });
        pdfjsState.getDocument.mockReturnValue({
            promise: Promise.resolve({
                numPages: 1,
                getPage: vi.fn(async () => page),
                loadingTask: {destroy: documentDestroy},
            }),
            destroy: vi.fn(() => Promise.resolve()),
        });
        electronApi.documentFiles.readFileRange.mockResolvedValue(Uint8Array.of(1, 2, 3, 4));
        const source = new Blob([Uint8Array.of(1)]);
        const documentState = createPdfDocumentSession({src: computed(() => source)});
        await documentState.loadPdf(source);
        const scheduler = documentState.rasterScheduler!;
        scheduler.setDemand({
            sourceId: 'viewport',
            input: [
                {
                    consumerGeneration: 1,
                    documentFence: scheduler.documentFence,
                    estimatedPixels: 100,
                    lane: 'viewport-visible',
                    ordinal: 1,
                    pageNumber: requirePageNumber(1),
                    renderKey: 'preparing',
                    retention: 'render-cache',
                } as const,
            ],
            policy: {
                expand: (input) => input,
                compareWithinLane: () => 0,
            },
            target: {
                id: 'viewport',
                prepare: async (_demand, leasedPage, signal, captureSettlement) =>
                    runCoordinatedPdfPageOperation({
                        owner: 'viewport',
                        pageNumber: requirePageNumber(leasedPage.pageNumber),
                        pdfPage: leasedPage,
                        priority: 100,
                        signal,
                        captureSettlement,
                        operation: async () => {
                            prepareStarted();
                            events.push('preparation-start');
                            const result = await leasedPage.getOperatorList();
                            events.push('preparation-settled');
                            return result;
                        },
                    }).then(
                        () => (signal.aborted ? null : {}),
                        () => null,
                    ),
                start: () => {
                    startCalled();
                    throw new Error('Cancelled preparation must not start a render');
                },
                commit: () => true,
                discard: vi.fn(),
                release: vi.fn(),
            },
        });
        await vi.waitFor(() => expect(prepareStarted).toHaveBeenCalledOnce());

        documentState.cleanup();
        expect(scheduler.snapshot().accepting).toBe(false);

        expect(documentDestroy).not.toHaveBeenCalled();
        expect(page.cleanup).not.toHaveBeenCalled();
        expect(startCalled).not.toHaveBeenCalled();

        operatorList.resolve({
            fnArray: [],
            argsArray: [],
        });
        await vi.waitFor(() => expect(documentDestroy).toHaveBeenCalledOnce());

        expect(startCalled).not.toHaveBeenCalled();
        expect(events).toEqual(['preparation-start', 'preparation-settled', 'page-cleanup', 'document-destroy']);
    });

    it('defers cache cleanup for active page leases until release', async () => {
        const loadedPages = new Map<
            number,
            Array<{
                cleanup: ReturnType<typeof vi.fn>;
                getViewport: ReturnType<typeof vi.fn>;
                pageNumber: number;
            }>
        >();
        const getPage = vi.fn(async (pageNumber: number) => {
            const page = {
                cleanup: vi.fn(),
                getViewport: vi.fn(() => ({
                    width: 200,
                    height: 400,
                })),
                pageNumber,
            };
            loadedPages.set(pageNumber, [...(loadedPages.get(pageNumber) ?? []), page]);
            return page;
        });
        pdfjsState.getDocument.mockReturnValue({
            promise: Promise.resolve({
                numPages: 2,
                getPage,
                loadingTask: {destroy: vi.fn()},
            }),
            destroy: vi.fn(),
        });
        electronApi.documentFiles.readFileRange.mockResolvedValue(new Uint8Array([1, 2, 3, 4]));

        const active = ref(true);
        const documentState = createPdfDocumentSession();
        documentState.attachView({isActive: computed(() => active.value)});
        await documentState.loadPdf({
            kind: 'path',
            path: requireDocumentRef('/tmp/deferred-lease-cleanup.pdf'),
            size: 2048,
        });
        getPage.mockClear();
        const pageLease = await documentState.leasePage(requirePageNumber(1));
        // No view shows the document any more, so its page cache is reclaimed.
        active.value = false;
        await vi.waitFor(() => expect(loadedPages.get(2)?.[0]?.cleanup).toHaveBeenCalledOnce());

        expect(loadedPages.get(1)?.[0]?.cleanup).not.toHaveBeenCalled();

        pageLease.release();

        expect(loadedPages.get(1)?.[0]?.cleanup).toHaveBeenCalledTimes(1);

        await documentState.getPage(requirePageNumber(1));

        expect(getPage).toHaveBeenCalledOnce();
        expect(loadedPages.get(1)?.[1]?.cleanup).not.toHaveBeenCalled();
    });

    it('switches low-tier PDF.js fallback opens above the low-tier cutoff directly to explicit sparse layout and hydrates on demand', async () => {
        const pageCount = PDF_LOW_TIER_FALLBACK_GEOMETRY_DENSE_LIMIT + 372;
        const lowProfile = performanceProfileModule.resolvePerformanceProfile({
            tier: 'low',
            hardwareConcurrency: 2,
            totalMemoryBytes: 4 * 1024 ** 3,
        });
        const profileSpy = vi.spyOn(performanceProfileModule, 'getPerformanceProfile').mockReturnValue(lowProfile);
        const getPage = vi.fn(async (pageNumber: number) => ({
            cleanup: vi.fn(),
            getViewport: vi.fn(() =>
                pageNumber === 250
                    ? {width: 842, height: 595, rotation: 90, userUnit: 2}
                    : {width: 612, height: 792, rotation: 0, userUnit: 1},
            ),
        }));
        pdfjsState.getDocument.mockReturnValue({
            promise: Promise.resolve({
                numPages: pageCount,
                getPage,
                loadingTask: {destroy: vi.fn()},
            }),
            destroy: vi.fn(),
        });
        electronApi.documentFiles.readFileRange.mockResolvedValue(new Uint8Array([1, 2, 3, 4]));

        const documentState = createPdfDocumentSession();
        try {
            const result = await documentState.loadPdf({
                kind: 'path',
                path: requireDocumentRef('/tmp/low-tier-fallback-500.pdf'),
                size: 4096,
            });

            expect(result).not.toBeNull();
            expect(PDF_PAGE_METRICS_DENSE_LIMIT).toBe(20_000);
            expect(documentState.numPages.value).toBe(pageCount);
            expect(getPage).toHaveBeenCalledTimes(1);
            expect(getPage).toHaveBeenCalledWith(1);
            expect(isExplicitSparsePageMetrics(documentState.pageMetrics.value)).toBe(true);

            const normalized = normalizePageMetrics({
                pageMetrics: documentState.pageMetrics.value,
                totalPages: pageCount,
                fallbackWidth: documentState.basePageWidth.value,
                fallbackHeight: documentState.basePageHeight.value,
            });
            const layout = buildPageLayoutMetrics({
                pageMetrics: normalized,
                pageMetricsVersion: documentState.pageMetricsVersion.value,
                totalPages: pageCount,
                viewMode: 'facing',
                scale: 1,
                gap: 16,
                paddingTop: 16,
            });
            expect(layout?.base.isSparse).toBe(true);

            await expect(documentState.ensurePageMetricsInRange(249, 250)).resolves.toBe(true);
            expect(getPage).toHaveBeenCalledTimes(3);
            expect(documentState.pageMetrics.value[249]).toEqual({
                width: 842,
                height: 595,
                rotation: 90,
                userUnit: 2,
            });
            expect(documentState.basePageWidth.value).toBe(842);
        } finally {
            documentState.cleanup();
            profileSpy.mockRestore();
        }
    });

    it('bounds low-tier PDF.js fallback scan concurrency to at most 4 while keeping high-tier eager fallback untouched', async () => {
        const lowProfile = performanceProfileModule.resolvePerformanceProfile({
            tier: 'low',
            hardwareConcurrency: 2,
            totalMemoryBytes: 4 * 1024 ** 3,
        });
        const highProfile = performanceProfileModule.resolvePerformanceProfile({
            tier: 'high',
            hardwareConcurrency: 12,
            totalMemoryBytes: 32 * 1024 ** 3,
        });

        async function measureConcurrencyAndScan(
            pageCount: number,
            profile: ReturnType<typeof performanceProfileModule.resolvePerformanceProfile>,
        ) {
            const profileSpy = vi.spyOn(performanceProfileModule, 'getPerformanceProfile').mockReturnValue(profile);
            let inFlight = 0;
            let peakInFlight = 0;
            const getPage = vi.fn(async () => {
                inFlight += 1;
                peakInFlight = Math.max(peakInFlight, inFlight);
                await Promise.resolve();
                inFlight -= 1;
                return {
                    cleanup: vi.fn(),
                    getViewport: vi.fn(() => ({width: 612, height: 792, rotation: 0, userUnit: 1})),
                };
            });
            pdfjsState.getDocument.mockReturnValue({
                promise: Promise.resolve({
                    numPages: pageCount,
                    getPage,
                    loadingTask: {destroy: vi.fn()},
                }),
                destroy: vi.fn(),
            });
            electronApi.documentFiles.readFileRange.mockResolvedValue(new Uint8Array([1, 2, 3, 4]));
            const session = createPdfDocumentSession();
            try {
                await session.loadPdf({
                    kind: 'path',
                    path: requireDocumentRef(`/tmp/fallback-${profile.tier}-${pageCount}.pdf`),
                    size: 2048,
                });
                return {
                    peakInFlight,
                    getPageCalls: getPage.mock.calls.length,
                    isSparse: isExplicitSparsePageMetrics(session.pageMetrics.value),
                };
            } finally {
                session.cleanup();
                profileSpy.mockRestore();
            }
        }

        const lowSmall = await measureConcurrencyAndScan(24, lowProfile);
        expect(lowSmall.getPageCalls).toBe(24);
        expect(lowSmall.peakInFlight).toBeGreaterThanOrEqual(2);
        expect(lowSmall.peakInFlight).toBeLessThanOrEqual(4);
        expect(lowSmall.isSparse).toBe(false);

        const highLarge = await measureConcurrencyAndScan(PDF_LOW_TIER_FALLBACK_GEOMETRY_DENSE_LIMIT + 32, highProfile);
        expect(highLarge.getPageCalls).toBe(PDF_LOW_TIER_FALLBACK_GEOMETRY_DENSE_LIMIT + 32);
        expect(highLarge.peakInFlight).toBeGreaterThan(4);
        expect(highLarge.isSparse).toBe(false);
    });

    it('preserves revision-verified Blob bulk native geometry eligibility up to PDF_PAGE_METRICS_DENSE_LIMIT on low-tier hosts', async () => {
        const pageCount = 1_500;
        const lowProfile = performanceProfileModule.resolvePerformanceProfile({
            tier: 'low',
            hardwareConcurrency: 2,
            totalMemoryBytes: 4 * 1024 ** 3,
        });
        const profileSpy = vi.spyOn(performanceProfileModule, 'getPerformanceProfile').mockReturnValue(lowProfile);
        const path = requireDocumentRef('/tmp/blob-bulk-low-tier.pdf');
        const revision = requireDocumentRevisionToken('rev-blob-1500');
        const getPdfNativePageSizes = vi.fn(async () => ({
            kind: 'exact' as const,
            documentRef: path,
            documentRevisionToken: revision,
            pageCount,
            pages: Array.from({length: pageCount}, (_, index) => ({
                pageNumber: requirePageNumber(index + 1),
                xPoints: 0,
                yPoints: 0,
                widthPoints: 612,
                heightPoints: 792,
                rotation: 0 as const,
                userUnit: 1,
            })),
        }));
        electronApi.documentFiles.getPdfNativePageSizes = getPdfNativePageSizes;
        const getPage = vi.fn(async () => ({
            cleanup: vi.fn(),
            getViewport: vi.fn(() => ({width: 612, height: 792, rotation: 0, userUnit: 1})),
        }));
        pdfjsState.getDocument.mockReturnValue({
            promise: Promise.resolve({
                numPages: pageCount,
                getPage,
                loadingTask: {destroy: vi.fn()},
            }),
            destroy: vi.fn(),
        });

        const session = createPdfDocumentSession({
            workingCopyPath: ref(path),
            documentRevisionToken: ref(revision),
        });
        try {
            const loaded = await session.loadPdf(new Blob(['%PDF-1.7']));
            expect(loaded).not.toBeNull();
            expect(getPdfNativePageSizes).toHaveBeenCalledOnce();
            expect(session.pageMetrics.value).toHaveLength(pageCount);
            expect(isExplicitSparsePageMetrics(session.pageMetrics.value)).toBe(false);
            // Page 1 verification only; no fallback scan.
            expect(getPage).toHaveBeenCalledTimes(1);
        } finally {
            session.cleanup();
            profileSpy.mockRestore();
            Reflect.deleteProperty(electronApi.documentFiles, 'getPdfNativePageSizes');
        }
    });

    it('keeps sparse mode across numPages publish, page rotation, snapshot isolation, Fit Width spreads, and transient sampling', async () => {
        const {normalizePageMetrics, resolvePdfFitWidthRowWidths} = await import('@app/modules/document-viewer/public');
        const pageCount = 500;
        const lowProfile = performanceProfileModule.resolvePerformanceProfile({
            tier: 'low',
            hardwareConcurrency: 2,
            totalMemoryBytes: 4 * 1024 ** 3,
        });
        const profileSpy = vi.spyOn(performanceProfileModule, 'getPerformanceProfile').mockReturnValue(lowProfile);
        const pageProxies = new Map<number, {cleanup: ReturnType<typeof vi.fn>; getViewport: ReturnType<typeof vi.fn>}>();
        const getPage = vi.fn(async (pageNumber: number) => {
            let proxy = pageProxies.get(pageNumber);
            if (!proxy) {
                const width = pageNumber === 250 ? 1000 : 612;
                proxy = {
                    cleanup: vi.fn(),
                    getViewport: vi.fn(() => ({width, height: 792, rotation: 0, userUnit: 1})),
                };
                pageProxies.set(pageNumber, proxy);
            }
            return proxy;
        });
        pdfjsState.getDocument.mockReturnValue({
            promise: Promise.resolve({
                numPages: pageCount,
                getPage,
                loadingTask: {destroy: vi.fn()},
            }),
            destroy: vi.fn(),
        });

        const session = createPdfDocumentSession();
        let sparseWhenNumPagesPublished: boolean | null = null;
        const stopWatch = watch(
            session.numPages,
            (nextCount) => {
                if (nextCount === pageCount && sparseWhenNumPagesPublished === null) {
                    sparseWhenNumPagesPublished = isExplicitSparsePageMetrics(session.pageMetrics.value);
                }
            },
            {flush: 'sync'},
        );
        try {
            await session.loadPdf(new Blob(['%PDF-1.7']));
            // Fix 4: sparse mode is active synchronously before numPages triggers layout watchers.
            expect(sparseWhenNumPagesPublished).toBe(true);
            expect(isExplicitSparsePageMetrics(session.pageMetrics.value)).toBe(true);

            // Fix 1: Fit Width row-width scan includes interior two-page rows in even-length facing-first-single spreads.
            const snapshotBefore = normalizePageMetrics({
                pageMetrics: session.pageMetrics.value,
                totalPages: pageCount,
                fallbackWidth: 612,
                fallbackHeight: 792,
                viewRotation: 0,
            });
            const widthRows = resolvePdfFitWidthRowWidths({
                metrics: snapshotBefore,
                viewMode: 'facing-first-single',
                totalPages: pageCount,
            });
            expect(widthRows.get(1)).toBe(612);
            expect(widthRows.get(2)).toBe(612 * 2);

            // Fix 3: hydrating a later page does NOT mutate an earlier sparse snapshot's indexed reads.
            await session.ensurePageMetricsInRange(250, 250, {retention: 'transient-background'});
            expect(snapshotBefore[249]?.width).toBe(612);
            const snapshotAfter = normalizePageMetrics({
                pageMetrics: session.pageMetrics.value,
                totalPages: pageCount,
                fallbackWidth: 612,
                fallbackHeight: 792,
                viewRotation: 0,
            });
            expect(snapshotAfter[249]?.width).toBe(1000);

            // Fix 2: rotation preview and rollback preserve the explicit sparse marker.
            expect(session.beginPageMutationRotationPreview([1], 90)).toBe(true);
            expect(isExplicitSparsePageMetrics(session.pageMetrics.value)).toBe(true);
            expect(session.cancelPageMutationRotationPreview()).toBe(true);
            expect(isExplicitSparsePageMetrics(session.pageMetrics.value)).toBe(true);
        } finally {
            stopWatch();
            session.cleanup();
            profileSpy.mockRestore();
        }
    });
});
