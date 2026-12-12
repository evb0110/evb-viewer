import {beforeEach, describe, expect, it, vi} from 'vitest';
import type {IPdfTextMemoryStats} from '@electron/features/search/pdfTextExtraction';

const mockState = vi.hoisted(() => ({
    numPages: 12,
    docCleanupCalls: 0,
    pageCleanupCalls: 0,
    destroyCalls: 0,
    wasmMemoryBytes: 0,
    onDocCleanup: null as (() => void) | null,
    receivedMaxOutputBytes: [] as Array<number | undefined>,
    pageTextByNumber: null as Map<number, string> | null,
}));

vi.mock('@electron/features/search/rustPdfViewerSource', () => ({
    PDF_SOURCE_CHANGED_ERROR_MESSAGE: 'PDF source changed during text extraction',
    isRustPdfViewerCompatibilityError: () => false,
    openRustPdfViewerDocument: async () => ({
        numPages: mockState.numPages,
        hasLabels: false,
        hasDestinations: false,
        getPage: async (pageNumber: number) => ({
            pageNumber,
            view: [0, 0, 600, 800] as const,
            rotate: 0 as const,
            userUnit: 1,
            hasAnnotations: false,
            hasStructure: false,
            getViewport: () => ({width: 600, height: 800, transform: [1, 0, 0, -1, 0, 800] as const}),
            getTextContent: async () => ({items: [], styles: {}, lang: null}),
            getStructTree: async () => null,
            cleanup: () => {
                mockState.pageCleanupCalls += 1;
            },
        }),
        cleanup: async () => {
            mockState.docCleanupCalls += 1;
            mockState.onDocCleanup?.();
        },
        destroy: async () => {
            mockState.destroyCalls += 1;
        },
        memoryBytes: () => mockState.wasmMemoryBytes,
    }),
}));

vi.mock('@pdf-core/pdfPageText', () => ({
    readPdfPageText: async (page: {getTextContent?: unknown; view?: unknown}, options?: {maxOutputBytes?: number}) => {
        mockState.receivedMaxOutputBytes.push(options?.maxOutputBytes);
        const pageNumber = mockState.receivedMaxOutputBytes.length;
        void page;
        return {
            status: 'available' as const,
            text: mockState.pageTextByNumber?.get(pageNumber) ?? `page ${pageNumber}`,
        };
    },
}));

const {extractPdfPageTexts, extractPdfDocumentText} = await import('@electron/features/search/pdfTextExtraction');

const MIB = 1024 * 1024;
const LOW_STATS: IPdfTextMemoryStats = {
    used_heap_size: 20 * MIB,
    heap_size_limit: 96 * MIB,
    external_memory: 8 * MIB,
};
const HIGH_HEAP_STATS: IPdfTextMemoryStats = {
    used_heap_size: 60 * MIB,
    heap_size_limit: 96 * MIB,
    external_memory: 8 * MIB,
};
const HIGH_EXTERNAL_STATS: IPdfTextMemoryStats = {
    used_heap_size: 20 * MIB,
    heap_size_limit: 96 * MIB,
    external_memory: 65 * MIB,
};

beforeEach(() => {
    mockState.numPages = 12;
    mockState.docCleanupCalls = 0;
    mockState.pageCleanupCalls = 0;
    mockState.destroyCalls = 0;
    mockState.wasmMemoryBytes = 0;
    mockState.onDocCleanup = null;
    mockState.receivedMaxOutputBytes = [];
    mockState.pageTextByNumber = null;
});

