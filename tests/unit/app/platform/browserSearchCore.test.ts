import { readFile } from 'node:fs/promises';
import { join } from 'node:path';
import type * as TViMockOriginalModule from '@app/utils/yieldToBrowser';
import type * as TExtractBrowserSearchPageTextModule from '@app/platform/browser-api/extractBrowserSearchPageText';
import type * as TLoadBrowserPdfDocumentModule from '@app/platform/browser-api/loadBrowserPdfDocument';
import type { IBrowserPageOpsWorkerRequestMap } from '@contracts/browserPageOpsWorker';
import { buildPdfWithUnsupportedText, EXPECTED_VISIBLE_PDF_TEXT } from '@tests/helpers/pdfWithUnsupportedText';
import { PDFDocument, StandardFonts } from 'pdf-lib';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

const NativeWebAssembly = WebAssembly;

const mocks = vi.hoisted(() => ({
    assertDocumentRevisionCurrent: vi.fn(),
    cleanupDocument: vi.fn(),
    destroyDocument: vi.fn(),
    extractBrowserSearchPageData: vi.fn(),
    getPage: vi.fn(),
    loadBrowserPdfDocument: vi.fn(),
    pageOps: vi.fn(),
    readableBlob: vi.fn(),
    readableRevision: vi.fn(),
    yieldToBrowser: vi.fn(),
}));

vi.mock('@app/platform/browser-api/browserPageOpsWorkerClient', () => ({ runBrowserPageOpsWorkerRequest: mocks.pageOps }));
vi.mock('@app/platform/browserDocumentStore', () => ({
    browserDocumentStore: {
        stat: async () => ({ size: 1 }),
        read: async () => Uint8Array.of(1),
        readableBlob: mocks.readableBlob,
        readableRevision: mocks.readableRevision,
        assertDocumentRevisionCurrent: mocks.assertDocumentRevisionCurrent,
    },
}));

vi.mock('@app/platform/browser-api/loadBrowserPdfDocument', () => ({
    loadBrowserPdfDocument: mocks.loadBrowserPdfDocument,
}));

vi.mock('@app/utils/yieldToBrowser', async (importOriginal) => ({
    ...(await importOriginal<typeof TViMockOriginalModule>()),
    yieldToBrowser: mocks.yieldToBrowser,
}));

vi.mock('@app/platform/browser-api/extractBrowserSearchPageText', async (importOriginal) => ({
    ...(await importOriginal<typeof TExtractBrowserSearchPageTextModule>()),
    extractBrowserSearchPageData: mocks.extractBrowserSearchPageData,
}));

function toArrayBuffer(data: Uint8Array): ArrayBuffer {
    const copy = new ArrayBuffer(data.byteLength);
    new Uint8Array(copy).set(data);
    return copy;
}

class RangeBlob extends Blob {
    public readonly log: { slices: Array<{ start: number; end: number }>; wholeReads: number; bytesRead: number };
    private readonly length: number;
    private readonly readAt: (start: number, end: number) => Uint8Array;
    private readonly offset: number;

    public constructor(
        length: number,
        readAt: (start: number, end: number) => Uint8Array,
        log: { slices: Array<{ start: number; end: number }>; wholeReads: number; bytesRead: number } = {
            slices: [],
            wholeReads: 0,
            bytesRead: 0,
        },
        offset = 0,
    ) {
        super([]);
        this.length = length;
        this.readAt = readAt;
        this.log = log;
        this.offset = offset;
    }

    public override get size() {
        return this.length;
    }

    public override slice(start = 0, end = this.length) {
        const from = Math.max(0, Math.min(this.length, start));
        const to = Math.max(from, Math.min(this.length, end));
        this.log.slices.push({ start: this.offset + from, end: this.offset + to });
        return new RangeBlob(to - from, this.readAt, this.log, this.offset + from);
    }

    public read(): ArrayBuffer {
        this.log.bytesRead += this.length;
        return toArrayBuffer(this.readAt(this.offset, this.offset + this.length));
    }

    public override arrayBuffer(): Promise<ArrayBuffer> {
        this.log.wholeReads += 1;
        return Promise.reject(new Error('An immutable large Blob must never be read whole'));
    }
}

function createRangeBlob(bytes: Uint8Array) {
    return new RangeBlob(bytes.byteLength, (start, end) => bytes.slice(start, end));
}

async function stubRealPageOpsWasmAndLoader() {
    vi.stubGlobal('location', { href: 'https://viewer.test/workspace' });
    vi.stubGlobal('WebAssembly', NativeWebAssembly);
    const wasmBytes = await readFile(join(process.cwd(), 'public/wasm/evb-pdf-page-ops.wasm'));
    vi.stubGlobal(
        'fetch',
        vi.fn(async () => new Response(toArrayBuffer(wasmBytes))),
    );
    vi.stubGlobal(
        'FileReaderSync',
        class {
            public readAsArrayBuffer(blob: Blob) {
                if (!(blob instanceof RangeBlob)) {
                    throw new TypeError('Expected a RangeBlob slice');
                }
                return blob.read();
            }
        },
    );
    const { tryRunBrowserPageOpsWithWasm } = await import('@app/platform/browser-api/tryRunBrowserPageOpsWithWasm');
    const actualLoader = await vi.importActual<typeof TLoadBrowserPdfDocumentModule>('@app/platform/browser-api/loadBrowserPdfDocument');
    const actualExtract = await vi.importActual<typeof TExtractBrowserSearchPageTextModule>(
        '@app/platform/browser-api/extractBrowserSearchPageText',
    );
    const counts = {
        ocrTextVisibility: 0,
        readPageCropStatuses: 0,
        document: 0,
        page: 0,
        text: 0,
        otherViewerQueries: 0,
    };
    mocks.loadBrowserPdfDocument.mockImplementation(actualLoader.loadBrowserPdfDocument);
    mocks.extractBrowserSearchPageData.mockImplementation(actualExtract.extractBrowserSearchPageData);
    type TSearchOperation = 'readViewerData' | 'ocrTextVisibility' | 'readPageCropStatuses';
    type TSearchRequest = { [K in TSearchOperation]: [K, IBrowserPageOpsWorkerRequestMap[K]] }[TSearchOperation];
    mocks.pageOps.mockImplementation(async (...[type, payload]: TSearchRequest) => {
        if (type === 'readViewerData') {
            const kind = payload.query.kind;
            if (kind === 'document' || kind === 'page' || kind === 'text') {
                counts[kind] += 1;
            } else {
                counts.otherViewerQueries += 1;
            }
            return tryRunBrowserPageOpsWithWasm(type, payload);
        }
        counts[type] += 1;
        return tryRunBrowserPageOpsWithWasm(type, payload);
    });
    return { counts };
}

