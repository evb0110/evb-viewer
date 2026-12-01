import * as visualMatchEngine from '@app/modules/pdf-viewer/engine/search/buildVisualMatchesWithCurrent';
import {setBrowserLogSink} from '@app/utils/browserLogger';
// @vitest-environment happy-dom

import {describe, expect, it, vi} from 'vitest';
import type {IPdfPageMatches, IPdfSearchMatch} from '@app/types/pdfUi';
import {markVisualMatchesWithCurrent, reconcileVisualMatches} from '@app/modules/pdf-viewer/engine/search/buildVisualMatchesWithCurrent';
import {usePdfSearchHighlight} from '@app/modules/pdf-viewer/runtime/composables/usePdfSearchHighlight';
import {
    assembleTextLayerSearchText,
    clearTextLayerTextMapping,
    createTextLayerRangeForSearchMatch,
    createTextLayerRangeForSearchOccurrence,
    getCachedTextLayerIndex,
    highlightTextRunInPdfjsStyle,
    registerTextLayerTextMapping,
} from '@app/modules/pdf-viewer/engine/search/pdfSearchHighlightDom';
import {requirePageIndex} from '@contracts/pageNumbers';
import type {IAssembledSearchablePageText} from '@contracts/search';
import {STORAGE_KEYS} from '@app/constants/storageKeys';
import {assembleSearchablePageText, findPdfSearchMatches} from '@pdf-core';
import {matchPdfSearchPageWindow} from '@pdf-core/pdfSearchCore';
import {restorePdfjsRtlItemTexts} from '@pdf-core/pdfjsTextItems';
import {matchBrowserSearchPageWindowInWorker} from '@app/platform/browser-api/public';

vi.mock('@app/platform/browser-api/public', () => ({
    matchBrowserSearchPageWindowInWorker: vi.fn(
        async (...[text, query, options, maxMatches, resultOffset]: Parameters<typeof matchPdfSearchPageWindow>) =>
            matchPdfSearchPageWindow(text, query, options, maxMatches, resultOffset),
    ),
}));

async function reconcileVisualMatchesWithCurrent(
    pageMatches: IPdfPageMatches,
    currentMatch: IPdfSearchMatch | null,
    layerText: string,
    assembledLayerText?: IAssembledSearchablePageText,
) {
    return markVisualMatchesWithCurrent(
        await reconcileVisualMatches(pageMatches, layerText, assembledLayerText),
        pageMatches,
        currentMatch,
    );
}

