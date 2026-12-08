import type * as TViMockOriginalModule from '@app/utils/yieldToBrowser';
import type * as TExtractBrowserSearchPageTextModule from '@app/platform/browser-api/extractBrowserSearchPageText';

import {beforeEach, describe, expect, it, vi} from 'vitest';

const mocks = vi.hoisted(() => ({
    assertDocumentRevisionCurrent: vi.fn(),
    cleanupDocument: vi.fn(),
    createPdfjsDocumentInitFromBrowserDocument: vi.fn(),
    destroyDocument: vi.fn(),
    destroyLoadingTask: vi.fn(),
    extractBrowserSearchPageData: vi.fn(),
    getDocument: vi.fn(),
    getPage: vi.fn(),
    pageOps: vi.fn(),
    readableBlob: vi.fn(),
    readableRevision: vi.fn(),
    yieldToBrowser: vi.fn(),
}));

vi.mock('@app/platform/browser-api/browserPageOpsWorkerClient', () => ({runBrowserPageOpsWorkerRequest: mocks.pageOps}));
vi.mock('@app/platform/browserDocumentStore', () => ({
    browserDocumentStore: {
        stat: async () => ({size: 1}),
        read: async () => Uint8Array.of(1),
        readableBlob: mocks.readableBlob,
        readableRevision: mocks.readableRevision,
        assertDocumentRevisionCurrent: mocks.assertDocumentRevisionCurrent,
    },
}));

vi.mock('@app/platform/browser-api/browserPdfjsDocumentInit', () => ({
    createPdfjsDocumentInitFromBrowserDocument: mocks.createPdfjsDocumentInitFromBrowserDocument,
    getPdfjsLib: vi.fn(async () => ({
        OPS: {},
        getDocument: mocks.getDocument,
    })),
}));

vi.mock('@app/utils/yieldToBrowser', async (importOriginal) => ({
    ...(await importOriginal<typeof TViMockOriginalModule>()),
    yieldToBrowser: mocks.yieldToBrowser,
}));

vi.mock('@app/platform/browser-api/extractBrowserSearchPageText', async (importOriginal) => ({
    ...(await importOriginal<typeof TExtractBrowserSearchPageTextModule>()),
    extractBrowserSearchPageData: mocks.extractBrowserSearchPageData,
}));