async function createGeneratedVectorPdf(pageCount: number) {
    const pdf = await PDFDocument.create();
    const font = await pdf.embedFont(StandardFonts.Helvetica);
    for (let pageNumber = 1; pageNumber <= pageCount; pageNumber += 1) {
        const page = pdf.addPage([612, 792]);
        page.drawText(`Vector page ${pageNumber} searchable token-${pageNumber}`, {
            x: 48,
            y: 720,
            size: 12,
            font,
        });
    }
    return new Uint8Array(await pdf.save());
}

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
        mocks.destroyDocument.mockResolvedValue(undefined);
        mocks.extractBrowserSearchPageData.mockResolvedValue({ text: 'alpha' });
        mocks.getPage.mockResolvedValue({ cleanup: vi.fn() });
        mocks.loadBrowserPdfDocument.mockResolvedValue({
            loadingTask: { destroy: mocks.destroyDocument },
            getPage: mocks.getPage,
            cleanup: mocks.cleanupDocument,
            numPages: 1,
        });
        mocks.yieldToBrowser.mockResolvedValue(undefined);
        mocks.pageOps.mockResolvedValue({ pages: [] });
    });

    afterEach(() => {
        vi.unstubAllGlobals();
    });

    it('reads a right-to-left page from its EVB OCR lines under the search signal when uncropped and bypasses PDF.js extraction', async () => {
        const pinnedBlob = new Blob([Uint8Array.of(1)]);
        mocks.readableRevision.mockResolvedValue({
            blob: pinnedBlob,
            token: 'drt1:browser:rev-1',
            byteRevision: 1,
            instance: 1,
        });
        mocks.extractBrowserSearchPageData.mockResolvedValue({
            text: 'ש ל ו ם',
            words: [{ text: 'ש', x: 10, y: 10, width: 10, height: 10 }],
            pageWidth: 612,
            pageHeight: 792,
        });
        mocks.pageOps.mockImplementation(async (type: string, payload: { pages?: number[] }) => {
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
        const { loadBrowserSearchDocument } = await import('@app/platform/browser-api/browserSearchCore');
        const document = await loadBrowserSearchDocument('/tmp/rtl.pdf');
        try {
            const page = await document.extractPage(1, { signal });
            expect(page).toEqual({
                pageNumber: 1,
                text: 'שלום',
            });
            expect(mocks.readableRevision).toHaveBeenCalledTimes(1);
            expect(mocks.loadBrowserPdfDocument).toHaveBeenCalledTimes(1);
            const [loaderSource, loaderOptions] = mocks.loadBrowserPdfDocument.mock.calls[0]!;
            expect(loaderSource).toMatchObject({ token: 'drt1:browser:rev-1' });
            expect(mocks.readableBlob).not.toHaveBeenCalled();
            expect(loaderOptions).not.toHaveProperty('onRangeBytesLoaded');
            expect(mocks.getPage).not.toHaveBeenCalled();
            expect(mocks.extractBrowserSearchPageData).not.toHaveBeenCalled();
            expect(mocks.pageOps).toHaveBeenCalledWith(
                'ocrTextVisibility',
                {
                    source: pinnedBlob,
                    pages: [1],
                    withEvbOcrText: true,
                    evbOcrTextOnly: true,
                },
                { signal },
            );
            expect(mocks.pageOps).toHaveBeenCalledWith(
                'readPageCropStatuses',
                {
                    source: pinnedBlob,
                    pages: [1],
                },
                { signal },
            );
            const source: Blob = mocks.pageOps.mock.calls[0]![1].source;
            expect(new Uint8Array(await source.arrayBuffer())).toEqual(Uint8Array.of(1));
        } finally {
            await document.destroy();
        }
    });

    it('shares a refreshed file across visibility and crop reads while bounding both to the requested window', async () => {
        const { loadBrowserSearchDocument } = await import('@app/platform/browser-api/browserSearchCore');
        const { EVB_LAYER_WINDOW_PAGES } = await import('@app/platform/browser-api/browserOcrTextCatalog');
        const pageCount = 1_000_000;
        const original = new Blob(['old']);
        const refreshed = new Blob(['new']);
        const revision = { token: 'drt1:browser:file', byteRevision: 1, instance: 1 };
        mocks.readableRevision
            .mockResolvedValueOnce({ ...revision, blob: original })
            .mockResolvedValueOnce({ ...revision, blob: refreshed });
        mocks.loadBrowserPdfDocument.mockResolvedValue({
            numPages: pageCount,
            loadingTask: { destroy: mocks.destroyDocument },
            getPage: mocks.getPage,
        });
        const requests: string[] = [];
        mocks.pageOps.mockImplementation(async (type: string, { source, pages }: { source: Blob; pages: number[] }) => {
            if (source === original) {
                throw new DOMException('File expired', 'NotReadableError');
            }
            expect(source).toBe(refreshed);
            expect(pages.at(-1)).toBe(pageCount);
            expect(pages.length).toBeLessThanOrEqual(EVB_LAYER_WINDOW_PAGES);
            requests.push(type);
            return {
                pages:
                    type === 'readPageCropStatuses'
                        ? [{ pageNumber: pageCount, cropStatus: 'uncropped' }]
                        : [
                              {
                                  pageNumber: pageCount,
                                  paintedText: false,
                                  evbOcrLayer: true,
                                  evbOcrLines: [{ text: 'last page', words: [] }],
                              },
                          ],
            };
        });
        const pdf = await loadBrowserSearchDocument('/tmp/refresh.pdf');
        try {
            await expect(pdf.extractPage(pageCount)).resolves.toEqual({ pageNumber: pageCount, text: 'last page' });
            expect(requests).toEqual(['ocrTextVisibility', 'readPageCropStatuses']);
            expect(mocks.readableRevision).toHaveBeenCalledTimes(2);
            expect(mocks.readableRevision).toHaveBeenLastCalledWith('/tmp/refresh.pdf', { token: revision.token });
            expect(mocks.readableBlob).not.toHaveBeenCalled();
            expect(mocks.getPage).not.toHaveBeenCalled();
        } finally {
            await pdf.destroy();
        }
    });

    it.each([
        {
            label: 'effective CropBox is active',
            cropStatuses: async () => ({
                pages: [{ pageNumber: 1, cropStatus: 'cropped' }],
            }),
        },
        {
            label: 'crop geometry is unavailable',
            cropStatuses: async () => {
                throw new Error('page geometry unavailable');
            },
        },
    ])('keeps clipped positioned text instead of unpositioned EVB lines when $label', async ({ cropStatuses }) => {
        // Zero hidden items reported (`croppedText` undefined) because PDF.js can discard cropped glyphs before items exist.
        mocks.extractBrowserSearchPageData.mockResolvedValue({ text: 'שלום גלוי' });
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
                        evbOcrLines: [{ text: 'שלום גלוי מוסתר', words: [] }],
                    },
                ],
            };
        });
        const { loadBrowserSearchDocument } = await import('@app/platform/browser-api/browserSearchCore');
        const document = await loadBrowserSearchDocument('/tmp/cropped-rtl.pdf');
        try {
            await expect(document.extractPage(1)).resolves.toEqual({
                pageNumber: 1,
                text: 'שלום גלוי',
            });
            expect(mocks.extractBrowserSearchPageData).toHaveBeenCalledOnce();
        } finally {
            await document.destroy();
        }
    });

    it('stops at the canceled search instead of returning the EVB read', async () => {
        mocks.extractBrowserSearchPageData.mockResolvedValue({ text: 'ש ל ו ם' });
        let continueSearch = true;
        mocks.pageOps.mockImplementation(async () => {
            continueSearch = false;
            return { pages: [] };
        });
        const { loadBrowserSearchDocument } = await import('@app/platform/browser-api/browserSearchCore');
        const document = await loadBrowserSearchDocument('/tmp/rtl.pdf');
        try {
            await expect(document.extractPage(1, { shouldContinue: () => continueSearch })).rejects.toThrow('ERR_BROWSER_SEARCH_CANCELED');
        } finally {
            await document.destroy();
        }
    });

    it('opens once across >32 pages without task rotation, cleans up each page, emits no stream geometry, and skips dead document cleanup', async () => {
        const actualExtract = await vi.importActual<typeof TExtractBrowserSearchPageTextModule>(
            '@app/platform/browser-api/extractBrowserSearchPageText',
        );
        const extractSpy = vi.fn(actualExtract.extractBrowserSearchPageData);
        mocks.extractBrowserSearchPageData.mockImplementation(extractSpy);

        const { RECENT_WORD_GEOMETRY_MAX_PAGES, streamBrowserSearchDocumentPages } =
            await import('@app/platform/browser-api/browserSearchCore');
        const totalPages = RECENT_WORD_GEOMETRY_MAX_PAGES + 8;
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
                    styles: { f1: { fontFamily: 'sans-serif', vertical: false } },
                    lang: null,
                }),
            };
        });
        mocks.loadBrowserPdfDocument.mockImplementation(async () => ({
            numPages: totalPages,
            getPage: mocks.getPage,
            cleanup: mocks.cleanupDocument,
            loadingTask: { destroy: mocks.destroyDocument },
        }));

        const extracted: Array<{ pageNumber: number; text: string; words: unknown; pageWidth: unknown; pageHeight: unknown }> = [];
        for await (const page of streamBrowserSearchDocumentPages('/tmp/multi-page.pdf')) {
            extracted.push({
                pageNumber: page.pageNumber,
                text: page.text,
                words: page.words,
                pageWidth: page.pageWidth,
                pageHeight: page.pageHeight,
            });
            expect(mocks.loadBrowserPdfDocument).toHaveBeenCalledTimes(1);
            expect(mocks.destroyDocument).toHaveBeenCalledTimes(0);
            expect(mocks.cleanupDocument).not.toHaveBeenCalled();
            expect(pageCleanups[page.pageNumber - 1]).toHaveBeenCalledTimes(1);
        }

        expect(extracted).toHaveLength(totalPages);
        expect(extracted[0]).toEqual({ pageNumber: 1, text: 'page 1', words: undefined, pageWidth: undefined, pageHeight: undefined });
        expect(extracted[totalPages - 1]).toEqual({
            pageNumber: totalPages,
            text: `page ${totalPages}`,
            words: undefined,
            pageWidth: undefined,
            pageHeight: undefined,
        });
        for (const call of extractSpy.mock.calls) {
            expect(call[1]?.includeWordBoxes).toBeUndefined();
        }
        expect(mocks.readableRevision).toHaveBeenCalledTimes(1);
        expect(mocks.loadBrowserPdfDocument).toHaveBeenCalledTimes(1);
        expect(mocks.loadBrowserPdfDocument.mock.calls[0]![1]).not.toHaveProperty('onRangeBytesLoaded');
        expect(mocks.cleanupDocument).not.toHaveBeenCalled();
        expect(mocks.destroyDocument).toHaveBeenCalledTimes(1);
    });

    it('fails closed on mid-stream revision drift without reopening or serving subsequent pages', async () => {
        mocks.loadBrowserPdfDocument.mockResolvedValue({
            numPages: 40,
            getPage: mocks.getPage,
            cleanup: mocks.cleanupDocument,
            loadingTask: { destroy: mocks.destroyDocument },
        });
        let extractedPages = 0;
        mocks.extractBrowserSearchPageData.mockImplementation(async () => {
            extractedPages += 1;
            return { text: `page ${extractedPages}` };
        });
        let revisionChecks = 0;
        mocks.assertDocumentRevisionCurrent.mockImplementation(async () => {
            revisionChecks += 1;
            if (extractedPages >= 33) {
                throw new Error('Stale revision mid-stream');
            }
        });

        const { streamBrowserSearchDocumentPages } = await import('@app/platform/browser-api/browserSearchCore');
        const seenPages: number[] = [];
        const readAll = async () => {
            for await (const page of streamBrowserSearchDocumentPages('/tmp/drifted.pdf')) {
                seenPages.push(page.pageNumber);
            }
        };

        await expect(readAll()).rejects.toThrow('Stale revision mid-stream');
        expect(revisionChecks).toBeGreaterThan(0);
        expect(seenPages).toHaveLength(32);
        expect(mocks.readableRevision).toHaveBeenCalledTimes(1);
        expect(mocks.loadBrowserPdfDocument).toHaveBeenCalledTimes(1);
        expect(mocks.destroyDocument).toHaveBeenCalledTimes(1);
    });

    it('fails closed on recentWordGeometry cache hits when the document revision drifts and clears cached state', async () => {
        mocks.loadBrowserPdfDocument.mockResolvedValue({
            numPages: 2,
            getPage: mocks.getPage,
            cleanup: mocks.cleanupDocument,
            loadingTask: { destroy: mocks.destroyDocument },
        });
        mocks.extractBrowserSearchPageData.mockResolvedValue({
            text: 'Alpha',
            words: [{ text: 'Alpha', x: 10, y: 90, width: 30, height: 10 }],
            pageWidth: 200,
            pageHeight: 200,
        });

        const { loadBrowserSearchDocument } = await import('@app/platform/browser-api/browserSearchCore');
        const doc = await loadBrowserSearchDocument('/tmp/cached-drift.pdf');
        try {
            await expect(doc.extractPage(1)).resolves.toEqual({ pageNumber: 1, text: 'Alpha' });
            expect(mocks.getPage).toHaveBeenCalledTimes(1);
            expect(doc.canExtractWordBoxes(1)).toBe(true);

            // Simulate revision drift before requesting the cached word boxes.
            mocks.assertDocumentRevisionCurrent.mockRejectedValue(new Error('Document revision changed'));

            await expect(doc.extractPage(1, { includeWordBoxes: true })).rejects.toThrow('Document revision changed');
            expect(mocks.getPage).toHaveBeenCalledTimes(1);
            expect(mocks.destroyDocument).toHaveBeenCalledTimes(1);
            expect(doc.canExtractWordBoxes(1)).toBe(false);

            // Once failed closed, later calls reject immediately without re-checking or re-reading.
            const revisionCallsAfterFailure = mocks.assertDocumentRevisionCurrent.mock.calls.length;
            await expect(doc.extractPage(2)).rejects.toThrow('Document revision changed');
            expect(mocks.assertDocumentRevisionCurrent).toHaveBeenCalledTimes(revisionCallsAfterFailure);
            expect(mocks.getPage).toHaveBeenCalledTimes(1);
        } finally {
            await doc.destroy();
        }
    });

    it('fails closed on pure-EVB lookups when revision drifts between cached pages or during crop/EVB reads', async () => {
        mocks.loadBrowserPdfDocument.mockResolvedValue({
            numPages: 2,
            getPage: mocks.getPage,
            cleanup: mocks.cleanupDocument,
            loadingTask: { destroy: mocks.destroyDocument },
        });
        mocks.pageOps.mockImplementation(async (type: string, payload: { pages?: number[] }) => {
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
                    evbOcrLines: [{ text: `שלום ${pageNumber}`, words: [] }],
                })),
            };
        });

        const { loadBrowserSearchDocument } = await import('@app/platform/browser-api/browserSearchCore');
        // Case 1: drift after page 1 populated the EVB window and crop status caches.
        const doc1 = await loadBrowserSearchDocument('/tmp/evb-drift-cached.pdf');
        try {
            await expect(doc1.extractPage(1)).resolves.toEqual({ pageNumber: 1, text: 'שלום 1' });
            mocks.assertDocumentRevisionCurrent.mockRejectedValue(new Error('EVB revision drifted after cache fill'));
            await expect(doc1.extractPage(2)).rejects.toThrow('EVB revision drifted after cache fill');
            expect(mocks.destroyDocument).toHaveBeenCalledTimes(1);
        } finally {
            await doc1.destroy();
        }

        // Case 2: drift occurring during the readPageCropStatuses lookup must fail closed instead of falling back to 'unknown'.
        mocks.assertDocumentRevisionCurrent.mockReset();
        mocks.assertDocumentRevisionCurrent.mockResolvedValue(undefined);
        mocks.destroyDocument.mockClear();
        let cropReadObserved = false;
        mocks.pageOps.mockImplementation(async (type: string, payload: { pages?: number[] }) => {
            if (type === 'readPageCropStatuses') {
                cropReadObserved = true;
                mocks.assertDocumentRevisionCurrent.mockRejectedValue(new Error('Revision drifted during crop read'));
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
                    evbOcrLines: [{ text: `שלום ${pageNumber}`, words: [] }],
                })),
            };
        });
        const doc2 = await loadBrowserSearchDocument('/tmp/evb-drift-inflight.pdf');
        try {
            await expect(doc2.extractPage(1)).rejects.toThrow('Revision drifted during crop read');
            expect(cropReadObserved).toBe(true);
            expect(mocks.getPage).not.toHaveBeenCalled();
            expect(mocks.destroyDocument).toHaveBeenCalledTimes(1);
        } finally {
            await doc2.destroy();
        }

        // Case 3: open-time revision drift destroys the opened document before returning.
        mocks.assertDocumentRevisionCurrent.mockReset();
        mocks.assertDocumentRevisionCurrent.mockRejectedValueOnce(new Error('Open-time revision drift'));
        mocks.destroyDocument.mockClear();
        await expect(loadBrowserSearchDocument('/tmp/open-drift.pdf')).rejects.toThrow('Open-time revision drift');
        expect(mocks.destroyDocument).toHaveBeenCalledTimes(1);
    });

    it('fails closed after destroy on regular, cached word-geometry, pure-EVB, and in-flight reads', async () => {
        mocks.loadBrowserPdfDocument.mockResolvedValue({
            numPages: 2,
            getPage: mocks.getPage,
            cleanup: mocks.cleanupDocument,
            loadingTask: { destroy: mocks.destroyDocument },
        });
        mocks.pageOps.mockImplementation(async (type: string, payload: { pages?: number[] }) => {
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
                        pageNumber: 2,
                        paintedText: false,
                        evbOcrLayer: true,
                        evbOcrLines: [{ text: 'שלום', words: [] }],
                    },
                ],
            };
        });
        mocks.extractBrowserSearchPageData.mockResolvedValue({
            text: 'Alpha',
            words: [{ text: 'Alpha', x: 10, y: 90, width: 30, height: 10 }],
            pageWidth: 200,
            pageHeight: 200,
        });

        const { loadBrowserSearchDocument } = await import('@app/platform/browser-api/browserSearchCore');
        const doc = await loadBrowserSearchDocument('/tmp/post-destroy.pdf');
        await expect(doc.extractPage(1)).resolves.toEqual({ pageNumber: 1, text: 'Alpha' });
        await expect(doc.extractPage(2)).resolves.toEqual({ pageNumber: 2, text: 'שלום' });
        expect(doc.canExtractWordBoxes(1)).toBe(true);

        await Promise.all([doc.destroy(), doc.destroy()]);
        expect(mocks.destroyDocument).toHaveBeenCalledTimes(1);
        expect(doc.canExtractWordBoxes(1)).toBe(false);

        const pageCallsBefore = mocks.getPage.mock.calls.length;
        const pageOpsCallsBefore = mocks.pageOps.mock.calls.length;
        await expect(doc.extractPage(1)).rejects.toThrow('Browser search document has already been destroyed');
        await expect(doc.extractPage(1, { includeWordBoxes: true })).rejects.toThrow('Browser search document has already been destroyed');
        await expect(doc.extractPage(2)).rejects.toThrow('Browser search document has already been destroyed');
        expect(mocks.getPage).toHaveBeenCalledTimes(pageCallsBefore);
        expect(mocks.pageOps).toHaveBeenCalledTimes(pageOpsCallsBefore);

        // In-flight extractPage aborted cleanly when destroy() is called mid-extraction.
        mocks.pageOps.mockResolvedValue({ pages: [] });
        const actualExtract = await vi.importActual<typeof TExtractBrowserSearchPageTextModule>(
            '@app/platform/browser-api/extractBrowserSearchPageText',
        );
        mocks.extractBrowserSearchPageData.mockImplementation(actualExtract.extractBrowserSearchPageData);
        const pageCleanup = vi.fn();
        const entered = Promise.withResolvers<void>();
        mocks.getPage.mockResolvedValue({
            view: [0, 0, 200, 200],
            cleanup: pageCleanup,
            getTextContent: () => {
                entered.resolve();
                return new Promise<never>(() => {});
            },
        });
        const docInFlight = await loadBrowserSearchDocument('/tmp/destroy-inflight.pdf');
        const pending = docInFlight.extractPage(1);
        await entered.promise;
        await docInFlight.destroy();
        await expect(pending).rejects.toThrow('Browser search document has already been destroyed');
        expect(pageCleanup).toHaveBeenCalledTimes(1);
    });

    it('bounds recentWordGeometry retention by page count, word count, and byte budget', async () => {
        const {
            RECENT_WORD_GEOMETRY_MAX_BYTES,
            RECENT_WORD_GEOMETRY_MAX_PAGES,
            RECENT_WORD_GEOMETRY_MAX_WORDS,
            loadBrowserSearchDocument,
        } = await import('@app/platform/browser-api/browserSearchCore');

        // 1) Page-count eviction: extracting MAX_PAGES + 3 pages evicts page 1 while keeping the newest page cached.
        const totalPages = RECENT_WORD_GEOMETRY_MAX_PAGES + 3;
        mocks.loadBrowserPdfDocument.mockResolvedValue({
            numPages: totalPages,
            getPage: mocks.getPage,
            cleanup: mocks.cleanupDocument,
            loadingTask: { destroy: mocks.destroyDocument },
        });
        mocks.getPage.mockImplementation(async (pageNumber: number) => ({ pageNumber, cleanup: vi.fn() }));
        mocks.extractBrowserSearchPageData.mockImplementation(async (page: { pageNumber: number }) => ({
            text: `page ${page.pageNumber}`,
            words: [{ text: `page${page.pageNumber}`, x: 1, y: 1, width: 10, height: 10 }],
            pageWidth: 200,
            pageHeight: 200,
        }));

        const docPages = await loadBrowserSearchDocument('/tmp/bounded-pages.pdf');
        try {
            for (let pageNumber = 1; pageNumber <= totalPages; pageNumber += 1) {
                await docPages.extractPage(pageNumber);
            }
            expect(mocks.getPage).toHaveBeenCalledTimes(totalPages);

            // Newest page hits cache (no extra getPage).
            const latest = await docPages.extractPage(totalPages, { includeWordBoxes: true });
            expect(latest.words).toHaveLength(1);
            expect(mocks.getPage).toHaveBeenCalledTimes(totalPages);

            // Evicted page 1 misses cache and re-reads cleanly from the single open document.
            const oldest = await docPages.extractPage(1, { includeWordBoxes: true });
            expect(oldest.words).toHaveLength(1);
            expect(mocks.getPage).toHaveBeenCalledTimes(totalPages + 1);
            expect(mocks.loadBrowserPdfDocument).toHaveBeenCalledTimes(1);
        } finally {
            await docPages.destroy();
        }

        // 2) Word-count eviction: two pages exceeding RECENT_WORD_GEOMETRY_MAX_WORDS evict page 1.
        mocks.getPage.mockClear();
        const halfPlusWords = Math.floor(RECENT_WORD_GEOMETRY_MAX_WORDS / 2) + 10;
        const makeWords = (count: number) =>
            Array.from({ length: count }, (_, index) => ({ text: `w${index}`, x: 1, y: 1, width: 5, height: 5 }));
        const wordsByPage = new Map<number, ReturnType<typeof makeWords>>([
            [1, makeWords(halfPlusWords)],
            [2, makeWords(halfPlusWords)],
        ]);
        mocks.extractBrowserSearchPageData.mockImplementation(async (page: { pageNumber: number }) => ({
            text: `dense ${page.pageNumber}`,
            words: wordsByPage.get(page.pageNumber) ?? [],
            pageWidth: 200,
            pageHeight: 200,
        }));
        const docWords = await loadBrowserSearchDocument('/tmp/bounded-words.pdf');
        try {
            await docWords.extractPage(1);
            await docWords.extractPage(2);
            expect(mocks.getPage).toHaveBeenCalledTimes(2);

            // Page 2 fits in cache.
            await docWords.extractPage(2, { includeWordBoxes: true });
            expect(mocks.getPage).toHaveBeenCalledTimes(2);

            // Page 1 was evicted by word ceiling and must re-extract.
            await docWords.extractPage(1, { includeWordBoxes: true });
            expect(mocks.getPage).toHaveBeenCalledTimes(3);
        } finally {
            await docWords.destroy();
        }

        // 3) Byte-budget eviction: two pages whose combined text exceeds RECENT_WORD_GEOMETRY_MAX_BYTES evict page 1.
        mocks.getPage.mockClear();
        const largeText = 'a'.repeat(Math.floor(RECENT_WORD_GEOMETRY_MAX_BYTES / 2) + 1024);
        mocks.extractBrowserSearchPageData.mockImplementation(async (page: { pageNumber: number }) => ({
            text: `${page.pageNumber}:${largeText}`,
            words: [{ text: 'a', x: 1, y: 1, width: 5, height: 5 }],
            pageWidth: 200,
            pageHeight: 200,
        }));
        const docBytes = await loadBrowserSearchDocument('/tmp/bounded-bytes.pdf');
        try {
            await docBytes.extractPage(1);
            await docBytes.extractPage(2);
            expect(mocks.getPage).toHaveBeenCalledTimes(2);

            await docBytes.extractPage(2, { includeWordBoxes: true });
            expect(mocks.getPage).toHaveBeenCalledTimes(2);

            await docBytes.extractPage(1, { includeWordBoxes: true });
            expect(mocks.getPage).toHaveBeenCalledTimes(3);
        } finally {
            await docBytes.destroy();
        }
    });

    it('handles pre-abort, post-open document abort, and call supersession cleanly', async () => {
        const { loadBrowserSearchDocument, streamBrowserSearchDocumentPages } = await import('@app/platform/browser-api/browserSearchCore');

        // 1) Pre-aborted load or stream fails immediately without opening revision or document.
        const preAborted = new AbortController();
        preAborted.abort();
        await expect(loadBrowserSearchDocument('/tmp/pre-aborted.pdf', { signal: preAborted.signal })).rejects.toThrow(
            'ERR_BROWSER_SEARCH_CANCELED',
        );
        const readStream = async () => {
            for await (const _page of streamBrowserSearchDocumentPages('/tmp/pre-aborted.pdf', { shouldContinue: () => false })) {
                // unreachable
            }
        };
        await expect(readStream()).rejects.toThrow('ERR_BROWSER_SEARCH_CANCELED');
        expect(mocks.readableRevision).not.toHaveBeenCalled();
        expect(mocks.loadBrowserPdfDocument).not.toHaveBeenCalled();

        // 2) Supersession on the same document handle: aborted call 1 does not poison EVB/crop readers or call 2.
        const evbFirstGate = Promise.withResolvers<void>();
        const cropFirstGate = Promise.withResolvers<void>();
        let evbCalls = 0;
        let cropCalls = 0;
        mocks.pageOps.mockImplementation(async (type: string, payload: { pages?: number[] }, opts?: { signal?: AbortSignal }) => {
            if (type === 'ocrTextVisibility') {
                evbCalls += 1;
                if (evbCalls === 1) {
                    evbFirstGate.resolve();
                    return new Promise<never>((_resolve, reject) => {
                        opts?.signal?.addEventListener('abort', () => reject(new DOMException('aborted', 'AbortError')), { once: true });
                    });
                }
                return {
                    pages: (payload.pages ?? []).map((pageNumber) => ({
                        pageNumber,
                        paintedText: false,
                        evbOcrLayer: true,
                        evbOcrLines: [{ text: 'superseded-evb-ok', words: [] }],
                    })),
                };
            }
            if (type === 'readPageCropStatuses') {
                cropCalls += 1;
                if (cropCalls === 1) {
                    cropFirstGate.resolve();
                    return new Promise<never>((_resolve, reject) => {
                        opts?.signal?.addEventListener('abort', () => reject(new DOMException('aborted', 'AbortError')), { once: true });
                    });
                }
                return {
                    pages: (payload.pages ?? []).map((pageNumber) => ({
                        pageNumber,
                        cropStatus: 'uncropped',
                    })),
                };
            }
            return { pages: [] };
        });

        const doc = await loadBrowserSearchDocument('/tmp/supersede.pdf');
        try {
            const firstEvbAbort = new AbortController();
            const firstEvbCall = doc.extractPage(1, { signal: firstEvbAbort.signal });
            await evbFirstGate.promise;
            firstEvbAbort.abort();
            await expect(firstEvbCall).rejects.toThrow('ERR_BROWSER_SEARCH_CANCELED');

            const firstCropAbort = new AbortController();
            const secondCall = doc.extractPage(1, { signal: firstCropAbort.signal });
            await cropFirstGate.promise;
            const thirdCall = doc.extractPage(1, { signal: new AbortController().signal });
            firstCropAbort.abort();
            await expect(secondCall).rejects.toThrow('ERR_BROWSER_SEARCH_CANCELED');
            await expect(thirdCall).resolves.toEqual({ pageNumber: 1, text: 'superseded-evb-ok' });
            expect(mocks.loadBrowserPdfDocument).toHaveBeenCalledTimes(1);
        } finally {
            await doc.destroy();
        }

        // 3) Aborting call 1 during getPage cleans up the late page and allows call 2 to succeed on the same open document.
        mocks.pageOps.mockResolvedValue({ pages: [] });
        const latePageCleanup = vi.fn();
        const latePageResolver = Promise.withResolvers<{ cleanup: ReturnType<typeof vi.fn> }>();
        let getPageAttempts = 0;
        mocks.getPage.mockImplementation(async () => {
            getPageAttempts += 1;
            if (getPageAttempts === 1) {
                return latePageResolver.promise;
            }
            return { cleanup: vi.fn() };
        });
        mocks.extractBrowserSearchPageData.mockResolvedValue({ text: 'fresh-page' });
        const docSupersedePage = await loadBrowserSearchDocument('/tmp/supersede-page.pdf');
        try {
            const firstPageAbort = new AbortController();
            const firstPageCall = docSupersedePage.extractPage(1, { signal: firstPageAbort.signal });
            await vi.waitFor(() => expect(getPageAttempts).toBe(1));
            firstPageAbort.abort();
            await expect(firstPageCall).rejects.toThrow('ERR_BROWSER_SEARCH_CANCELED');
            latePageResolver.resolve({ cleanup: latePageCleanup });
            await vi.waitFor(() => expect(latePageCleanup).toHaveBeenCalledTimes(1));

            await expect(docSupersedePage.extractPage(1, { signal: new AbortController().signal })).resolves.toEqual({
                pageNumber: 1,
                text: 'fresh-page',
            });
        } finally {
            await docSupersedePage.destroy();
        }

        // 4) Aborting the document-level loadOptions.signal cancels subsequent cache hits too.
        mocks.pageOps.mockResolvedValue({ pages: [] });
        mocks.extractBrowserSearchPageData.mockResolvedValue({
            text: 'Cached',
            words: [{ text: 'Cached', x: 1, y: 1, width: 10, height: 10 }],
            pageWidth: 200,
            pageHeight: 200,
        });
        const docAbort = new AbortController();
        const docWithSignal = await loadBrowserSearchDocument('/tmp/doc-signal.pdf', { signal: docAbort.signal });
        try {
            await expect(docWithSignal.extractPage(1)).resolves.toEqual({ pageNumber: 1, text: 'Cached' });
            docAbort.abort();
            await expect(docWithSignal.extractPage(1, { includeWordBoxes: true })).rejects.toThrow('ERR_BROWSER_SEARCH_CANCELED');
        } finally {
            await docWithSignal.destroy();
        }
    });

    it('enforces overBudget on regular extraction, cached word geometry, pure-EVB lookups, and stops streaming immediately', async () => {
        const { loadBrowserSearchDocument, streamBrowserSearchDocumentPages } = await import('@app/platform/browser-api/browserSearchCore');

        // 1) Cached word geometry hit exceeding tighter maxOutputBytes returns overBudget.
        mocks.extractBrowserSearchPageData.mockResolvedValue({
            text: '0123456789',
            words: [{ text: '0123456789', x: 1, y: 1, width: 50, height: 10 }],
            pageWidth: 200,
            pageHeight: 200,
        });
        const doc = await loadBrowserSearchDocument('/tmp/over-budget-cache.pdf');
        try {
            await expect(doc.extractPage(1)).resolves.toEqual({ pageNumber: 1, text: '0123456789' });
            await expect(doc.extractPage(1, { includeWordBoxes: true, maxOutputBytes: 4 })).resolves.toEqual({
                pageNumber: 1,
                text: '',
                overBudget: true,
            });
        } finally {
            await doc.destroy();
        }

        // 2) Pure-EVB page exceeding maxOutputBytes returns overBudget and disables wordBoxSupport.
        mocks.pageOps.mockImplementation(async (type: string, payload: { pages?: number[] }) => {
            if (type === 'readPageCropStatuses') {
                return { pages: (payload.pages ?? []).map((pageNumber) => ({ pageNumber, cropStatus: 'uncropped' })) };
            }
            return {
                pages: [
                    {
                        pageNumber: 1,
                        paintedText: false,
                        evbOcrLayer: true,
                        evbOcrLines: [{ text: 'שלום עולם', words: [] }],
                    },
                ],
            };
        });
        const evbDoc = await loadBrowserSearchDocument('/tmp/over-budget-evb.pdf');
        try {
            await expect(evbDoc.extractPage(1, { maxOutputBytes: 4 })).resolves.toEqual({
                pageNumber: 1,
                text: '',
                overBudget: true,
            });
            expect(evbDoc.canExtractWordBoxes(1)).toBe(false);
        } finally {
            await evbDoc.destroy();
        }

        // 3) Streaming stops immediately on overBudget without reading subsequent pages and destroys cleanly.
        mocks.pageOps.mockResolvedValue({ pages: [] });
        mocks.getPage.mockClear();
        mocks.destroyDocument.mockClear();
        mocks.loadBrowserPdfDocument.mockResolvedValue({
            numPages: 5,
            getPage: mocks.getPage,
            cleanup: mocks.cleanupDocument,
            loadingTask: { destroy: mocks.destroyDocument },
        });
        mocks.getPage.mockImplementation(async (pageNumber: number) => ({ pageNumber, cleanup: vi.fn() }));
        mocks.extractBrowserSearchPageData.mockImplementation(async (page: { pageNumber: number }) =>
            page.pageNumber === 2 ? { text: '', overBudget: true } : { text: `ok ${page.pageNumber}` },
        );

        const streamed: Array<{ pageNumber: number; text: string; overBudget?: true; pageCount: number }> = [];
        for await (const page of streamBrowserSearchDocumentPages('/tmp/over-budget-stream.pdf', { maxOutputBytes: 16 })) {
            streamed.push(page);
        }
        expect(streamed).toEqual([
            { pageNumber: 1, text: 'ok 1', pageCount: 5 },
            { pageNumber: 2, text: '', overBudget: true, pageCount: 5 },
        ]);
        expect(mocks.getPage).toHaveBeenCalledTimes(2);
        expect(mocks.destroyDocument).toHaveBeenCalledTimes(1);
    });

    it('S3: propagates post-open range read failures to pending getTextContent, streamTextContent, word-box, and catalogStream extractions without hanging', async () => {
        const actualExtract = await vi.importActual<typeof TExtractBrowserSearchPageTextModule>(
            '@app/platform/browser-api/extractBrowserSearchPageText',
        );
        mocks.extractBrowserSearchPageData.mockImplementation(actualExtract.extractBrowserSearchPageData);

        const triggerPostOpenRangeFailure = async (mode: 'getTextContent' | 'streamTextContent' | 'wordBoxes' | 'catalogStream') => {
            let fireRangeFailure: ((error: Error) => void) | undefined;
            const destroyTask = vi.fn(async () => {});
            const neverSettling = () => new Promise<never>(() => {});
            const pageEntered = Promise.withResolvers<void>();
            mocks.loadBrowserPdfDocument.mockImplementation(
                async (_stored: unknown, opts?: { onRangeReadFailure?: (error: Error) => void }) => {
                    fireRangeFailure = opts?.onRangeReadFailure;
                    return {
                        numPages: 1,
                        cleanup: mocks.cleanupDocument,
                        loadingTask: { destroy: destroyTask },
                        getPage: async () => ({
                            view: [0, 0, 200, 200],
                            cleanup: vi.fn(),
                            ...(mode === 'getTextContent' || mode === 'wordBoxes'
                                ? {
                                      getTextContent: () => {
                                          pageEntered.resolve();
                                          return neverSettling();
                                      },
                                  }
                                : {
                                      getTextContent: neverSettling,
                                      streamTextContent: () =>
                                          new ReadableStream({
                                              pull() {
                                                  pageEntered.resolve();
                                                  return neverSettling();
                                              },
                                          }),
                                  }),
                        }),
                    };
                },
            );

            const rangeError = new Error(`post-open range read failed during ${mode}`);
            let pendingOp: Promise<unknown>;
            if (mode === 'catalogStream') {
                const { readBrowserDocumentTextSnapshot } = await import('@app/platform/browser-api/browserOcrTextCatalog');
                const { requireDocumentRef } = await import('@contracts/documentRef');
                const { requireDocumentRevisionToken } = await import('@contracts/documentRevision');
                pendingOp = readBrowserDocumentTextSnapshot(
                    requireDocumentRef('browser://documents/test/post-open-catalog.pdf'),
                    requireDocumentRevisionToken('drt1:browser:rev-1'),
                    1,
                );
            } else {
                const { loadBrowserSearchDocument } = await import('@app/platform/browser-api/browserSearchCore');
                const doc = await loadBrowserSearchDocument(`/tmp/post-open-${mode}.pdf`);
                pendingOp = doc.extractPage(1, { includeWordBoxes: mode === 'wordBoxes' }).finally(() => doc.destroy());
            }

            await pageEntered.promise;
            expect(fireRangeFailure).toBeTypeOf('function');
            fireRangeFailure!(rangeError);
            await expect(pendingOp).rejects.toThrow(`post-open range read failed during ${mode}`);
            expect(destroyTask).toHaveBeenCalled();
        };

        await triggerPostOpenRangeFailure('getTextContent');
        await triggerPostOpenRangeFailure('streamTextContent');
        await triggerPostOpenRangeFailure('wordBoxes');
        await triggerPostOpenRangeFailure('catalogStream');
    });

    it('reuses positioned word boxes from a single text-extraction pass without rereading the page and reports actual word-box support', async () => {
        const actualExtract = await vi.importActual<typeof TExtractBrowserSearchPageTextModule>(
            '@app/platform/browser-api/extractBrowserSearchPageText',
        );
        mocks.extractBrowserSearchPageData.mockImplementation(actualExtract.extractBrowserSearchPageData);

        const getTextContent = vi.fn(async (pageNumber: number) =>
            pageNumber === 1
                ? {
                      items: [
                          {
                              str: 'Alpha',
                              dir: 'ltr',
                              transform: [10, 0, 0, 10, 10, 100],
                              width: 30,
                              height: 10,
                              fontName: 'f1',
                              hasEOL: false,
                          },
                      ],
                      styles: { f1: { fontFamily: 'sans-serif', vertical: false } },
                      lang: null,
                  }
                : {
                      items: [
                          {
                              str: 'שלום',
                              dir: 'rtl',
                              transform: [10, 0, 0, 10, 10, 100],
                              width: 30,
                              height: 10,
                              fontName: 'f1',
                              hasEOL: false,
                          },
                      ],
                      styles: { f1: { fontFamily: 'sans-serif', vertical: false } },
                      lang: null,
                  },
        );
        const pageCleanup = vi.fn();
        mocks.getPage.mockImplementation(async (pageNumber: number) => ({
            view: [0, 0, 200, 200],
            getTextContent: () => getTextContent(pageNumber),
            cleanup: pageCleanup,
        }));
        mocks.loadBrowserPdfDocument.mockResolvedValue({
            numPages: 2,
            getPage: mocks.getPage,
            cleanup: mocks.cleanupDocument,
            loadingTask: { destroy: mocks.destroyDocument },
        });

        const { loadBrowserSearchDocument } = await import('@app/platform/browser-api/browserSearchCore');
        const doc = await loadBrowserSearchDocument('/tmp/reuse-word-boxes.pdf');
        try {
            const textOnly = await doc.extractPage(1);
            expect(textOnly).toEqual({ pageNumber: 1, text: 'Alpha' });
            expect(doc.canExtractWordBoxes(1)).toBe(true);

            const withBoxes = await doc.extractPage(1, { includeWordBoxes: true });
            expect(withBoxes).toEqual({
                pageNumber: 1,
                text: 'Alpha',
                pageWidth: 200,
                pageHeight: 200,
                words: [{ text: 'Alpha', x: 10, y: 90, width: 30, height: 10 }],
            });
            expect(mocks.getPage).toHaveBeenCalledTimes(1);
            expect(getTextContent).toHaveBeenCalledTimes(1);

            const rtlPage = await doc.extractPage(2);
            expect(rtlPage).toEqual({ pageNumber: 2, text: 'שלום' });
            expect(doc.canExtractWordBoxes(2)).toBe(false);
        } finally {
            await doc.destroy();
        }
    });

    it('keeps readable pages around unsupported text in Rust browser search and catalog', async () => {
        await stubRealPageOpsWasmAndLoader();
        const blob = createRangeBlob(await buildPdfWithUnsupportedText());
        const { requireDocumentRef } = await import('@contracts/documentRef');
        const { requireDocumentRevisionToken } = await import('@contracts/documentRevision');
        const ref = requireDocumentRef('browser://documents/test/partial.pdf');
        const token = requireDocumentRevisionToken('drt1:browser:partial');
        mocks.readableRevision.mockResolvedValue({ blob, token, byteRevision: 1, instance: 1 });
        const { streamBrowserSearchDocumentPages } = await import('@app/platform/browser-api/browserSearchCore');
        const { readBrowserDocumentTextSnapshot } = await import('@app/platform/browser-api/browserOcrTextCatalog');
        const pages = [];
        for await (const page of streamBrowserSearchDocumentPages(ref)) {
            pages.push(page);
        }
        expect(pages).toEqual(EXPECTED_VISIBLE_PDF_TEXT.map((page) => ({ ...page, pageCount: 5 })));
        const snapshot = await readBrowserDocumentTextSnapshot(ref, token, 5);
        expect(snapshot.pages).toMatchObject(EXPECTED_VISIBLE_PDF_TEXT.filter((page) => page.pageNumber !== 4));
        expect(blob.log.wholeReads).toBe(0);
    });

    it('measures bounded Rust op54 read/request counts on a 40-page generated vector PDF with zero whole-blob reads and single open', async () => {
        const { counts } = await stubRealPageOpsWasmAndLoader();
        const totalPages = 40;
        const pdfBytes = await createGeneratedVectorPdf(totalPages);
        const rangeBlob = createRangeBlob(pdfBytes);

        mocks.readableBlob.mockResolvedValue(rangeBlob);
        mocks.readableRevision.mockResolvedValue({
            blob: rangeBlob,
            token: 'drt1:browser:vector-40',
            byteRevision: 1,
            instance: 1,
        });

        const { loadBrowserSearchDocument, streamBrowserSearchDocumentPages } = await import('@app/platform/browser-api/browserSearchCore');

        const streamedPages: Array<{ pageNumber: number; text: string; words: unknown }> = [];
        for await (const page of streamBrowserSearchDocumentPages('browser://documents/test/vector-40.pdf')) {
            streamedPages.push({ pageNumber: page.pageNumber, text: page.text, words: page.words });
        }

        expect(streamedPages).toHaveLength(totalPages);
        expect(streamedPages[0]?.text).toContain('Vector page 1 searchable token-1');
        expect(streamedPages[totalPages - 1]?.text).toContain(`Vector page ${totalPages} searchable token-${totalPages}`);
        expect(streamedPages.every((page) => page.words === undefined)).toBe(true);

        // Single immutable revision open, single document open (no 32-page rotation), one page + text query per page, bounded range reads only.
        expect(mocks.readableRevision).toHaveBeenCalledTimes(1);
        expect(counts.document).toBe(1);
        expect(counts.ocrTextVisibility).toBe(1);
        expect(counts.readPageCropStatuses).toBe(0);
        expect(counts.page).toBe(totalPages);
        expect(counts.text).toBe(totalPages);
        expect(rangeBlob.log.wholeReads).toBe(0);
        expect(rangeBlob.log.slices.length).toBeGreaterThan(0);

        // Verify loadBrowserSearchDocument reuses cached word boxes without a second op54 text read, then fails closed on drift.
        const doc = await loadBrowserSearchDocument('browser://documents/test/vector-40.pdf');
        try {
            const textBefore = counts.text;
            const page1TextOnly = await doc.extractPage(1);
            expect(page1TextOnly.text).toContain('Vector page 1 searchable token-1');
            expect(counts.text).toBe(textBefore + 1);
            expect(doc.canExtractWordBoxes(1)).toBe(true);

            const page1WithBoxes = await doc.extractPage(1, { includeWordBoxes: true });
            expect(page1WithBoxes.words?.length).toBeGreaterThan(0);
            expect(counts.text).toBe(textBefore + 1);

            await doc.extractPage(2);
            const textBeforeDrift = counts.text;
            mocks.assertDocumentRevisionCurrent.mockRejectedValueOnce(new Error('Vector revision drifted'));
            await expect(doc.extractPage(2, { includeWordBoxes: true })).rejects.toThrow('Vector revision drifted');
            expect(counts.text).toBe(textBeforeDrift);
        } finally {
            await doc.destroy();
        }
        expect(rangeBlob.log.wholeReads).toBe(0);
    });

    it('measures bounded Rust op54 read/request counts on public scan/EVB fixtures with zero whole-blob reads', async () => {
        const { counts } = await stubRealPageOpsWasmAndLoader();
        const rtlOcrBytes = new Uint8Array(await readFile(join(process.cwd(), 'tests/fixtures/browser/rtl-ocr/saved-rtl-ocr.pdf')));
        const rtlBlob = createRangeBlob(rtlOcrBytes);
        mocks.readableBlob.mockResolvedValue(rtlBlob);
        mocks.readableRevision.mockResolvedValue({
            blob: rtlBlob,
            token: 'drt1:browser:saved-rtl-ocr',
            byteRevision: 1,
            instance: 1,
        });

        const { streamBrowserSearchDocumentPages } = await import('@app/platform/browser-api/browserSearchCore');
        const rtlPages: Array<{ pageNumber: number; text: string; words: unknown }> = [];
        for await (const page of streamBrowserSearchDocumentPages('browser://documents/test/saved-rtl-ocr.pdf')) {
            rtlPages.push({ pageNumber: page.pageNumber, text: page.text, words: page.words });
        }

        expect(rtlPages.length).toBeGreaterThan(0);
        expect(rtlPages.some((page) => page.text.length > 0)).toBe(true);
        expect(rtlPages.every((page) => page.words === undefined)).toBe(true);
        expect(mocks.readableRevision).toHaveBeenCalledTimes(1);
        expect(counts.document).toBe(1);
        expect(counts.ocrTextVisibility).toBe(1);
        expect(counts.readPageCropStatuses).toBe(1);
        // Uncropped pure-EVB scan bypasses op54 page/text extraction completely.
        expect(counts.page).toBe(0);
        expect(counts.text).toBe(0);
        expect(rtlBlob.log.wholeReads).toBe(0);
        expect(rtlBlob.log.slices.length).toBeGreaterThan(0);

        // Also measure a non-EVB searchable CCITT scan fixture.
        const ccittBytes = new Uint8Array(await readFile(join(process.cwd(), 'tests/fixtures/optimize-searchable-ccitt.pdf')));
        const ccittBlob = createRangeBlob(ccittBytes);
        mocks.readableRevision.mockClear();
        mocks.readableBlob.mockResolvedValue(ccittBlob);
        mocks.readableRevision.mockResolvedValue({
            blob: ccittBlob,
            token: 'drt1:browser:searchable-ccitt',
            byteRevision: 1,
            instance: 1,
        });
        const countsBeforeCcitt = { ...counts };
        const ccittPages: Array<{ pageNumber: number; text: string; words: unknown }> = [];
        for await (const page of streamBrowserSearchDocumentPages('browser://documents/test/searchable-ccitt.pdf')) {
            ccittPages.push({ pageNumber: page.pageNumber, text: page.text, words: page.words });
        }
        expect(ccittPages.length).toBeGreaterThan(0);
        expect(ccittPages.every((page) => page.words === undefined)).toBe(true);
        expect(mocks.readableRevision).toHaveBeenCalledTimes(1);
        expect(counts.document - countsBeforeCcitt.document).toBe(1);
        expect(counts.ocrTextVisibility - countsBeforeCcitt.ocrTextVisibility).toBe(1);
        expect(counts.page - countsBeforeCcitt.page).toBe(ccittPages.length);
        expect(counts.text - countsBeforeCcitt.text).toBe(ccittPages.length);
        expect(ccittBlob.log.wholeReads).toBe(0);
        expect(ccittBlob.log.slices.length).toBeGreaterThan(0);
    });
});