describe('usePdfSearchHighlight', () => {
    it('highlights pointed RTL text when the backend omits generated word separators', async () => {
        const raw = 'ַהְק';
        const layer = document.createElement('div');
        const items = ['ַה', 'ְק'];
        const spans = items.map((text) => {
            const span = document.createElement('span');
            span.textContent = text;
            span.dir = 'rtl';
            span.style.setProperty('--scale-x', '-1');
            layer.append(span);
            return span;
        });
        registerTextLayerTextMapping(layer, {
            textDivs: spans,
            textContentItemsStr: items,
        });
        const assembled = assembleTextLayerSearchText(getCachedTextLayerIndex(layer));
        expect(assembled.text).toBe('הַ קְ');
        const pageMatches: IPdfPageMatches = {
            pageIndex: requirePageIndex(0),
            pageText: 'הַקְ',
            searchQuery: 'הַקְ',
            matches: [
                {
                    matchIndex: 0,
                    start: 0,
                    end: 4,
                },
            ],
        };

        const ranges = await reconcileVisualMatchesWithCurrent(pageMatches, null, raw, assembled);

        expect(ranges).toEqual([
            {
                start: 0,
                end: 4,
                isCurrent: false,
            },
        ]);
        expect(raw.slice(ranges[0]!.start, ranges[0]!.end)).toBe(raw);
    });

    it('bounds drifted visual matches to the supplied window and preserves a later page ordinal', async () => {
        const pageMatches: IPdfPageMatches = {
            pageIndex: requirePageIndex(0),
            pageText: '',
            searchQuery: 'alpha',
            matches: Array.from({length: 500}, (_, index) => ({
                pageMatchIndex: index + 500,
                matchIndex: index + 500,
                start: 6 + (index + 500) * 6,
                end: 11 + (index + 500) * 6,
            })),
        };
        const result = await reconcileVisualMatchesWithCurrent(
            pageMatches,
            {
                pageIndex: requirePageIndex(0),
                pageMatchIndex: 999,
                matchIndex: 999,
                startOffset: 6000,
                endOffset: 6005,
            },
            'head ' + 'alpha '.repeat(50_000) + 'tail',
        );
        expect(result).toHaveLength(500);
        expect(result[0]).toEqual({
            start: 3005,
            end: 3010,
            isCurrent: false,
        });
        expect(result.at(-1)).toEqual({
            start: 5999,
            end: 6004,
            isCurrent: true,
        });
        expect(result.filter((match) => match.isCurrent)).toHaveLength(1);
    });

    it('keeps backend identity instead of re-finding matches in the rendered layer', async () => {
        const pageMatches: IPdfPageMatches = {
            pageIndex: requirePageIndex(0),
            pageText: '',
            searchQuery: 'alpha',
            searchOptions: {
                matchCase: false,
                wholeWord: false,
                useRegex: false,
            },
            matches: [
                {
                    matchIndex: 0,
                    start: 11,
                    end: 16,
                },
                {
                    matchIndex: 1,
                    start: 0,
                    end: 5,
                },
            ],
        };
        const currentMatch: IPdfSearchMatch = {
            pageIndex: requirePageIndex(0),
            pageMatchIndex: 1,
            matchIndex: 1,
            startOffset: 0,
            endOffset: 5,
        };

        const result = await reconcileVisualMatchesWithCurrent(pageMatches, currentMatch, 'alpha beta alpha');

        expect(result).toEqual([
            {
                start: 11,
                end: 16,
                isCurrent: false,
            },
            {
                start: 0,
                end: 5,
                isCurrent: true,
            },
        ]);
    });

    it('keeps compatible backend offsets instead of adding extra local matches', async () => {
        const pageMatches: IPdfPageMatches = {
            pageIndex: requirePageIndex(0),
            pageText: '',
            searchQuery: 'alpha',
            matches: [
                {
                    matchIndex: 0,
                    start: 0,
                    end: 5,
                },
            ],
        };

        const result = await reconcileVisualMatchesWithCurrent(pageMatches, null, 'alpha beta alpha');

        expect(result).toEqual([
            {
                start: 0,
                end: 5,
                isCurrent: false,
            },
        ]);
    });

    it('reconciles backend ranges with the rendered layer before selecting the current occurrence', async () => {
        const pageMatches: IPdfPageMatches = {
            pageIndex: requirePageIndex(0),
            pageText: '',
            searchQuery: 'alpha',
            searchOptions: {
                matchCase: false,
                wholeWord: false,
                useRegex: false,
            },
            matches: [
                {
                    matchIndex: 10,
                    start: 100,
                    end: 105,
                },
                {
                    matchIndex: 11,
                    start: 12,
                    end: 17,
                },
            ],
        };
        const currentMatch: IPdfSearchMatch = {
            pageIndex: requirePageIndex(0),
            pageMatchIndex: 1,
            matchIndex: 11,
            startOffset: 12,
            endOffset: 17,
        };

        const result = await reconcileVisualMatchesWithCurrent(pageMatches, currentMatch, 'alpha alpha alpha');

        expect(result).toEqual([
            {
                start: 0,
                end: 5,
                isCurrent: false,
            },
            {
                start: 12,
                end: 17,
                isCurrent: true,
            },
        ]);
    });

    it('maps rendered-layer fallback matches back to raw text-run offsets', async () => {
        const pageMatches: IPdfPageMatches = {
            pageIndex: requirePageIndex(0),
            pageText: '',
            searchQuery: 'Lezgian',
            matches: [
                {
                    matchIndex: 0,
                    start: 100,
                    end: 107,
                },
            ],
        };
        const currentMatch: IPdfSearchMatch = {
            pageIndex: requirePageIndex(0),
            pageMatchIndex: 0,
            matchIndex: 0,
            startOffset: 100,
            endOffset: 107,
        };
        const assembledLayerText = assembleSearchablePageText([{text: 'prefix'}, {text: 'Lezgian'}]);

        expect(await reconcileVisualMatchesWithCurrent(pageMatches, currentMatch, 'prefixLezgian', assembledLayerText)).toEqual([
            {
                start: 6,
                end: 13,
                isCurrent: true,
            },
        ]);
    });

    it('rejects in-bounds backend offsets that point at different rendered text', async () => {
        const pageMatches: IPdfPageMatches = {
            pageIndex: requirePageIndex(0),
            pageText: '',
            searchQuery: 'Lezgian',
            matches: [
                {
                    matchIndex: 0,
                    start: 0,
                    end: 7,
                },
            ],
        };
        const assembledLayerText = assembleSearchablePageText([{text: 'prefix'}, {text: 'Lezgian'}]);

        expect(await reconcileVisualMatchesWithCurrent(pageMatches, null, 'prefixLezgian', assembledLayerText)).toEqual([
            {
                start: 6,
                end: 13,
                isCurrent: false,
            },
        ]);
    });

    it('keeps each ordinal when a drifted native range coincides with another ligature', async () => {
        const layerText = 'oﬃce oﬃce oﬃce';
        const pageMatches: IPdfPageMatches = {
            pageIndex: requirePageIndex(0),
            pageText: '',
            searchQuery: 'office',
            matches: [0, 10, 20].map((start, matchIndex) => ({
                matchIndex,
                start,
                end: start + 4,
            })),
        };
        const sourceMatches = findPdfSearchMatches(layerText, 'office');
        for (const [pageMatchIndex, source] of sourceMatches.entries()) {
            const current = pageMatches.matches[pageMatchIndex]!;
            const ranges = await reconcileVisualMatchesWithCurrent(
                pageMatches,
                {
                    pageIndex: requirePageIndex(0),
                    pageMatchIndex,
                    matchIndex: current.matchIndex,
                    startOffset: current.start,
                    endOffset: current.end,
                },
                layerText,
            );
            expect(ranges).toHaveLength(3);
            expect(ranges.filter((range) => range.isCurrent)).toEqual([
                {
                    start: source.startOffset,
                    end: source.endOffset,
                    isCurrent: true,
                },
            ]);
        }
    });

    it('keeps the page-local current occurrence when equal-count native offsets drift', async () => {
        const pageMatches: IPdfPageMatches = {
            pageIndex: requirePageIndex(0),
            pageText: '',
            searchQuery: 'needle',
            matches: [
                {
                    matchIndex: 0,
                    start: 8,
                    end: 14,
                },
                {
                    matchIndex: 1,
                    start: 15,
                    end: 21,
                },
            ],
        };
        const currentMatch: IPdfSearchMatch = {
            pageIndex: requirePageIndex(0),
            pageMatchIndex: 0,
            matchIndex: 0,
            startOffset: 8,
            endOffset: 14,
        };

        expect(await reconcileVisualMatchesWithCurrent(pageMatches, currentMatch, 'needle prefix needle extra')).toEqual([
            {
                start: 0,
                end: 6,
                isCurrent: true,
            },
            {
                start: 14,
                end: 20,
                isCurrent: false,
            },
        ]);
    });

    it('does not preserve backend identity after falling back from shifted reversed ranges', async () => {
        const pageMatches: IPdfPageMatches = {
            pageIndex: requirePageIndex(0),
            pageText: '',
            searchQuery: 'alpha',
            matches: [
                {
                    matchIndex: 10,
                    start: 12,
                    end: 17,
                },
                {
                    matchIndex: 11,
                    start: 1,
                    end: 6,
                },
            ],
        };
        const currentMatch: IPdfSearchMatch = {
            pageIndex: requirePageIndex(0),
            pageMatchIndex: 0,
            matchIndex: 10,
            startOffset: 12,
            endOffset: 17,
        };

        expect(await reconcileVisualMatchesWithCurrent(pageMatches, currentMatch, 'alpha beta alpha')).toEqual([
            {
                start: 0,
                end: 5,
                isCurrent: false,
            },
            {
                start: 11,
                end: 16,
                isCurrent: true,
            },
        ]);
    });

    it('requires distinct rendered occurrences for duplicate backend ranges', async () => {
        const pageMatches: IPdfPageMatches = {
            pageIndex: requirePageIndex(0),
            pageText: '',
            searchQuery: 'alpha',
            matches: [
                {
                    matchIndex: 0,
                    start: 0,
                    end: 5,
                },
                {
                    matchIndex: 1,
                    start: 0,
                    end: 5,
                },
            ],
        };

        expect(await reconcileVisualMatchesWithCurrent(pageMatches, null, 'alpha beta alpha')).toEqual([
            {
                start: 0,
                end: 5,
                isCurrent: false,
            },
            {
                start: 11,
                end: 16,
                isCurrent: false,
            },
        ]);
    });

    it('maps collapsed fake-bold text to one authoritative highlight set', async () => {
        const segment = 'alpha beta gamma delta '.repeat(8);
        const pageMatches: IPdfPageMatches = {
            pageIndex: requirePageIndex(0),
            pageText: segment,
            searchQuery: 'alpha',
            matches: [
                {
                    matchIndex: 0,
                    start: 0,
                    end: 5,
                },
            ],
        };

        expect(await reconcileVisualMatchesWithCurrent(pageMatches, null, segment.repeat(2))).toEqual([
            {
                start: 0,
                end: 5,
                isCurrent: false,
            },
        ]);
    });
});