describe('browserSearchCore', () => {
    beforeEach(() => {
        vi.clearAllMocks();
        mocks.assertDocumentRevisionCurrent.mockResolvedValue(undefined);
        mocks.cleanupDocument.mockResolvedValue(undefined);
        mocks.readableBlob.mockResolvedValue(new Blob([Uint8Array.of(1)]));
        mocks.readableRevision.mockResolvedValue({
            blob: new Blob([Uint8Array.of(1)]),
            token: 'drt1:browser:rev-1',
            byteRevision: 1,
            instance: 1,
        });
        mocks.createPdfjsDocumentInitFromBrowserDocument.mockResolvedValue({url: '/tmp/search.pdf'});
        mocks.destroyDocument.mockResolvedValue(undefined);
        mocks.destroyLoadingTask.mockResolvedValue(undefined);
        mocks.extractBrowserSearchPageData.mockResolvedValue({text: 'alpha'});
        mocks.getPage.mockResolvedValue({});
        mocks.getDocument.mockReturnValue({
            destroy: mocks.destroyLoadingTask,
            promise: Promise.resolve({
                loadingTask: {destroy: mocks.destroyDocument},
                getPage: mocks.getPage,
                cleanup: mocks.cleanupDocument,
                numPages: 1,
            }),
        });
        mocks.yieldToBrowser.mockResolvedValue(undefined);
        mocks.pageOps.mockResolvedValue({pages: []});
    });

    it('reads a right-to-left page from its EVB OCR lines under the search signal when uncropped and bypasses PDF.js extraction', async () => {
        mocks.extractBrowserSearchPageData.mockResolvedValue({
            text: 'ש ל ו ם',
            words: [{text: 'ש', x: 10, y: 10, width: 10, height: 10}],
            pageWidth: 612,
            pageHeight: 792,
        });
        mocks.pageOps.mockImplementation(async (type: string, payload: {pages?: number[]}) => {
            if (type === 'readPageCropStatuses') {
                return {
                    pages: (payload.pages ?? []).map((pageNumber) => ({
                        pageNumber,
                        cropStatus: 'uncropped',
                    })),
                };
            }
            return {
                pages: [
                    {
                        pageNumber: 1,
                        paintedText: false,
                        evbOcrLayer: true,
                        evbOcrLines: [
                            {
                                text: 'שלום',
                                words: [],
                            },
                        ],
                    },
                ],
            };
        });
        const signal = new AbortController().signal;
        const {loadBrowserSearchDocument} = await import('@app/platform/browser-api/browserSearchCore');
        const document = await loadBrowserSearchDocument('/tmp/rtl.pdf');

        const page = await document.extractPage(1, {signal});
        expect(page).toEqual({
            pageNumber: 1,
            text: 'שלום',
        });
        expect(mocks.getPage).not.toHaveBeenCalled();
        expect(mocks.extractBrowserSearchPageData).not.toHaveBeenCalled();
        expect(mocks.pageOps).toHaveBeenCalledWith(
            'ocrTextVisibility',
            {
                source: expect.any(Blob),
                pages: [1],
                withEvbOcrText: true,
            },
            {signal},
        );
        expect(mocks.pageOps).toHaveBeenCalledWith(
            'readPageCropStatuses',
            {
                source: expect.any(Blob),
                pages: [1],
            },
            {signal},
        );
        const source: Blob = mocks.pageOps.mock.calls[0]![1].source;
        expect(new Uint8Array(await source.arrayBuffer())).toEqual(Uint8Array.of(1));
    });

    it.each([
        {
            label: 'effective CropBox is active',
            cropStatuses: async () => ({
                pages: [{pageNumber: 1, cropStatus: 'cropped'}],
            }),
        },
        {
            label: 'crop geometry is unavailable',
            cropStatuses: async () => {
                throw new Error('page geometry unavailable');
            },
        },
    ])('keeps clipped positioned text instead of unpositioned EVB lines when $label', async ({cropStatuses}) => {
        // Zero hidden items reported (`croppedText` undefined) because PDF.js can discard cropped glyphs before items exist.
        mocks.extractBrowserSearchPageData.mockResolvedValue({text: 'שלום גלוי'});
        mocks.pageOps.mockImplementation(async (type: string) => {
            if (type === 'readPageCropStatuses') {
                return cropStatuses();
            }
            return {
                pages: [
                    {
                        pageNumber: 1,
                        paintedText: false,
                        evbOcrLayer: true,
                        evbOcrLines: [{text: 'שלום גלוי מוסתר', words: []}],
                    },
                ],
            };
        });
        const {loadBrowserSearchDocument} = await import('@app/platform/browser-api/browserSearchCore');
        const document = await loadBrowserSearchDocument('/tmp/cropped-rtl.pdf');
        await expect(document.extractPage(1)).resolves.toEqual({
            pageNumber: 1,
            text: 'שלום גלוי',
        });
        expect(mocks.extractBrowserSearchPageData).toHaveBeenCalledOnce();
    });

    it('stops at the canceled search instead of returning the EVB read', async () => {
        mocks.extractBrowserSearchPageData.mockResolvedValue({text: 'ש ל ו ם'});
        let continueSearch = true;
        mocks.pageOps.mockImplementation(async () => {
            continueSearch = false;
            return {pages: []};
        });
        const {loadBrowserSearchDocument} = await import('@app/platform/browser-api/browserSearchCore');
        const document = await loadBrowserSearchDocument('/tmp/rtl.pdf');

        await expect(document.extractPage(1, {shouldContinue: () => continueSearch})).rejects.toThrow('ERR_BROWSER_SEARCH_CANCELED');
    });

    it('rejects on revision drift instead of mixing revisions when reopening after 32 pages', async () => {
        mocks.getDocument.mockReturnValue({
            destroy: mocks.destroyLoadingTask,
            promise: Promise.resolve({
                numPages: 34,
                getPage: mocks.getPage,
                cleanup: mocks.cleanupDocument,
                loadingTask: {destroy: mocks.destroyDocument},
            }),
        });
        let revisionChecks = 0;
        mocks.assertDocumentRevisionCurrent.mockImplementation(async () => {
            revisionChecks += 1;
            // Checks 1 & 2 happen on initial open; check 3 happens when reopening for page 33.
            if (revisionChecks >= 3) {
                throw new Error('Stale revision on reopen');
            }
        });

        const {streamBrowserSearchDocumentPages} = await import('@app/platform/browser-api/browserSearchCore');
        const readAll = async () => {
            const pages: number[] = [];
            for await (const page of streamBrowserSearchDocumentPages('/tmp/drifted.pdf')) {
                pages.push(page.pageNumber);
            }
            return pages;
        };

        await expect(readAll()).rejects.toThrow('Stale revision on reopen');
        expect(mocks.getDocument).toHaveBeenCalledTimes(1);
        expect(mocks.destroyDocument).toHaveBeenCalledTimes(1);
    });

    it('cleans up each extracted page without calling document cleanup per page and recycles after 32 pages', async () => {
        const actualExtract = await vi.importActual<typeof TExtractBrowserSearchPageTextModule>(
            '@app/platform/browser-api/extractBrowserSearchPageText',
        );
        mocks.extractBrowserSearchPageData.mockImplementation(actualExtract.extractBrowserSearchPageData);

        const {BACKGROUND_SEARCH_PDF_MAX_PAGES_PER_TASK, streamBrowserSearchDocumentPages} =
            await import('@app/platform/browser-api/browserSearchCore');
        expect(BACKGROUND_SEARCH_PDF_MAX_PAGES_PER_TASK).toBe(32);

        const totalPages = BACKGROUND_SEARCH_PDF_MAX_PAGES_PER_TASK + 3;
        const pageCleanups: ReturnType<typeof vi.fn>[] = [];
        mocks.getPage.mockImplementation(async (pageNumber: number) => {
            const pageCleanup = vi.fn();
            pageCleanups.push(pageCleanup);
            return {
                view: [0, 0, 200, 200],
                cleanup: pageCleanup,
                getTextContent: async () => ({
                    items: [
                        {
                            str: `page ${pageNumber}`,
                            dir: 'ltr',
                            transform: [10, 0, 0, 10, 10, 50],
                            width: 40,
                            height: 10,
                            fontName: 'f1',
                            hasEOL: false,
                        },
                    ],
                    styles: {f1: {fontFamily: 'sans-serif', vertical: false}},
                    lang: null,
                }),
            };
        });
        mocks.getDocument.mockImplementation(() => ({
            destroy: mocks.destroyLoadingTask,
            promise: Promise.resolve({
                numPages: totalPages,
                getPage: mocks.getPage,
                cleanup: mocks.cleanupDocument,
                loadingTask: {destroy: mocks.destroyDocument},
            }),
        }));

        const extracted: Array<{pageNumber: number; text: string}> = [];
        for await (const page of streamBrowserSearchDocumentPages('/tmp/multi-page.pdf')) {
            extracted.push({
                pageNumber: page.pageNumber,
                text: page.text,
            });
            if (page.pageNumber <= BACKGROUND_SEARCH_PDF_MAX_PAGES_PER_TASK) {
                expect(mocks.getDocument).toHaveBeenCalledTimes(1);
                expect(mocks.destroyDocument).toHaveBeenCalledTimes(0);
            } else {
                expect(mocks.getDocument).toHaveBeenCalledTimes(2);
                expect(mocks.destroyDocument).toHaveBeenCalledTimes(1);
            }
            expect(mocks.cleanupDocument).not.toHaveBeenCalled();
            expect(pageCleanups[page.pageNumber - 1]).toHaveBeenCalledTimes(1);
        }

        expect(extracted).toHaveLength(totalPages);
        expect(extracted[0]).toEqual({pageNumber: 1, text: 'page 1'});
        expect(extracted[totalPages - 1]).toEqual({pageNumber: totalPages, text: `page ${totalPages}`});
        expect(pageCleanups).toHaveLength(totalPages);
        for (const pageCleanup of pageCleanups) {
            expect(pageCleanup).toHaveBeenCalledTimes(1);
        }
        expect(mocks.cleanupDocument).not.toHaveBeenCalled();
        expect(mocks.getDocument).toHaveBeenCalledTimes(2);
        expect(mocks.destroyDocument).toHaveBeenCalledTimes(2);
    });

    it('runs document cleanup only once range-chunk bytes reach the retention ceiling and resets the counter', async () => {
        const {BACKGROUND_SEARCH_PDF_RANGE_CLEANUP_BYTES, loadBrowserSearchDocument} =
            await import('@app/platform/browser-api/browserSearchCore');
        let onRangeBytesLoaded: ((byteLength: number) => void) | undefined;
        mocks.createPdfjsDocumentInitFromBrowserDocument.mockImplementation(
            async (_pdfjsLib: unknown, _stored: unknown, options?: {onRangeBytesLoaded?: (byteLength: number) => void}) => {
                onRangeBytesLoaded = options?.onRangeBytesLoaded;
                return {url: '/tmp/large-scan.pdf'};
            },
        );
        mocks.getDocument.mockReturnValue({
            destroy: mocks.destroyLoadingTask,
            promise: Promise.resolve({
                loadingTask: {destroy: mocks.destroyDocument},
                getPage: mocks.getPage,
                cleanup: mocks.cleanupDocument,
                numPages: 6,
            }),
        });
        mocks.extractBrowserSearchPageData.mockImplementation(async () => {
            onRangeBytesLoaded?.(Math.ceil(BACKGROUND_SEARCH_PDF_RANGE_CLEANUP_BYTES / 2));
            return {text: 'scan page'};
        });

        const doc = await loadBrowserSearchDocument('/tmp/large-scan.pdf');
        try {
            await doc.extractPage(1);
            expect(mocks.cleanupDocument).toHaveBeenCalledTimes(0);

            await doc.extractPage(2);
            expect(mocks.cleanupDocument).toHaveBeenCalledTimes(1);

            await doc.extractPage(3);
            expect(mocks.cleanupDocument).toHaveBeenCalledTimes(1);

            await doc.extractPage(4);
            expect(mocks.cleanupDocument).toHaveBeenCalledTimes(2);
        } finally {
            await doc.destroy();
        }
    });

    it('S3: propagates post-open range read failures to pending getTextContent, streamTextContent, and getOperatorList extractions without hanging', async () => {
        const actualExtract = await vi.importActual<typeof TExtractBrowserSearchPageTextModule>(
            '@app/platform/browser-api/extractBrowserSearchPageText',
        );
        mocks.extractBrowserSearchPageData.mockImplementation(actualExtract.extractBrowserSearchPageData);

        const triggerPostOpenRangeFailure = async (mode: 'getTextContent' | 'streamTextContent' | 'getOperatorList' | 'catalogStream') => {
            let fireRangeFailure: ((error: Error) => void) | undefined;
            const destroyTask = vi.fn(async () => {});
            mocks.createPdfjsDocumentInitFromBrowserDocument.mockImplementation(
                async (_lib: unknown, _stored: unknown, opts?: {onRangeReadFailure?: (error: Error) => void}) => {
                    fireRangeFailure = opts?.onRangeReadFailure;
                    return {url: `/tmp/post-open-${mode}.pdf`};
                },
            );
            const neverSettling = () => new Promise<never>(() => {});
            const pageEntered = Promise.withResolvers<void>();
            mocks.getDocument.mockReturnValue({
                destroy: destroyTask,
                promise: Promise.resolve({
                    numPages: 1,
                    cleanup: mocks.cleanupDocument,
                    loadingTask: {destroy: destroyTask},
                    getPage: async () => ({
                        view: [0, 0, 200, 200],
                        cleanup: vi.fn(),
                        ...(mode === 'getTextContent'
                            ? {
                                  getTextContent: () => {
                                      pageEntered.resolve();
                                      return neverSettling();
                                  },
                              }
                            : mode === 'streamTextContent' || mode === 'catalogStream'
                              ? {
                                    getTextContent: neverSettling,
                                    streamTextContent: () =>
                                        new ReadableStream({
                                            pull() {
                                                pageEntered.resolve();
                                                return neverSettling();
                                            },
                                        }),
                                }
                              : {
                                    getTextContent: neverSettling,
                                    getOperatorList: () => {
                                        pageEntered.resolve();
                                        return neverSettling();
                                    },
                                }),
                    }),
                }),
            });

            const rangeError = new Error(`post-open range read failed during ${mode}`);
            let pendingOp: Promise<unknown>;
            if (mode === 'catalogStream') {
                const {readBrowserDocumentTextSnapshot} = await import('@app/platform/browser-api/browserOcrTextCatalog');
                const {requireDocumentRef} = await import('@contracts/documentRef');
                const {requireDocumentRevisionToken} = await import('@contracts/documentRevision');
                pendingOp = readBrowserDocumentTextSnapshot(
                    requireDocumentRef('browser://documents/test/post-open-catalog.pdf'),
                    requireDocumentRevisionToken('drt1:browser:rev-1'),
                    1,
                );
            } else {
                const {loadBrowserSearchDocument} = await import('@app/platform/browser-api/browserSearchCore');
                const doc = await loadBrowserSearchDocument(`/tmp/post-open-${mode}.pdf`);
                pendingOp = doc.extractPage(1, {includeWordBoxes: mode === 'getOperatorList'}).finally(() => doc.destroy());
            }

            await pageEntered.promise;
            expect(fireRangeFailure).toBeTypeOf('function');
            fireRangeFailure!(rangeError);
            await expect(pendingOp).rejects.toThrow(`post-open range read failed during ${mode}`);
            expect(destroyTask).toHaveBeenCalled();
        };

        await triggerPostOpenRangeFailure('getTextContent');
        await triggerPostOpenRangeFailure('streamTextContent');
        await triggerPostOpenRangeFailure('getOperatorList');
        await triggerPostOpenRangeFailure('catalogStream');
    });
});
