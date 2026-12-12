import { afterEach, describe, expect, it, vi } from 'vitest';
import type { IPdfDocument } from '@app/types/pdfDocument';
import type { IPdfOcrPageTextVisibility } from '@contracts/pdfOcrTextVisibility';

const mocks = vi.hoisted(() => ({
    runBrowserPageOpsWorkerRequest: vi.fn(),
    loadBrowserPdfDocument: vi.fn(),
}));

vi.mock('@app/platform/browser-api/browserPageOpsWorkerClient', () => ({
    runBrowserPageOpsWorkerRequest: mocks.runBrowserPageOpsWorkerRequest,
}));

vi.mock('@app/platform/browser-api/loadBrowserPdfDocument', () => ({
    loadBrowserPdfDocument: mocks.loadBrowserPdfDocument,
}));

const { BROWSER_OCR_VISIBILITY_BATCH_PAGES, openBrowserEvbStrippedPdfForPages, readBrowserOcrVisibility, resolveBrowserPagePaintedBoxes } =
    await import('@app/platform/browser-api/browserOcrVisibility');

function makeVisibility(pageNumber: number, overrides: Partial<IPdfOcrPageTextVisibility> = {}): IPdfOcrPageTextVisibility {
    return {
        pageNumber,
        evbOcrLayer: true,
        paintedText: true,
        hiddenText: false,
        uncertain: null,
        unsupported: null,
        evbOcrLines: null,
        imageCoverage: 0.64,
        bitonalImageCoverage: 0.64,
        rotation: 0,
        ...overrides,
    };
}

describe('browserOcrVisibility', () => {
    afterEach(() => {
        vi.clearAllMocks();
    });

    it('reads whole-book browser visibility in bounded windows and retains results from successful windows', async () => {
        const pageNumbers = Array.from({ length: 624 }, (_, index) => index + 1);
        const batchLengths: number[] = [];
        mocks.runBrowserPageOpsWorkerRequest.mockImplementation(async (_op: string, payload: { pages: number[] }) => {
            batchLengths.push(payload.pages.length);
            // Simulate a failure on window 2 while windows 1 and 3 succeed.
            if (batchLengths.length === 2) {
                return {
                    status: 'failed',
                    error: { code: 'too-large', message: 'window 2 failed' },
                };
            }
            return {
                format: 'evb-pdf-ocr-text-visibility',
                schemaVersion: 5,
                pages: payload.pages.map((pageNumber) => makeVisibility(pageNumber)),
            };
        });

        const result = await readBrowserOcrVisibility(new Blob(['%PDF-1.7']), pageNumbers, new AbortController().signal);

        expect(batchLengths).toEqual([
            BROWSER_OCR_VISIBILITY_BATCH_PAGES,
            BROWSER_OCR_VISIBILITY_BATCH_PAGES,
            624 - 2 * BROWSER_OCR_VISIBILITY_BATCH_PAGES,
        ]);
        expect(result.warning).toContain('window 2 failed');
        // Windows 1 (pages 1..256) and 3 (pages 513..624) are retained rather than discarded.
        expect(result.visibility.size).toBe(624 - BROWSER_OCR_VISIBILITY_BATCH_PAGES);
        expect(result.visibility.has(1)).toBe(true);
        expect(result.visibility.has(257)).toBe(false);
        expect(result.visibility.has(624)).toBe(true);
    });

    it('opens a zero-copy EVB-stripped PDF view for repeat hybrid pages and fails closed when stripping is unavailable', async () => {
        const source = new Blob(['%PDF-1.7\n']);
        const visibility = new Map<number, IPdfOcrPageTextVisibility>([
            [1, makeVisibility(1, { evbOcrLayer: false, paintedText: true })],
            [2, makeVisibility(2, { evbOcrLayer: true, paintedText: true })],
        ]);
        const strippedDoc = {
            getPage: vi.fn(async () => ({
                getViewport: () => ({ width: 200, height: 400, transform: [1, 0, 0, -1, 0, 400] }),
                getTextContent: async () => ({
                    items: [{ str: '88', transform: [12, 0, 0, 12, 20, 360], width: 14, height: 12 }],
                }),
                cleanup: vi.fn(),
            })),
            loadingTask: { destroy: vi.fn(async () => undefined) },
        } as unknown as IPdfDocument;
        mocks.runBrowserPageOpsWorkerRequest.mockResolvedValueOnce({
            format: 'evb-pdf-ocr-text-visibility',
            schemaVersion: 5,
            pages: [],
            stripIncrementBase64: Buffer.from('\n%%EOF\n').toString('base64'),
        });
        mocks.loadBrowserPdfDocument.mockResolvedValueOnce(strippedDoc);

        const openedSignal = new AbortController().signal;
        const opened = await openBrowserEvbStrippedPdfForPages(source, [{ pageNumber: 1 }, { pageNumber: 2 }], visibility, openedSignal);
        expect(opened).toBe(strippedDoc);
        expect(mocks.loadBrowserPdfDocument).toHaveBeenCalledWith(expect.any(Blob), { signal: openedSignal });
        expect(mocks.runBrowserPageOpsWorkerRequest).toHaveBeenCalledWith(
            'ocrTextVisibility',
            expect.objectContaining({ pages: [2], stripEvbOcrIncrement: true }),
            expect.anything(),
        );

        const signal = new AbortController().signal;
        // Fresh hybrid page reuses fallback boxes; repeat hybrid page probes the stripped view.
        const freshBoxes = await resolveBrowserPagePaintedBoxes(visibility.get(1), opened, 1, [[0.1, 0.1, 0.2, 0.15]], signal);
        expect(freshBoxes).toEqual([[0.1, 0.1, 0.2, 0.15]]);
        const repeatBoxes = await resolveBrowserPagePaintedBoxes(visibility.get(2), opened, 2, [[0.9, 0.9, 1, 1]], signal);
        expect(repeatBoxes).toHaveLength(1);
        expect(repeatBoxes![0]![0]).toBeCloseTo(0.1, 4);

        // If stripped view could not be opened, repeat hybrid page returns undefined (fail closed).
        const unavailable = await resolveBrowserPagePaintedBoxes(visibility.get(2), null, 2, [[0.9, 0.9, 1, 1]], signal);
        expect(unavailable).toBeUndefined();
    });
});
