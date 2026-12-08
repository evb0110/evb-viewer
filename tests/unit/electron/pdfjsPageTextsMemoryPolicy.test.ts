import {beforeEach, describe, expect, it, vi} from 'vitest';
import type {IPdfjsMemoryStats} from '@electron/features/search/pdfjsPageTexts';

const mockState = vi.hoisted(() => ({
    numPages: 12,
    docCleanupCalls: 0,
    pageCleanupCalls: 0,
    destroyCalls: 0,
    onDocCleanup: null as (() => void) | null,
}));

vi.mock('pdfjs-dist/legacy/build/pdf.mjs', () => ({
    VerbosityLevel: {ERRORS: 0},
    PDFDataRangeTransport: class {},
    getDocument: () => ({
        promise: Promise.resolve({
            numPages: mockState.numPages,
            getPage: async (pageNumber: number) => ({
                pageNumber,
                cleanup: () => {
                    mockState.pageCleanupCalls += 1;
                },
            }),
            cleanup: async () => {
                mockState.docCleanupCalls += 1;
                mockState.onDocCleanup?.();
            },
        }),
        destroy: async () => {
            mockState.destroyCalls += 1;
        },
    }),
}));

vi.mock('pdfjs-dist/legacy/build/pdf.worker.mjs', () => ({}));

vi.mock('@pdf-core/pdfjsPageText', () => ({
    readPdfjsPageText: async (page: {pageNumber?: number}) => ({
        status: 'available' as const,
        text: `page ${page.pageNumber ?? 0}`,
    }),
}));

const {extractPdfjsPageTexts, extractTextWithPdfjs} = await import('@electron/features/search/pdfjsPageTexts');

const MIB = 1024 * 1024;
const LOW_STATS: IPdfjsMemoryStats = {
    used_heap_size: 20 * MIB,
    heap_size_limit: 96 * MIB,
    external_memory: 8 * MIB,
};
const HIGH_HEAP_STATS: IPdfjsMemoryStats = {
    used_heap_size: 60 * MIB,
    heap_size_limit: 96 * MIB,
    external_memory: 8 * MIB,
};
const HIGH_EXTERNAL_STATS: IPdfjsMemoryStats = {
    used_heap_size: 20 * MIB,
    heap_size_limit: 96 * MIB,
    external_memory: 65 * MIB,
};

beforeEach(() => {
    mockState.numPages = 12;
    mockState.docCleanupCalls = 0;
    mockState.pageCleanupCalls = 0;
    mockState.destroyCalls = 0;
    mockState.onDocCleanup = null;
});

describe('extractPdfjsPageTexts memory-pressure cleanup and retirement policy (SFS-1)', () => {
    it('does not call doc.cleanup() when memory stays below thresholds while still calling page.cleanup() and destroy()', async () => {
        mockState.numPages = 10;
        const pages: number[] = [];
        const result = await extractPdfjsPageTexts('/fake/low.pdf', {}, (page) => pages.push(page.pageNumber), undefined, {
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
        const result = await extractPdfjsPageTexts(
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
        const result = await extractPdfjsPageTexts(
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
        const result = await extractPdfjsPageTexts(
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
        const result = await extractPdfjsPageTexts(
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
        const result = await extractPdfjsPageTexts(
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
        const result = await extractPdfjsPageTexts(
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

    it('extractTextWithPdfjs consumes continuation batches after memory retirement to return all requested pages', async () => {
        mockState.numPages = 4;
        const pages = await extractTextWithPdfjs(
            '/fake/extract-all-continuations.pdf',
            {},
            {
                purpose: 'visible-search',
                readMemoryStats: () => HIGH_EXTERNAL_STATS,
            },
        );

        expect(pages.map((page) => page.pageNumber)).toEqual([1, 2, 3, 4]);
        expect(mockState.destroyCalls).toBe(4);
    });
});
