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

    it.each([
        {
            paintedText: true,
            evbOcrLayer: true,
        },
        {
            paintedText: false,
            evbOcrLayer: false,
        },
    ])('keeps repaired foreign or painted RTL text ($paintedText, $evbOcrLayer)', async (metadata) => {
        mocks.extractBrowserSearchPageData.mockResolvedValue({text: 'הַקְדְשָה'});
        mocks.pageOps.mockResolvedValue({
            pages: [
                {
                    pageNumber: 1,
                    ...metadata,
                    evbOcrLines: [
                        {
                            text: 'wrong override',
                            words: [],
                        },
                    ],
                },
            ],
        });
        const {loadBrowserSearchDocument} = await import('@app/platform/browser-api/browserSearchCore');
        const document = await loadBrowserSearchDocument('/tmp/foreign.pdf');
        await expect(document.extractPage(1)).resolves.toMatchObject({text: 'הַקְדְשָה'});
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

    it('preserves RTL results while requesting EVB layers in windows of at most 2,048 pages', async () => {
        const pageCount = 4_097;
        mocks.getDocument.mockReturnValue({
            destroy: mocks.destroyLoadingTask,
            promise: Promise.resolve({
                loadingTask: {destroy: mocks.destroyDocument},
                getPage: mocks.getPage,
                numPages: pageCount,
            }),
        });
        mocks.extractBrowserSearchPageData.mockResolvedValue({text: 'ש ל ו ם'});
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
                pages: (payload.pages ?? []).map((pageNumber) => ({
                    pageNumber,
                    paintedText: false,
                    evbOcrLayer: true,
                    evbOcrLines: [
                        {
                            text: `שלום ${pageNumber}`,
                            words: [],
                        },
                    ],
                })),
            };
        });
        const {streamBrowserSearchDocumentPages} = await import('@app/platform/browser-api/browserSearchCore');
        const {findPdfSearchMatches} = await import('@pdf-core/pdfSearchAlgorithms');
        const results: Array<{
            pageNumber: number;
            startOffset: number;
            endOffset: number;
        }> = [];
        for await (const page of streamBrowserSearchDocumentPages('/tmp/long-rtl.pdf')) {
            expect(page.text).toBe(`שלום ${page.pageNumber}`);
            for (const match of findPdfSearchMatches(page.text, 'שלום', {})) {
                results.push({
                    pageNumber: page.pageNumber,
                    ...match,
                });
            }
        }
        expect(results).toEqual(
            Array.from({length: pageCount}, (_, index) => ({
                pageNumber: index + 1,
                startOffset: 0,
                endOffset: 4,
            })),
        );
        expect(mocks.getPage).not.toHaveBeenCalled();
        expect(mocks.extractBrowserSearchPageData).not.toHaveBeenCalled();
        const requests = mocks.pageOps.mock.calls
            .filter(([type]) => type === 'ocrTextVisibility')
            .map(([, payload]) => (payload as {pages: number[]}).pages);
        expect(requests.map((pages) => pages.length)).toEqual([2_048, 2_048, 1]);
        expect(requests.flat()).toEqual(Array.from({length: pageCount}, (_, index) => index + 1));
        const cropRequests = mocks.pageOps.mock.calls
            .filter(([type]) => type === 'readPageCropStatuses')
            .map(([, payload]) => (payload as {pages: number[]}).pages);
        // S7: `OP_READ_PAGE_SIZES_SIDECAR` scans document metadata once per document instead of per window.
        expect(cropRequests.map((pages) => pages.length)).toEqual([pageCount]);
        expect(cropRequests.flat()).toEqual(Array.from({length: pageCount}, (_, index) => index + 1));
    });

    it('cancels after getPage resolves without starting page text extraction', async () => {
        const {iterateBrowserSearchDocumentPages} = await import('@app/platform/browser-api/browserSearchCore');
        let shouldContinue = true;
        mocks.getPage.mockImplementation(async () => {
            shouldContinue = false;
            return {};
        });

        await expect(iterateBrowserSearchDocumentPages('/tmp/search.pdf', vi.fn(), {shouldContinue: () => shouldContinue})).rejects.toThrow(
            'ERR_BROWSER_SEARCH_CANCELED',
        );

        expect(mocks.getPage).toHaveBeenCalledWith(1);
        expect(mocks.extractBrowserSearchPageData).not.toHaveBeenCalled();
        expect(mocks.destroyDocument).toHaveBeenCalledOnce();
    });

    it('streams a million-page document with one-page backpressure', async () => {
        const arrayFrom = vi.spyOn(Array, 'from');
        mocks.getDocument.mockReturnValue({
            destroy: mocks.destroyLoadingTask,
            promise: Promise.resolve({
                loadingTask: {destroy: mocks.destroyDocument},
                getPage: mocks.getPage,
                numPages: 1_000_000,
            }),
        });
        const {streamBrowserSearchDocumentPages} = await import('@app/platform/browser-api/browserSearchCore');
        const stream = streamBrowserSearchDocumentPages('/tmp/million.pdf');

        const first = await stream.next();
        expect(first).toEqual({
            done: false,
            value: expect.objectContaining({
                pageNumber: 1,
                pageCount: 1_000_000,
                text: 'alpha',
            }),
        });
        expect(mocks.getPage).toHaveBeenCalledTimes(1);
        expect(mocks.yieldToBrowser).not.toHaveBeenCalled();

        await Promise.resolve();
        expect(mocks.getPage).toHaveBeenCalledTimes(1);
        await stream.return(undefined);
        expect(mocks.destroyDocument).toHaveBeenCalledOnce();
        expect(
            arrayFrom.mock.calls.some(
                ([value]) =>
                    typeof value === 'object' &&
                    value !== null &&
                    'length' in value &&
                    Number((value as {length?: unknown}).length) >= 1_000_000,
            ),
        ).toBe(false);
        arrayFrom.mockRestore();
    });

    it('streams the 2,646-page acceptance boundary without an array result', async () => {
        mocks.getDocument.mockReturnValue({
            destroy: mocks.destroyLoadingTask,
            promise: Promise.resolve({
                loadingTask: {destroy: mocks.destroyDocument},
                getPage: mocks.getPage,
                numPages: 2_646,
            }),
        });
        const {streamBrowserSearchDocumentPages} = await import('@app/platform/browser-api/browserSearchCore');
        const stream = streamBrowserSearchDocumentPages('/tmp/2646.pdf');

        await expect(stream.next()).resolves.toEqual({
            done: false,
            value: expect.objectContaining({
                pageNumber: 1,
                pageCount: 2_646,
                text: 'alpha',
            }),
        });
        expect(mocks.getPage).toHaveBeenCalledTimes(1);
        await stream.return(undefined);
        expect(mocks.destroyDocument).toHaveBeenCalledOnce();
    });

    it('destroys and reopens the dedicated search PDF.js loading task every 32 requested pages and calls doc.cleanup after each page', async () => {
        const pageCount = 65;
        let openIndex = 0;
        const destroyedOpens: number[] = [];
        const cleanedOpens: number[] = [];
        mocks.getDocument.mockImplementation(() => {
            const currentOpen = ++openIndex;
            return {
                destroy: mocks.destroyLoadingTask,
                promise: Promise.resolve({
                    numPages: pageCount,
                    getPage: mocks.getPage,
                    cleanup: async () => {
                        cleanedOpens.push(currentOpen);
                    },
                    loadingTask: {
                        destroy: async () => {
                            destroyedOpens.push(currentOpen);
                        },
                    },
                }),
            };
        });

        const {streamBrowserSearchDocumentPages} = await import('@app/platform/browser-api/browserSearchCore');
        const seenPages: number[] = [];
        for await (const page of streamBrowserSearchDocumentPages('/tmp/book65.pdf')) {
            seenPages.push(page.pageNumber);
        }

        expect(seenPages).toHaveLength(pageCount);
        // 32 + 32 + 1 = 3 dedicated loading tasks across 65 requested pages.
        expect(mocks.getDocument).toHaveBeenCalledTimes(3);
        expect(destroyedOpens).toEqual([1, 2, 3]);
        expect(cleanedOpens).toHaveLength(pageCount);
        expect(cleanedOpens.slice(0, 32).every((open) => open === 1)).toBe(true);
        expect(cleanedOpens.slice(32, 64).every((open) => open === 2)).toBe(true);
        expect(cleanedOpens.slice(64)).toEqual([3]);
        // Background text-only streaming never passes OPS to extractBrowserSearchPageData.
        for (const call of mocks.extractBrowserSearchPageData.mock.calls) {
            expect(call[1]).toBeUndefined();
        }
    });

    it('recycles the dedicated catalog PDF.js loading task every 32 requested pages, calls doc.cleanup per page, and keeps pure EVB OCR on the decoded-line path', async () => {
        const pageCount = 66;
        let openIndex = 0;
        const destroyedOpens: number[] = [];
        const cleanedOpens: number[] = [];
        const fetchedPdfPages: number[] = [];
        mocks.getDocument.mockImplementation(() => {
            const currentOpen = ++openIndex;
            return {
                destroy: mocks.destroyLoadingTask,
                promise: Promise.resolve({
                    numPages: pageCount,
                    getPage: async (pageNumber: number) => {
                        fetchedPdfPages.push(pageNumber);
                        return {
                            getTextContent: async () => ({
                                items: [
                                    {
                                        str: `catalog page ${pageNumber}`,
                                        dir: 'ltr',
                                        transform: [10, 0, 0, 10, 10, 100],
                                        width: 50,
                                        height: 10,
                                        fontName: 'f1',
                                        hasEOL: false,
                                    },
                                ],
                                styles: {},
                                lang: null,
                            }),
                            cleanup: vi.fn(),
                        };
                    },
                    cleanup: async () => {
                        cleanedOpens.push(currentOpen);
                    },
                    loadingTask: {
                        destroy: async () => {
                            destroyedOpens.push(currentOpen);
                        },
                    },
                }),
            };
        });
        mocks.pageOps.mockImplementation(async (type: string, payload: {pages?: number[]}) => {
            if (type !== 'ocrTextVisibility') {
                return {pages: []};
            }
            // Page 10 is pure EVB OCR and must bypass PDF.js completely.
            return {
                pages: (payload.pages ?? [])
                    .filter((pageNumber) => pageNumber === 10)
                    .map((pageNumber) => ({
                        pageNumber,
                        paintedText: false,
                        hiddenText: false,
                        evbOcrLayer: true,
                        uncertain: null,
                        unsupported: null,
                        evbOcrLines: [
                            {
                                block: 0,
                                text: 'EVB decoded line 10',
                                left: 10,
                                right: 200,
                                baseline: 100,
                                size: 12,
                            },
                        ],
                    })),
            };
        });

        const {readBrowserDocumentTextSnapshot} = await import('@app/platform/browser-api/browserOcrTextCatalog');
        const {requireDocumentRef} = await import('@contracts/documentRef');
        const {requireDocumentRevisionToken} = await import('@contracts/documentRevision');
        const snapshot = await readBrowserDocumentTextSnapshot(
            requireDocumentRef('browser://documents/test/catalog66.pdf'),
            requireDocumentRevisionToken('drt1:browser:rev-1'),
            pageCount,
        );

        expect(snapshot.pages).toHaveLength(pageCount);
        expect(snapshot.pages.find((page) => page.pageNumber === 10)?.text).toBe('EVB decoded line 10');
        expect(fetchedPdfPages).toHaveLength(65);
        expect(fetchedPdfPages).not.toContain(10);
        // 65 PDF.js pages = 32 + 32 + 1 -> 3 loading tasks, all destroyed, 65 doc.cleanup() calls.
        expect(mocks.getDocument).toHaveBeenCalledTimes(3);
        expect(destroyedOpens).toEqual([1, 2, 3]);
        expect(cleanedOpens).toHaveLength(65);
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

    it('S1: enforces the shared 8 MiB page budget on both pure EVB OCR and selectable PDF.js paths using overBudget', async () => {
        const {SEARCH_MAX_NORMALIZED_PAGE_TEXT_BYTES} = await import('@contracts/search');
        // Distinct non-repeating lines (~135 KiB each * 64 > 8 MiB) so repeated-page-text collapsing keeps >8 MiB UTF-8 fast.
        const lineBody = '0123456789abcdef'.repeat(8_500);
        const oversizedLines = Array.from({length: 64}, (_, index) => ({
            text: `evb-dense-line-${String(index).padStart(3, '0')}-${lineBody}`,
            words: [],
        }));
        expect(oversizedLines.reduce((sum, line) => sum + line.text.length + 1, 0)).toBeGreaterThan(SEARCH_MAX_NORMALIZED_PAGE_TEXT_BYTES);

        // 1. Pure EVB OCR uncropped path: page 1 normal, page 2 > 8 MiB, page 3 never read.
        mocks.getDocument.mockReturnValue({
            destroy: mocks.destroyLoadingTask,
            promise: Promise.resolve({
                numPages: 3,
                getPage: mocks.getPage,
                cleanup: mocks.cleanupDocument,
                loadingTask: {destroy: mocks.destroyDocument},
            }),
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
                        evbOcrLines: [{text: 'prefix evb hit', words: []}],
                    },
                    {
                        pageNumber: 2,
                        paintedText: false,
                        evbOcrLayer: true,
                        evbOcrLines: oversizedLines,
                    },
                    {
                        pageNumber: 3,
                        paintedText: false,
                        evbOcrLayer: true,
                        evbOcrLines: [{text: 'unreachable page 3', words: []}],
                    },
                ],
            };
        });

        const {streamBrowserSearchDocumentPages} = await import('@app/platform/browser-api/browserSearchCore');
        const evbPages = [];
        for await (const page of streamBrowserSearchDocumentPages('/tmp/evb-over-budget.pdf')) {
            evbPages.push(page);
        }
        expect(evbPages).toEqual([
            {pageNumber: 1, pageCount: 3, text: 'prefix evb hit'},
            {pageNumber: 2, pageCount: 3, text: '', overBudget: true},
        ]);
        expect(mocks.getPage).not.toHaveBeenCalled();

        // 2. Selectable PDF.js path: page 1 normal, page 2 returns overBudget, page 3 never read.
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
        mocks.createPdfjsDocumentInitFromBrowserDocument.mockResolvedValue({url: '/tmp/pdf-over-budget.pdf'});
        mocks.destroyDocument.mockResolvedValue(undefined);
        mocks.destroyLoadingTask.mockResolvedValue(undefined);
        mocks.yieldToBrowser.mockResolvedValue(undefined);
        mocks.pageOps.mockResolvedValue({pages: []});
        const requestedSelectablePages: number[] = [];
        mocks.getPage.mockImplementation(async (pageNumber: number) => {
            requestedSelectablePages.push(pageNumber);
            return {};
        });
        mocks.extractBrowserSearchPageData.mockImplementation(async () =>
            requestedSelectablePages.at(-1) === 1 ? {text: 'prefix selectable hit'} : {text: '', overBudget: true},
        );
        mocks.getDocument.mockReturnValue({
            destroy: mocks.destroyLoadingTask,
            promise: Promise.resolve({
                numPages: 3,
                getPage: mocks.getPage,
                cleanup: mocks.cleanupDocument,
                loadingTask: {destroy: mocks.destroyDocument},
            }),
        });

        const selectablePages = [];
        for await (const page of streamBrowserSearchDocumentPages('/tmp/pdf-over-budget.pdf')) {
            selectablePages.push(page);
        }
        expect(selectablePages).toEqual([
            {pageNumber: 1, pageCount: 3, text: 'prefix selectable hit'},
            {pageNumber: 2, pageCount: 3, text: '', overBudget: true},
        ]);
        expect(requestedSelectablePages).toEqual([1, 2]);
    });

    it('S2: catalog enforces maxTextLength per page without buffering a 64-page window and forwards maxOutputBytes to both PDF.js and EVB branches', async () => {
        const {MAX_DOCUMENT_TEXT_SNAPSHOT_TOTAL_TEXT_LENGTH} = await import('@contracts/documentTextCatalog');
        const {readBrowserDocumentTextSnapshot} = await import('@app/platform/browser-api/browserOcrTextCatalog');
        const {requireDocumentRef} = await import('@contracts/documentRef');
        const {requireDocumentRevisionToken} = await import('@contracts/documentRevision');

        // 1. Per-page enforcement without buffering all 64 pages in the window:
        //    8 pages * >1 MiB unique text crosses the 8 MiB snapshot limit on page 8 -> pages 9..64 must never be fetched.
        const fetchedPages: number[] = [];
        const uniquePageText = (pageNumber: number) => `page-${pageNumber}-${'0123456789abcdef'.repeat(65_536)}`;
        mocks.getDocument.mockReturnValue({
            destroy: mocks.destroyLoadingTask,
            promise: Promise.resolve({
                numPages: 64,
                getPage: async (pageNumber: number) => {
                    fetchedPages.push(pageNumber);
                    return {
                        getTextContent: async () => ({
                            items: [{str: uniquePageText(pageNumber), dir: 'ltr', hasEOL: false}],
                            styles: {},
                            lang: null,
                        }),
                        cleanup: vi.fn(),
                    };
                },
                cleanup: mocks.cleanupDocument,
                loadingTask: {destroy: mocks.destroyDocument},
            }),
        });
        await expect(
            readBrowserDocumentTextSnapshot(
                requireDocumentRef('browser://documents/test/per-page-limit.pdf'),
                requireDocumentRevisionToken('drt1:browser:rev-1'),
                64,
            ),
        ).rejects.toThrow(RangeError);
        expect(fetchedPages).toEqual([1, 2, 3, 4, 5, 6, 7, 8]);

        // 2. Single streaming PDF.js page exceeding maxOutputBytes (maxTextLength * 4 = 32 MiB) cancels its reader early and throws RangeError.
        let streamChunksEmitted = 0;
        let streamCanceled = false;
        const streamingFetchedPages: number[] = [];
        const chunk8MiB = 'b'.repeat(8 * 1024 * 1024);
        mocks.getDocument.mockReturnValue({
            destroy: mocks.destroyLoadingTask,
            promise: Promise.resolve({
                numPages: 4,
                getPage: async (pageNumber: number) => {
                    streamingFetchedPages.push(pageNumber);
                    return {
                        streamTextContent: () =>
                            new ReadableStream({
                                pull(controller) {
                                    streamChunksEmitted += 1;
                                    // Each chunk is 8 MiB ASCII -> crosses 32 MiB (8 MiB * 4) on chunk 5.
                                    controller.enqueue({
                                        items: [{str: chunk8MiB, dir: 'ltr', hasEOL: false}],
                                        styles: {},
                                        lang: null,
                                    });
                                },
                                cancel() {
                                    streamCanceled = true;
                                },
                            }),
                        getTextContent: vi.fn(),
                        cleanup: vi.fn(),
                    };
                },
                cleanup: mocks.cleanupDocument,
                loadingTask: {destroy: mocks.destroyDocument},
            }),
        });
        await expect(
            readBrowserDocumentTextSnapshot(
                requireDocumentRef('browser://documents/test/streaming-byte-cap.pdf'),
                requireDocumentRevisionToken('drt1:browser:rev-1'),
                4,
            ),
        ).rejects.toThrow(RangeError);
        expect(streamCanceled).toBe(true);
        expect(streamChunksEmitted).toBeLessThanOrEqual(5);
        expect(streamingFetchedPages).toEqual([1]);

        // 3. Pure EVB OCR branch exceeding maxOutputBytes (maxTextLength * 4 = 32 MiB) throws RangeError immediately without reading later pages.
        //    Non-repeating lines (~528 KiB each * 64 > 32 MiB) so normalizeExtractedPageText keeps >32 MiB UTF-8 fast.
        const evbBlock = '0123456789abcdef'.repeat(33_000);
        const evbByteOverflowLines = Array.from({length: 64}, (_, index) => ({
            block: 0,
            text: `catalog-evb-overflow-${String(index).padStart(3, '0')}-${evbBlock}`,
            left: 0,
            right: 100,
            baseline: 10,
            size: 10,
        }));
        expect(evbByteOverflowLines.reduce((sum, line) => sum + line.text.length + 1, 0)).toBeGreaterThan(
            MAX_DOCUMENT_TEXT_SNAPSHOT_TOTAL_TEXT_LENGTH * 4,
        );
        const evbFallbackFetched: number[] = [];
        mocks.getDocument.mockReturnValue({
            destroy: mocks.destroyLoadingTask,
            promise: Promise.resolve({
                numPages: 2,
                getPage: async (pageNumber: number) => {
                    evbFallbackFetched.push(pageNumber);
                    return {getTextContent: vi.fn(), cleanup: vi.fn()};
                },
                cleanup: mocks.cleanupDocument,
                loadingTask: {destroy: mocks.destroyDocument},
            }),
        });
        mocks.pageOps.mockResolvedValue({
            pages: [
                {
                    pageNumber: 1,
                    paintedText: false,
                    hiddenText: false,
                    evbOcrLayer: true,
                    uncertain: null,
                    unsupported: null,
                    evbOcrLines: evbByteOverflowLines,
                },
            ],
        });
        await expect(
            readBrowserDocumentTextSnapshot(
                requireDocumentRef('browser://documents/test/evb-byte-cap.pdf'),
                requireDocumentRevisionToken('drt1:browser:rev-1'),
                2,
            ),
        ).rejects.toThrow(RangeError);
        expect(evbFallbackFetched).toEqual([]);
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