describe('pdfSearchHighlightDom text-layer mapping', () => {
    it.each(['dom', 'css'])('retains every repeated ligature identity in %s paint without changing selection', async (mode) => {
        const registry = new Map<string, Set<Range>>();
        vi.stubGlobal('CSS', {highlights: registry});
        vi.stubGlobal('Highlight', class extends Set<Range> {});
        window.localStorage.setItem(STORAGE_KEYS.HIGHLIGHT_MODE, mode);
        const layer = document.createElement('div');
        const items = ['ﬃ', ' ', 'ﬃ'];
        const spans = items.map((text) => {
            const span = document.createElement('span');
            span.textContent = text;
            layer.append(span);
            return span;
        });
        registerTextLayerTextMapping(layer, {
            textDivs: spans,
            textContentItemsStr: items,
        });
        const matches = findPdfSearchMatches('ﬃ ﬃ', 'f').map((range, index) => ({
            start: range.startOffset,
            end: range.endOffset,
            matchIndex: 40 + index,
            pageMatchIndex: index,
        }));
        const pageMatches: IPdfPageMatches = {
            pageIndex: requirePageIndex(0),
            pageText: '',
            searchQuery: 'f',
            matches,
        };
        const highlight = usePdfSearchHighlight();
        try {
            const visual = await reconcileVisualMatches(pageMatches, 'ﬃ ﬃ');
            expect(visual.map((match) => match.pageMatchIndex)).toEqual([0, 1, 2, 3]);
            const select = (index: number) =>
                highlight.highlightPage(layer, pageMatches, {
                    pageIndex: pageMatches.pageIndex,
                    matchIndex: 40 + index,
                    pageMatchIndex: index,
                    startOffset: matches[index]!.start,
                    endOffset: matches[index]!.end,
                });
            select(0);
            if (mode === 'dom') {
                await expect.poll(() => spans[0]!.querySelector('.pdf-search-highlight--current')?.textContent).toBe('ﬃ');
            } else {
                await expect.poll(() => highlight.getCurrentMatchRanges(layer).length).toBeGreaterThan(0);
            }
            const selection = document.createRange();
            selection.selectNodeContents(layer);
            for (const index of [0, 1, 2, 3, 2, 1, 0]) {
                select(index);
                const span = spans[index < 2 ? 0 : 2]!;
                if (mode === 'dom') {
                    await expect.poll(() => span.querySelector('.pdf-search-highlight--current')?.textContent).toBe('ﬃ');
                } else {
                    const ranges = highlight.getCurrentMatchRanges(layer);
                    expect(ranges.length).toBeGreaterThan(0);
                    for (const range of ranges) {
                        expect(span.contains(range.startContainer)).toBe(true);
                        expect(range.toString()).toBe('ﬃ');
                        expect(registry.get('pdf-search-current-match')?.has(range)).toBe(true);
                    }
                }
                expect(selection.toString()).toBe('ﬃ ﬃ');
                expect(layer.textContent).toBe('ﬃ ﬃ');
                if (mode === 'dom') {
                    expect(spans[index < 2 ? 2 : 0]!.querySelector('.pdf-search-highlight--current')).toBeNull();
                }
            }
        } finally {
            highlight.clearHighlights(layer);
            window.localStorage.removeItem(STORAGE_KEYS.HIGHLIGHT_MODE);
            vi.unstubAllGlobals();
        }
    });
    it.each([false, true])('keeps selected text intact while next and previous change the current mark (drift: %s)', async (drift) => {
        const layer = document.createElement('div');
        const span = document.createElement('span');
        span.textContent = 'needle needle needle';
        layer.append(span);
        registerTextLayerTextMapping(layer, {
            textDivs: [span],
            textContentItemsStr: [span.textContent],
        });
        const pageMatches: IPdfPageMatches = {
            pageIndex: requirePageIndex(0),
            pageText: drift ? '' : span.textContent,
            searchQuery: 'needle',
            matches: [0, 7, 14].map((start, matchIndex) => ({
                start: start + (drift ? 100 : 0),
                end: start + 6 + (drift ? 100 : 0),
                matchIndex,
                pageMatchIndex: matchIndex,
            })),
        };
        const highlight = usePdfSearchHighlight();
        const select = (index: number) =>
            highlight.highlightPage(layer, pageMatches, {
                pageIndex: pageMatches.pageIndex,
                matchIndex: index,
                pageMatchIndex: index,
                startOffset: pageMatches.matches[index]!.start,
                endOffset: pageMatches.matches[index]!.end,
            });
        select(0);
        await expect.poll(() => layer.querySelectorAll('.pdf-search-highlight').length).toBe(3);
        const marks = [...layer.querySelectorAll('.pdf-search-highlight')];
        const selection = document.createRange();
        selection.selectNodeContents(marks[0]!);
        for (const index of [1, 2, 1, 0]) {
            select(index);
            await expect
                .poll(
                    () => layer.querySelector('.pdf-search-highlight--current') === layer.querySelectorAll('.pdf-search-highlight')[index],
                )
                .toBe(true);
            expect(layer.querySelectorAll('.pdf-search-highlight--current')).toHaveLength(1);
            expect(selection.toString()).toBe('needle');
            expect(layer.textContent).toBe('needle needle needle');
        }
        highlight.highlightPage(layer, pageMatches, null);
        await expect.poll(() => layer.querySelectorAll('.pdf-search-highlight--current').length).toBe(0);
        expect(selection.toString()).toBe('needle');
        highlight.clearHighlights(layer);
        expect(layer.querySelector('.pdf-search-highlight')).toBeNull();
    });

    it.each([
        {
            text: 'needle needle',
            normalized: 'needle needle',
            query: 'needle',
            offsets: [
                {
                    start: 0,
                    end: 6,
                },
                {
                    start: 7,
                    end: 13,
                },
            ],
            steps: [1, 0, 1],
            paintedText: ['needle', 'needle'],
            paintedStarts: [0, 7],
        },
        {
            text: 'ﬃﬃ',
            normalized: 'ﬃﬃ',
            query: 'f|if',
            offsets: [
                {
                    start: 0,
                    end: 1,
                },
                {
                    start: 0,
                    end: 1,
                },
                {
                    start: 0,
                    end: 2,
                },
                {
                    start: 1,
                    end: 2,
                },
            ],
            steps: [2, 0, 2],
            paintedText: ['ﬃ', 'ﬃ', 'ﬃﬃ', 'ﬃ'],
            paintedStarts: [0, 0, 0, 1],
        },
    ])(
        'moves CSS current paint for $text while keeping the other view',
        ({text, normalized, query, offsets, steps, paintedText, paintedStarts}) => {
            const registry = new Map<string, Set<Range>>();
            vi.stubGlobal('CSS', {highlights: registry});
            vi.stubGlobal('Highlight', class extends Set<Range> {});
            window.localStorage.setItem(STORAGE_KEYS.HIGHLIGHT_MODE, 'css');
            const pageMatches: IPdfPageMatches = {
                pageIndex: requirePageIndex(0),
                pageText: normalized,
                searchQuery: query,
                searchOptions: {useRegex: true},
                matches: offsets.map((range, matchIndex) => ({
                    ...range,
                    matchIndex,
                })),
            };
            const views = [usePdfSearchHighlight(), usePdfSearchHighlight()];
            const layers = views.map(() => {
                const layer = document.createElement('div');
                const span = document.createElement('span');
                span.textContent = text;
                layer.append(span);
                registerTextLayerTextMapping(layer, {
                    textDivs: [span],
                    textContentItemsStr: [text],
                });
                return layer;
            });
            const current = (index: number): IPdfSearchMatch => ({
                pageIndex: pageMatches.pageIndex,
                matchIndex: index,
                pageMatchIndex: index,
                startOffset: offsets[index]!.start,
                endOffset: offsets[index]!.end,
            });
            try {
                views.forEach((view, index) => view.highlightPage(layers[index]!, pageMatches, current(0)));
                const otherRange = views[1]!.getCurrentMatchRanges(layers[1]!)[0]!;
                for (const index of steps) {
                    views[0]!.highlightPage(layers[0]!, pageMatches, current(index));
                    const ranges = views[0]!.getCurrentMatchRanges(layers[0]!);
                    expect(ranges[0]!.toString()).toBe(paintedText[index]);
                    expect(ranges[0]!.startOffset).toBe(paintedStarts[index]);
                    const currentRanges = [...ranges, ...views[1]!.getCurrentMatchRanges(layers[1]!)];
                    expect(registry.get('pdf-search-current-match')?.size).toBe(currentRanges.length);
                    expect(registry.get('pdf-search-current-match')?.has(ranges[0]!)).toBe(true);
                    expect(registry.get('pdf-search-current-match')?.has(otherRange)).toBe(true);
                    expect((registry.get('pdf-search-match')?.size ?? 0) + currentRanges.length).toBe(offsets.length * 2);
                }
                views[1]!.clearHighlights(layers[1]!);
                expect(registry.get('pdf-search-current-match')?.size).toBe(views[0]!.getCurrentMatchRanges(layers[0]!).length);
                expect(layers[0]!.textContent).toBe(text);
                views[0]!.clearHighlights(layers[0]!);
                expect(registry.has('pdf-search-current-match')).toBe(false);
                expect(registry.has('pdf-search-match')).toBe(false);
            } finally {
                window.localStorage.removeItem(STORAGE_KEYS.HIGHLIGHT_MODE);
                vi.unstubAllGlobals();
            }
        },
    );

    it('paints a fragmented occurrence from a later result window', async () => {
        const layer = document.createElement('div');
        const items = ['needle', '\n', ...'needle'];
        const spans = items.map((text) => {
            const span = document.createElement('span');
            span.textContent = text;
            layer.append(span);
            return span;
        });
        registerTextLayerTextMapping(layer, {
            textDivs: spans,
            textContentItemsStr: items,
        });
        const highlight = usePdfSearchHighlight();
        highlight.highlightPage(
            layer,
            {
                pageIndex: requirePageIndex(0),
                pageText: '',
                searchQuery: 'needle',
                searchOptions: {
                    useRegex: true,
                    matchCase: false,
                    wholeWord: false,
                },
                matches: [
                    {
                        start: 7,
                        end: 13,
                        matchIndex: 1,
                        pageMatchIndex: 1,
                    },
                ],
            },
            {
                pageIndex: requirePageIndex(0),
                startOffset: 7,
                endOffset: 13,
                matchIndex: 1,
                pageMatchIndex: 1,
            },
        );
        await expect
            .poll(() => [...layer.querySelectorAll('.pdf-search-highlight--current')].map((element) => element.textContent).join(''))
            .toBe('needle');
        expect(spans[0]?.querySelector('.pdf-search-highlight')).toBeNull();
        expect(layer.textContent).toBe('needle\nneedle');
        highlight.clearHighlights(layer);
    });

    it.each([false, true])('selects the fragmented second occurrence despite full ordinal coverage (regex: %s)', async (useRegex) => {
        const layer = document.createElement('div');
        const items = ['needle', '\n', ...'needle', '\n', 'needle'];
        const spans = items.map((text) => {
            const span = document.createElement('span');
            span.textContent = text;
            layer.append(span);
            return span;
        });
        registerTextLayerTextMapping(layer, {
            textDivs: spans,
            textContentItemsStr: items,
        });
        const highlight = usePdfSearchHighlight();
        highlight.highlightPage(
            layer,
            {
                pageIndex: requirePageIndex(0),
                pageText: '',
                searchQuery: 'needle',
                searchOptions: {
                    useRegex,
                    matchCase: false,
                    wholeWord: false,
                },
                matches: [
                    {
                        start: 7,
                        end: 13,
                        matchIndex: 1,
                        pageMatchIndex: 1,
                    },
                ],
            },
            {
                pageIndex: requirePageIndex(0),
                startOffset: 7,
                endOffset: 13,
                matchIndex: 1,
                pageMatchIndex: 1,
            },
        );
        await expect
            .poll(() =>
                spans
                    .slice(2, 8)
                    .map((span) => span.querySelector('.pdf-search-highlight--current')?.textContent ?? '')
                    .join(''),
            )
            .toBe('needle');
        expect(spans.at(-1)?.querySelector('.pdf-search-highlight')).toBeNull();
        expect(layer.textContent).toBe(items.join(''));
        highlight.clearHighlights(layer);
    });

    it.each([
        {
            text: 'ﬃﬃ',
            query: 'f|if',
            currentOrdinal: 0,
            expected: 'ﬃ',
        },
        {
            text: 'ﬃﬃ',
            query: 'f|if',
            currentOrdinal: 1,
            expected: 'ﬃ',
        },
        {
            text: 'ﬃﬃ',
            query: 'f|if',
            currentOrdinal: 2,
            expected: 'ﬃﬃ',
        },
        {
            text: 'ﬃﬃ',
            query: 'f|if',
            currentOrdinal: 3,
            expected: 'ﬃ',
        },
        {
            text: 'banana',
            query: 'ana',
            currentOrdinal: 0,
            expected: 'ana',
        },
        {
            text: 'banana',
            query: 'ana',
            currentOrdinal: 1,
            expected: 'ana',
        },
    ])(
        'preserves selectable text and current priority for overlapping ranges ($text, ordinal $currentOrdinal)',
        async ({text, query, currentOrdinal, expected}) => {
            const layer = document.createElement('div');
            const span = document.createElement('span');
            span.textContent = text;
            layer.append(span);
            registerTextLayerTextMapping(layer, {
                textDivs: [span],
                textContentItemsStr: [text],
            });
            const ranges =
                text === 'banana'
                    ? [
                          {
                              start: 1,
                              end: 4,
                          },
                          {
                              start: 3,
                              end: 6,
                          },
                      ]
                    : matchPdfSearchPageWindow(
                          text,
                          query,
                          {
                              useRegex: true,
                              matchCase: false,
                              wholeWord: false,
                          },
                          10,
                          0,
                      ).matches.map((match) => ({
                          start: match.startOffset,
                          end: match.endOffset,
                      }));
            const selected = ranges[currentOrdinal]!;
            const highlight = usePdfSearchHighlight();
            const result = highlight.highlightPage(
                layer,
                {
                    pageIndex: requirePageIndex(0),
                    pageText: text,
                    searchQuery: query,
                    searchOptions: {
                        useRegex: true,
                        matchCase: false,
                        wholeWord: false,
                    },
                    matches: ranges.map((range, index) => ({
                        ...range,
                        pageMatchIndex: index,
                        matchIndex: index,
                    })),
                },
                {
                    pageIndex: requirePageIndex(0),
                    startOffset: selected.start,
                    endOffset: selected.end,
                    pageMatchIndex: currentOrdinal,
                    matchIndex: currentOrdinal,
                },
            );
            expect(layer.textContent).toBe(text);
            expect(result.currentMatchElements.map((element) => element.textContent).join('')).toBe(expected);
            await expect.poll(() => result.currentMatchElements.map((element) => element.textContent).join('')).toBe(expected);
            const selection = document.createRange();
            selection.selectNodeContents(span);
            expect(selection.toString()).toBe(text);
            highlight.clearHighlights(layer);
            expect(layer.textContent).toBe(text);
        },
    );

    it('reconciles a literal highlight when matching workers are unavailable', async () => {
        vi.mocked(matchBrowserSearchPageWindowInWorker).mockRejectedValueOnce(new Error('Worker unavailable'));
        const layer = document.createElement('div');
        const span = document.createElement('span');
        span.textContent = 'prefix needle';
        layer.append(span);
        registerTextLayerTextMapping(layer, {
            textDivs: [span],
            textContentItemsStr: ['prefix needle'],
        });
        const highlight = usePdfSearchHighlight();
        highlight.highlightPage(
            layer,
            {
                pageIndex: requirePageIndex(0),
                pageText: '',
                searchQuery: 'needle',
                searchOptions: {
                    useRegex: false,
                    matchCase: false,
                    wholeWord: false,
                },
                matches: [
                    {
                        start: 0,
                        end: 6,
                        matchIndex: 0,
                        pageMatchIndex: 0,
                    },
                ],
            },
            {
                pageIndex: requirePageIndex(0),
                startOffset: 0,
                endOffset: 6,
                matchIndex: 0,
                pageMatchIndex: 0,
            },
        );
        await expect
            .poll(() => [...layer.querySelectorAll('.pdf-search-highlight--current')].map((element) => element.textContent).join(''))
            .toBe('needle');
        expect(layer.textContent).toBe('prefix needle');
        highlight.clearHighlights(layer);
        vi.mocked(matchBrowserSearchPageWindowInWorker).mockReset();
        vi.mocked(matchBrowserSearchPageWindowInWorker).mockImplementation(async (text, query, options, maxMatches, resultOffset) =>
            matchPdfSearchPageWindow(text, query, options, maxMatches, resultOffset),
        );
    });

    it('leaves unverified backend coordinates unpainted after regex reconciliation fails', async () => {
        vi.mocked(matchBrowserSearchPageWindowInWorker).mockRejectedValueOnce(new Error('Worker unavailable'));
        const layer = document.createElement('div');
        const span = document.createElement('span');
        span.textContent = 'prefix needle';
        layer.append(span);
        registerTextLayerTextMapping(layer, {
            textDivs: [span],
            textContentItemsStr: ['prefix needle'],
        });
        const result = usePdfSearchHighlight().highlightPage(
            layer,
            {
                pageIndex: requirePageIndex(0),
                pageText: '',
                searchQuery: 'needle',
                searchOptions: {
                    useRegex: true,
                    matchCase: false,
                    wholeWord: false,
                },
                matches: [
                    {
                        start: 0,
                        end: 6,
                        matchIndex: 0,
                        pageMatchIndex: 0,
                    },
                ],
            },
            null,
        );
        expect(result.elements).toEqual([]);
        await new Promise((resolve) => setTimeout(resolve, 0));
        expect(layer.querySelector('.pdf-search-highlight')).toBeNull();
        expect(layer.textContent).toBe('prefix needle');
    });

    it.each([1, 2])('paints authoritative regex ranges without matching the failure tail (%i snippets)', (count) => {
        const textLayer = document.createElement('div');
        const span = document.createElement('span');
        const text = 'needle '.repeat(count) + 'a'.repeat(250_000) + '!';
        span.textContent = text;
        textLayer.append(span);
        registerTextLayerTextMapping(textLayer, {
            textDivs: [span],
            textContentItemsStr: [text],
        });
        const searchOptions = {
            useRegex: true,
            matchCase: false,
            wholeWord: false,
        };
        const result = usePdfSearchHighlight().highlightPage(
            textLayer,
            {
                pageIndex: requirePageIndex(0),
                pageText: text,
                searchQuery: 'needle|a+.a+$',
                searchOptions,
                matches: [
                    {
                        start: 0,
                        end: 6,
                        matchIndex: 0,
                        pageMatchIndex: 0,
                    },
                ],
            },
            null,
        );
        expect(result.elements.map((element) => element.textContent)).toEqual(['needle']);
        expect(
            createTextLayerRangeForSearchMatch(textLayer, {
                startOffset: 0,
                endOffset: 6,
            })?.toString(),
        ).toBe('needle');
        const occurrence = createTextLayerRangeForSearchOccurrence(textLayer, {
            text: 'needle',
            searchQuery: 'needle|a+.a+$',
            searchOptions,
            pageMatchIndex: 0,
            expectedPageMatchCount: 1,
        });
        expect(occurrence).toBeNull();
        expect(textLayer.textContent).toBe(text);
    });

    it('keeps the new painted selection when an older drift reconciliation completes', async () => {
        const completion = Promise.withResolvers<undefined>();
        vi.mocked(matchBrowserSearchPageWindowInWorker).mockImplementationOnce(async (text, query, options, maxMatches, resultOffset) => {
            await completion.promise;
            return matchPdfSearchPageWindow(text, query, options, maxMatches, resultOffset);
        });
        const layer = document.createElement('div');
        const span = document.createElement('span');
        span.textContent = 'alpha beta';
        layer.append(span);
        registerTextLayerTextMapping(layer, {
            textDivs: [span],
            textContentItemsStr: ['alpha beta'],
        });
        const highlight = usePdfSearchHighlight();
        highlight.highlightPage(
            layer,
            {
                pageIndex: requirePageIndex(0),
                pageText: '',
                searchQuery: 'alpha',
                searchOptions: {
                    useRegex: true,
                    matchCase: false,
                    wholeWord: false,
                },
                matches: [
                    {
                        matchIndex: 0,
                        start: 100,
                        end: 105,
                    },
                ],
            },
            null,
        );
        highlight.highlightPage(
            layer,
            {
                pageIndex: requirePageIndex(0),
                pageText: 'alpha beta',
                searchQuery: 'beta',
                matches: [
                    {
                        matchIndex: 0,
                        start: 6,
                        end: 10,
                    },
                ],
            },
            null,
        );
        await expect.poll(() => layer.querySelector('.pdf-search-highlight')?.textContent).toBe('beta');
        completion.resolve(undefined);
        await new Promise((resolve) => setTimeout(resolve, 0));
        expect([...layer.querySelectorAll('.pdf-search-highlight')].map((element) => element.textContent)).toEqual(['beta']);
        expect(layer.textContent).toBe('alpha beta');
        highlight.clearHighlights(layer);
        expect(layer.querySelector('.pdf-search-highlight')).toBeNull();
    });

    it('preserves positioned text spans inside PDF.js marked-content wrappers', async () => {
        const textLayer = document.createElement('div');
        const markedContent = document.createElement('span');
        markedContent.className = 'markedContent';
        const prefixSpan = document.createElement('span');
        prefixSpan.textContent = 'prefix';
        const matchSpan = document.createElement('span');
        matchSpan.textContent = 'Lezgian';
        markedContent.append(prefixSpan, matchSpan);
        textLayer.append(markedContent);
        registerTextLayerTextMapping(textLayer, {
            textDivs: [prefixSpan, matchSpan],
            textContentItemsStr: ['prefix', 'Lezgian'],
        });
        const index = getCachedTextLayerIndex(textLayer);
        expect(index.runs).toHaveLength(2);
        expect(index.runs.every((run) => run.kind === 'span' && run.textNode !== null)).toBe(true);

        const highlight = usePdfSearchHighlight();
        highlight.highlightPage(
            textLayer,
            {
                pageIndex: requirePageIndex(0),
                pageText: '',
                searchQuery: 'Lezgian',
                matches: [
                    {
                        matchIndex: 0,
                        start: 6,
                        end: 13,
                    },
                ],
            },
            null,
        );

        expect(markedContent.children).toHaveLength(2);
        expect(markedContent.firstElementChild).toBe(prefixSpan);
        expect(markedContent.lastElementChild).toBe(matchSpan);
        await expect.poll(() => matchSpan.querySelector('.pdf-search-highlight')?.textContent).toBe('Lezgian');
    });

    it('uses pdf.js text mapping instead of reconstructed span text', () => {
        const textLayer = document.createElement('div');
        const span = document.createElement('span');
        span.textContent = 'mutated';
        textLayer.append(span);

        registerTextLayerTextMapping(textLayer, {
            textDivs: [span],
            textContentItemsStr: ['canonical'],
        });

        const index = getCachedTextLayerIndex(textLayer);

        expect(index.text).toBe('canonical');
        expect(index.runs[0]).toMatchObject({
            kind: 'span',
            startOffset: 0,
            endOffset: 9,
        });

        clearTextLayerTextMapping(textLayer);
    });

    it('keeps text-layer line breaks in the search offset domain', () => {
        const textLayer = document.createElement('div');
        const first = document.createElement('span');
        const second = document.createElement('span');
        first.textContent = 'first';
        second.textContent = 'second';
        textLayer.append(first, document.createElement('br'), second);

        registerTextLayerTextMapping(textLayer, {
            textDivs: [first, second],
            textContentItemsStr: ['first', 'second'],
        });

        const index = getCachedTextLayerIndex(textLayer);

        expect(index.text).toBe('first\nsecond');
        expect(
            index.runs.map((run) => ({
                kind: run.kind,
                startOffset: run.startOffset,
                endOffset: run.endOffset,
            })),
        ).toEqual([
            {
                kind: 'span',
                startOffset: 0,
                endOffset: 5,
            },
            {
                kind: 'br',
                startOffset: 5,
                endOffset: 6,
            },
            {
                kind: 'span',
                startOffset: 6,
                endOffset: 12,
            },
        ]);

        clearTextLayerTextMapping(textLayer);
    });

    it('paints highlights as pdf.js-style inline spans inside mapped text divs', () => {
        const span = document.createElement('span');
        span.textContent = 'stale';
        const textNode = document.createTextNode('canonical');
        span.replaceChildren(textNode);

        const elements = highlightTextRunInPdfjsStyle(
            {
                kind: 'span',
                span,
                textNode,
                text: 'canonical',
                startOffset: 0,
                endOffset: 9,
            },
            [
                {
                    start: 0,
                    end: 5,
                    isCurrent: true,
                },
            ],
            'pdf-search-highlight',
            'pdf-search-highlight--current',
        );

        expect(elements).toHaveLength(1);
        expect(elements[0]?.tagName).toBe('SPAN');
        expect(elements[0]?.className).toBe('pdf-search-highlight appended pdf-search-highlight--current');
        expect(span.querySelector('mark')).toBeNull();
        expect(span.textContent).toBe('canonical');
    });

    it('rebuilds a root text span after nested highlight spans were inserted', () => {
        const textLayer = document.createElement('div');
        const span = document.createElement('span');
        span.textContent = 'prefix needle suffix';
        textLayer.append(span);
        registerTextLayerTextMapping(textLayer, {
            textDivs: [span],
            textContentItemsStr: ['prefix needle suffix'],
        });

        const initialIndex = getCachedTextLayerIndex(textLayer);
        const initialRun = initialIndex.runs[0];
        if (!initialRun || initialRun.kind !== 'span') {
            throw new Error('Expected the fixture text span to produce a span run');
        }
        highlightTextRunInPdfjsStyle(
            initialRun,
            [
                {
                    start: 7,
                    end: 13,
                    isCurrent: true,
                },
            ],
            'pdf-search-highlight',
            'pdf-search-highlight--current',
        );

        const rebuiltIndex = getCachedTextLayerIndex(textLayer);
        expect(rebuiltIndex.text).toBe('prefix needle suffix');
        const range = createTextLayerRangeForSearchMatch(textLayer, {
            startOffset: 7,
            endOffset: 13,
        });
        expect(range?.toString()).toBe('needle');

        clearTextLayerTextMapping(textLayer);
    });

    it.each(['اللغة العربية', 'fragmented words'])('highlights and navigates whole and fragmented occurrences for %s', async (text) => {
        const textLayer = document.createElement('div');
        const items = [text, '\n', ...Array.from(text)];
        const pageText = items.join('');
        const spans = items.map((character) => {
            const span = document.createElement('span');
            span.textContent = character;
            textLayer.append(span);
            return span;
        });
        registerTextLayerTextMapping(textLayer, {
            textDivs: spans,
            textContentItemsStr: items,
        });
        const pageMatches: IPdfPageMatches = {
            pageIndex: requirePageIndex(0),
            pageText,
            searchQuery: text,
            matches: [
                {
                    matchIndex: 0,
                    start: 0,
                    end: text.length,
                },
                {
                    matchIndex: 1,
                    start: text.length + 1,
                    end: pageText.length,
                },
            ],
        };
        const result = usePdfSearchHighlight().highlightPage(textLayer, pageMatches, {
            pageIndex: requirePageIndex(0),
            pageMatchIndex: 1,
            matchIndex: 1,
            startOffset: text.length + 1,
            endOffset: pageText.length,
        });
        await expect.poll(() => result.currentMatchElements.map((element) => element.textContent).join('')).toBe(text);
        expect(
            createTextLayerRangeForSearchOccurrence(textLayer, {
                text,
                searchQuery: text,
                pageMatchIndex: 1,
                expectedPageMatchCount: 2,
            })?.toString(),
        ).toBe(text);
        expect(textLayer.textContent).toBe(pageText);
    });

    it('highlights and navigates a folded word whose trailing accent is its own span', async () => {
        const textLayer = document.createElement('div');
        const items = ['ἀγορα', '\u0301', ' στοά'];
        const spans = items.map((text) => {
            const span = document.createElement('span');
            span.textContent = text;
            textLayer.append(span);
            return span;
        });
        registerTextLayerTextMapping(textLayer, {
            textDivs: spans,
            textContentItemsStr: items,
        });
        const pageText = assembleSearchablePageText(items.map((text) => ({text}))).text;
        const [match] = findPdfSearchMatches(pageText, 'αγορα', {wholeWord: true});
        expect(match).toEqual({
            startOffset: 0,
            endOffset: 6,
        });
        const result = usePdfSearchHighlight().highlightPage(
            textLayer,
            {
                pageIndex: requirePageIndex(0),
                pageText,
                searchQuery: 'αγορα',
                searchOptions: {
                    matchCase: false,
                    wholeWord: true,
                    useRegex: false,
                },
                matches: [
                    {
                        matchIndex: 0,
                        start: 0,
                        end: 6,
                    },
                ],
            },
            {
                pageIndex: requirePageIndex(0),
                pageMatchIndex: 0,
                matchIndex: 0,
                startOffset: 0,
                endOffset: 6,
            },
        );
        await expect.poll(() => result.currentMatchElements.map((element) => element.textContent).join('')).toBe('ἀγορα\u0301');
        expect(createTextLayerRangeForSearchMatch(textLayer, match!)?.toString()).toBe('ἀγορα\u0301');
        expect(
            createTextLayerRangeForSearchOccurrence(textLayer, {
                text: 'ἀγορά',
                searchQuery: 'αγορα',
                searchOptions: {
                    matchCase: false,
                    wholeWord: true,
                    useRegex: false,
                },
                pageMatchIndex: 0,
                expectedPageMatchCount: 1,
            })?.toString(),
        ).toBe('ἀγορα\u0301');
        clearTextLayerTextMapping(textLayer);
    });

    it('maps normalized ligature occurrences to their source glyphs and page ordinal', () => {
        const textLayer = document.createElement('div');
        const span = document.createElement('span');
        span.textContent = 'office oﬃce office oﬃce';
        textLayer.append(span);
        const matches = findPdfSearchMatches(span.textContent, 'office');
        expect(matches).toHaveLength(4);
        for (const [pageMatchIndex, match] of matches.entries()) {
            const range = createTextLayerRangeForSearchOccurrence(textLayer, {
                text: 'oﬃce',
                searchQuery: 'office',
                pageMatchIndex,
                expectedPageMatchCount: matches.length,
            });
            expect(range?.toString()).toBe(span.textContent.slice(match.startOffset, match.endOffset));
            expect(range?.startOffset).toBe(match.startOffset);
            expect(range?.endOffset).toBe(match.endOffset);
        }
        expect(
            createTextLayerRangeForSearchOccurrence(textLayer, {
                text: 'oﬃce',
                searchQuery: 'office',
                pageMatchIndex: 1,
                expectedPageMatchCount: 3,
            }),
        ).toBeNull();
        for (const query of ['office', 'oﬃce']) {
            expect(
                createTextLayerRangeForSearchOccurrence(textLayer, {
                    text: query,
                    searchQuery: query,
                    pageMatchIndex: 3,
                    expectedPageMatchCount: 4,
                })?.toString(),
            ).toBe('oﬃce');
        }
    });

    it('preserves word-separated occurrences when contiguous text contains fewer matches', () => {
        const textLayer = document.createElement('div');
        const words = ['foo ', 'bar', 'foo'];
        const spans = words.map((text) => {
            const span = document.createElement('span');
            span.textContent = text;
            textLayer.append(span);
            return span;
        });
        registerTextLayerTextMapping(textLayer, {
            textDivs: spans,
            textContentItemsStr: words,
        });
        const pageMatches: IPdfPageMatches = {
            pageIndex: requirePageIndex(0),
            pageText: 'foo bar foo',
            searchQuery: 'foo',
            searchOptions: {wholeWord: true},
            matches: [
                {
                    matchIndex: 0,
                    start: 0,
                    end: 3,
                },
                {
                    matchIndex: 1,
                    start: 8,
                    end: 11,
                },
            ],
        };
        const result = usePdfSearchHighlight().highlightPage(textLayer, pageMatches, null);
        expect(result.elements.map((element) => element.textContent)).toEqual(['foo', 'foo']);
        expect(
            createTextLayerRangeForSearchOccurrence(textLayer, {
                text: 'foo',
                searchOptions: {wholeWord: true},
                pageMatchIndex: 1,
                expectedPageMatchCount: 2,
            })?.toString(),
        ).toBe('foo');
    });

    it('keeps real spaces between unmirrored glyphs and line breaks after mirrored ones', () => {
        // Unmirrored glyphs with geometry: a genuine word space stays, in any script.
        const upright = (text: string, x: number, dir: string) => ({
            text,
            dir,
            transform: [10, 0, 0, 10, x, 0],
            width: 6,
        });
        expect(restorePdfjsRtlItemTexts([upright('َل', 0, 'rtl'), upright(' ', 6, 'ltr'), upright('َس', 9, 'rtl')]).join('')).toBe('لَ سَ');
        expect(restorePdfjsRtlItemTexts([upright('á', 0, 'ltr'), upright(' ', 6, 'ltr'), upright('b́', 9, 'ltr')]).join('')).toBe('á b́');
        // A line break after a mirrored pointed glyph is a line break, not a mark's advance.
        expect(
            restorePdfjsRtlItemTexts([
                {
                    text: 'ַה',
                    dir: 'rtl',
                    mirrored: true,
                },
                {
                    text: '\n',
                    dir: 'ltr',
                },
                {
                    text: 'ק',
                    dir: 'rtl',
                    mirrored: true,
                },
            ]).join(''),
        ).toBe('הַ\nק');
    });

    it('highlights right-to-left OCR words whose glyphs PDF.js reverses and splits', async () => {
        // PDF.js items of tests/fixtures/browser/rtl-ocr/saved-rtl-ocr.pdf: EVB
        // OCR draws logical-order glyphs mirrored, one per item.
        const renderLayer = (items: readonly string[], scaleX: string) => {
            const textLayer = document.createElement('div');
            const spans = items.map((text) => {
                const span = document.createElement('span');
                span.textContent = text;
                span.dir = text === ' ' ? 'ltr' : 'rtl';
                span.style.setProperty('--scale-x', text === ' ' ? '-1' : scaleX);
                textLayer.append(span);
                return span;
            });
            registerTextLayerTextMapping(textLayer, {
                textDivs: spans,
                textContentItemsStr: [...items],
            });
            return textLayer;
        };
        const paintedText = async (textLayer: HTMLElement, searchQuery: string, expected: string) => {
            usePdfSearchHighlight().highlightPage(
                textLayer,
                {
                    pageIndex: requirePageIndex(0),
                    pageText: '',
                    searchQuery,
                    matches: [
                        {
                            matchIndex: 0,
                            start: 13,
                            end: 18,
                        },
                    ],
                },
                null,
            );
            await expect
                .poll(() => [...textLayer.querySelectorAll('.pdf-search-highlight')].map((element) => element.textContent).join(''))
                .toBe(expected);
            expect(
                createTextLayerRangeForSearchOccurrence(textLayer, {
                    text: searchQuery,
                    pageMatchIndex: 0,
                })?.toString(),
            ).toBe(expected);
        };
        const arabic = [...'السلام', ' ', ...'عليكم', 'ا ', ...'للغة'];
        const hebrew = ['\u05B7\u05D4', ' ', '\u05B0\u05E7', ' ', '\u05B0\u05D3', ' ', '\u05B8\u05E9', ' ', '\u05D4'];

        await paintedText(renderLayer(arabic, '-0.38'), 'اللغة', 'ا للغة');
        await paintedText(renderLayer(hebrew, '-0.4'), 'הַקְדְשָה', hebrew.join(''));
        // A visual-order writer draws unmirrored glyphs, and PDF.js's reversal
        // is right for them: their text is read as PDF.js gives it.
        expect(
            createTextLayerRangeForSearchOccurrence(renderLayer(arabic, '0.38'), {
                text: 'اللغة',
                pageMatchIndex: 0,
            }),
        ).toBeNull();
    });

    it('marks multi-div highlights with pdf.js begin and end segment classes', () => {
        const first = document.createElement('span');
        const second = document.createElement('span');
        const firstTextNode = document.createTextNode('alpha');
        const secondTextNode = document.createTextNode('beta');
        first.append(firstTextNode);
        second.append(secondTextNode);
        const match = {
            start: 2,
            end: 8,
            isCurrent: false,
        };

        const firstHighlights = highlightTextRunInPdfjsStyle(
            {
                kind: 'span',
                span: first,
                textNode: firstTextNode,
                text: 'alpha',
                startOffset: 0,
                endOffset: 5,
            },
            [match],
            'pdf-search-highlight',
            'pdf-search-highlight--current',
        );
        const secondHighlights = highlightTextRunInPdfjsStyle(
            {
                kind: 'span',
                span: second,
                textNode: secondTextNode,
                text: 'beta',
                startOffset: 5,
                endOffset: 9,
            },
            [match],
            'pdf-search-highlight',
            'pdf-search-highlight--current',
        );

        expect(firstHighlights[0]?.className).toBe('pdf-search-highlight appended begin');
        expect(secondHighlights[0]?.className).toBe('pdf-search-highlight appended end');
    });
});

it('#1608 retains the cause of a failed search highlight pass', async () => {
    const retained: string[] = [];
    setBrowserLogSink((entry) => {
        if (entry.level === 'warn' || entry.level === 'error') {
            retained.push(JSON.stringify(entry));
        }
    });
    const reconcile = vi.spyOn(visualMatchEngine, 'reconcileVisualMatches').mockRejectedValue(new Error('Search text worker unavailable'));
    const layer = document.createElement('div');
    layer.innerHTML = '<span>unrelated rendered text</span>';
    try {
        usePdfSearchHighlight().highlightPage(
            layer,
            {
                pageIndex: requirePageIndex(0),
                pageText: '',
                searchQuery: 'needle',
                matches: [{matchIndex: 0, start: 100, end: 106}],
            },
            null,
        );
        await Promise.resolve();
        await Promise.resolve();
        expect(retained.join(' ')).toContain('Search text worker unavailable');
    } finally {
        reconcile.mockRestore();
        setBrowserLogSink(() => {});
    }
});
