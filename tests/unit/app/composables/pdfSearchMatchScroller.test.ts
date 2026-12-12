import { describe, expect, it, vi } from 'vitest';
import { createPdfSearchMatchScroller } from '@app/modules/pdf-viewer/engine/pdf-search-match-scroller/createPdfSearchMatchScroller';
import { requirePageIndex } from '@contracts/pageNumbers';

describe('createPdfSearchMatchScroller', () => {
    it('emits exactly one semantic rect request with no polling or private scroll', () => {
        const revealSearchNavigationTarget = vi.fn();
        const scroller = createPdfSearchMatchScroller({
            getCurrentSearchMatch: () => ({
                pageIndex: requirePageIndex(2),
                pageWidth: 200,
                pageHeight: 400,
                words: [
                    {
                        x: 20,
                        y: 80,
                        width: 40,
                        height: 20,
                    },
                ],
            }),
            revealSearchNavigationTarget,
        });
        scroller.requestScrollToMatch(2);
        expect(revealSearchNavigationTarget).toHaveBeenCalledOnce();
        const marker = revealSearchNavigationTarget.mock.calls[0]?.[1]?.markerRect;
        expect(revealSearchNavigationTarget.mock.calls[0]?.[0]).toBe(3);
        expect(marker?.left).toBeCloseTo(0.1);
        expect(marker?.top).toBeCloseTo(0.2);
        expect(marker?.width).toBeCloseTo(0.2);
        expect(marker?.height).toBeCloseTo(0.05);
    });

    it('navigates a vertical text-only match through its exact text anchor', () => {
        const revealSearchNavigationTarget = vi.fn();
        const scroller = createPdfSearchMatchScroller({
            getCurrentSearchMatch: () => ({
                pageIndex: requirePageIndex(0),
                startOffset: 1,
                endOffset: 3,
                excerpt: {
                    prefix: true,
                    suffix: true,
                    before: '日',
                    match: '本語',
                    after: '文',
                },
            }),
            revealSearchNavigationTarget,
        });
        scroller.requestScrollToMatch(0);
        expect(revealSearchNavigationTarget).toHaveBeenCalledWith(1, {
            textAnchor: {
                text: '本語',
                prefix: '日',
                suffix: '文',
                searchRange: {
                    startOffset: 1,
                    endOffset: 3,
                },
            },
        });
        expect(revealSearchNavigationTarget.mock.calls[0]?.[1]).not.toHaveProperty('markerRect');
    });

    it('carries page-local identity and search semantics for an index fallback', () => {
        const revealSearchNavigationTarget = vi.fn();
        const scroller = createPdfSearchMatchScroller({
            getCurrentSearchMatch: () => ({
                pageIndex: requirePageIndex(4),
                pageMatchIndex: 2,
                matchIndex: 12,
                startOffset: 420,
                endOffset: 426,
                excerpt: {
                    prefix: true,
                    suffix: true,
                    before: 'before ',
                    match: 'needle',
                    after: ' after',
                },
            }),
            getCurrentSearchPageMatches: () => ({
                searchQuery: 'needle',
                searchOptions: {
                    matchCase: false,
                    wholeWord: true,
                    useRegex: false,
                },
                matches: [{ start: 100 }, { start: 200 }, { start: 300 }],
            }),
            revealSearchNavigationTarget,
        });

        scroller.requestScrollToMatch(4);

        expect(revealSearchNavigationTarget).toHaveBeenCalledTimes(1);
        expect(revealSearchNavigationTarget.mock.calls[0]?.[1]).toMatchObject({
            textAnchor: {
                pageMatchIndex: 2,
                matchIndex: 12,
                searchQuery: 'needle',
                searchOptions: { wholeWord: true },
                expectedPageMatchCount: 3,
            },
        });
    });

    it('omits expected page match count for reversed native ranges', () => {
        const revealSearchNavigationTarget = vi.fn();
        const scroller = createPdfSearchMatchScroller({
            getCurrentSearchMatch: () => ({
                pageIndex: requirePageIndex(0),
                pageMatchIndex: 0,
                matchIndex: 12,
                startOffset: 42,
                endOffset: 48,
                excerpt: {
                    prefix: true,
                    suffix: true,
                    before: 'before ',
                    match: 'needle',
                    after: ' after',
                },
            }),
            getCurrentSearchPageMatches: () => ({
                searchQuery: 'needle',
                matches: [{ start: 100 }, { start: 20 }],
            }),
            revealSearchNavigationTarget,
        });

        scroller.requestScrollToMatch(0);

        const textAnchor = revealSearchNavigationTarget.mock.calls[0]?.[1]?.textAnchor;
        expect(textAnchor).toBeDefined();
        expect(textAnchor).not.toHaveProperty('expectedPageMatchCount');
    });
});