describe('extractPdfPageTexts memory-pressure cleanup and retirement policy (SFS-1)', () => {
    it('does not call doc.cleanup() when memory stays below thresholds while still calling page.cleanup() and destroy()', async () => {
        mockState.numPages = 10;
        const pages: number[] = [];
        const result = await extractPdfPageTexts('/fake/low.pdf', {}, (page) => pages.push(page.pageNumber), undefined, {
            purpose: 'visible-search',
            readMemoryStats: () => LOW_STATS,
        });

        expect(result).toEqual({batchLimitReached: false});
        expect(pages).toEqual([1, 2, 3, 4, 5, 6, 7, 8, 9, 10]);
        expect(mockState.docCleanupCalls).toBe(0);
        expect(mockState.pageCleanupCalls).toBe(10);
        expect(mockState.destroyCalls).toBe(1);
    });

    it('calls doc.cleanup() once on soft heap pressure and continues when memory drops below threshold', async () => {
        mockState.numPages = 10;
        let currentStats = LOW_STATS;
        let emitted = 0;
        mockState.onDocCleanup = () => {
            currentStats = LOW_STATS;
        };

        const pages: number[] = [];
        const result = await extractPdfPageTexts(
            '/fake/soft-heap.pdf',
            {},
            (page) => {
                pages.push(page.pageNumber);
                emitted += 1;
                if (emitted === 3) {
                    currentStats = HIGH_HEAP_STATS;
                }
            },
            undefined,
            {
                purpose: 'visible-search',
                readMemoryStats: () => currentStats,
            },
        );

        expect(result).toEqual({batchLimitReached: false});
        expect(pages).toEqual([1, 2, 3, 4, 5, 6, 7, 8, 9, 10]);
        expect(mockState.docCleanupCalls).toBe(1);
        expect(mockState.pageCleanupCalls).toBe(10);
        expect(mockState.destroyCalls).toBe(1);
    });

    it('triggers doc.cleanup() on external_memory > 64 MiB and continues after reclaiming', async () => {
        mockState.numPages = 6;
        let currentStats = LOW_STATS;
        mockState.onDocCleanup = () => {
            currentStats = LOW_STATS;
        };

        const pages: number[] = [];
        const result = await extractPdfPageTexts(
            '/fake/soft-external.pdf',
            {},
            (page) => {
                pages.push(page.pageNumber);
                if (page.pageNumber === 2) {
                    currentStats = HIGH_EXTERNAL_STATS;
                }
            },
            undefined,
            {
                purpose: 'visible-search',
                readMemoryStats: () => currentStats,
            },
        );

        expect(result).toEqual({batchLimitReached: false});
        expect(pages).toEqual([1, 2, 3, 4, 5, 6]);
        expect(mockState.docCleanupCalls).toBe(1);
    });

    it('retires with {batchLimitReached: true, nextPage} when pressure persists immediately after doc.cleanup()', async () => {
        mockState.numPages = 10;
        let currentStats = LOW_STATS;

        const pages: number[] = [];
        const result = await extractPdfPageTexts(
            '/fake/persistent.pdf',
            {},
            (page) => {
                pages.push(page.pageNumber);
                if (page.pageNumber === 4) {
                    currentStats = HIGH_HEAP_STATS;
                }
            },
            undefined,
            {
                purpose: 'visible-search',
                readMemoryStats: () => currentStats,
            },
        );

        expect(result).toEqual({batchLimitReached: true, nextPage: 5});
        expect(pages).toEqual([1, 2, 3, 4]);
        expect(mockState.docCleanupCalls).toBe(1);
        expect(mockState.pageCleanupCalls).toBe(4);
        expect(mockState.destroyCalls).toBe(1);
    });

    it('retires immediately without a second cleanup when pressure re-triggers within fewer than 8 emitted pages', async () => {
        mockState.numPages = 15;
        let currentStats = LOW_STATS;
        mockState.onDocCleanup = () => {
            currentStats = LOW_STATS;
        };

        const pages: number[] = [];
        const result = await extractPdfPageTexts(
            '/fake/retrigger-soon.pdf',
            {},
            (page) => {
                pages.push(page.pageNumber);
                // First trigger at emittedCount=2 -> cleanup; re-trigger at emittedCount=9 (delta=7 < 8) -> retire!
                if (page.pageNumber === 2 || page.pageNumber === 9) {
                    currentStats = HIGH_HEAP_STATS;
                }
            },
            undefined,
            {
                purpose: 'visible-search',
                readMemoryStats: () => currentStats,
            },
        );

        expect(result).toEqual({batchLimitReached: true, nextPage: 10});
        expect(pages).toEqual([1, 2, 3, 4, 5, 6, 7, 8, 9]);
        expect(mockState.docCleanupCalls).toBe(1);
        expect(mockState.destroyCalls).toBe(1);
    });

    it('allows a second doc.cleanup() when pressure re-triggers after at least 8 emitted pages', async () => {
        mockState.numPages = 12;
        let currentStats = LOW_STATS;
        mockState.onDocCleanup = () => {
            currentStats = LOW_STATS;
        };

        const pages: number[] = [];
        const result = await extractPdfPageTexts(
            '/fake/retrigger-later.pdf',
            {},
            (page) => {
                pages.push(page.pageNumber);
                // First trigger at emittedCount=2 -> cleanup; second trigger at emittedCount=10 (delta=8) -> cleanup again.
                if (page.pageNumber === 2 || page.pageNumber === 10) {
                    currentStats = HIGH_HEAP_STATS;
                }
            },
            undefined,
            {
                purpose: 'visible-search',
                readMemoryStats: () => currentStats,
            },
        );

        expect(result).toEqual({batchLimitReached: false});
        expect(pages).toEqual([1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12]);
        expect(mockState.docCleanupCalls).toBe(2);
    });

    it('finishes normally without retiring when pressure triggers only on the final page', async () => {
        mockState.numPages = 4;
        let currentStats = LOW_STATS;

        const pages: number[] = [];
        const result = await extractPdfPageTexts(
            '/fake/final-page.pdf',
            {},
            (page) => {
                pages.push(page.pageNumber);
                if (page.pageNumber === 4) {
                    currentStats = HIGH_HEAP_STATS;
                }
            },
            undefined,
            {
                purpose: 'visible-search',
                readMemoryStats: () => currentStats,
            },
        );

        expect(result).toEqual({batchLimitReached: false});
        expect(pages).toEqual([1, 2, 3, 4]);
        expect(mockState.docCleanupCalls).toBe(0);
    });

    it('extractPdfDocumentText consumes continuation batches after memory retirement including empty pageNumbers normalization', async () => {
        mockState.numPages = 4;
        const pages = await extractPdfDocumentText(
            '/fake/extract-all-continuations.pdf',
            {},
            {
                purpose: 'visible-search',
                pageNumbers: [],
                readMemoryStats: () => HIGH_EXTERNAL_STATS,
            },
        );

        expect(pages.map((page) => page.pageNumber)).toEqual([1, 2, 3, 4]);
        expect(mockState.destroyCalls).toBe(4);
    });

    it('emits terminal overBudget when maxTotalTextBytes is exceeded within a batch or across continuation batches', async () => {
        mockState.numPages = 5;
        // Each mock page emits `page N` (6 bytes). With maxTotalTextBytes = 15, pages 1..2 total 12 bytes
        // and page 3 crosses 15 bytes -> terminal overBudget record on page 3.
        const pages = await extractPdfDocumentText(
            '/fake/extract-total-budget.pdf',
            {},
            {
                purpose: 'visible-search',
                maxTotalTextBytes: 15,
                readMemoryStats: () => HIGH_EXTERNAL_STATS,
            },
        );

        expect(pages).toEqual([
            {pageNumber: 1, text: 'page 1'},
            {pageNumber: 2, text: 'page 2'},
            {pageNumber: 3, text: '', overBudget: true},
        ]);
    });

    it('applies maxTotalTextBytes to normalized page text without shrinking readPdfPageText maxOutputBytes below maxPageBytes', async () => {
        mockState.numPages = 2;
        mockState.pageTextByNumber = new Map([
            [1, 'page one'],
            [2, 'searchable'],
        ]);
        const pages = await extractPdfDocumentText(
            '/fake/extract-normalized-fit.pdf',
            {},
            {
                purpose: 'visible-search',
                maxPageBytes: 64,
                maxTotalTextBytes: 18,
                readMemoryStats: () => LOW_STATS,
            },
        );

        expect(pages).toEqual([
            {pageNumber: 1, text: 'page one'},
            {pageNumber: 2, text: 'searchable'},
        ]);
        expect(mockState.receivedMaxOutputBytes).toEqual([64, 64]);
    });

    it('triggers doc.cleanup() and retires when default memory monitoring observes WASM linear memory > 64 MiB', async () => {
        mockState.numPages = 5;
        mockState.wasmMemoryBytes = 70 * MIB;
        const pages: number[] = [];
        const result = await extractPdfPageTexts('/fake/wasm-pressure.pdf', {}, (page) => pages.push(page.pageNumber), undefined, {
            purpose: 'visible-search',
        });

        expect(result).toEqual({batchLimitReached: true, nextPage: 2});
        expect(pages).toEqual([1]);
        expect(mockState.docCleanupCalls).toBe(1);
        expect(mockState.destroyCalls).toBe(1);
    });
});
