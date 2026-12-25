import { describe, expect, it, vi } from 'vitest';
import { readFileSync } from 'fs';
import * as contractsSearch from '@contracts/search';
import * as pdfSearchCore from '@pdf-core';
import { foldSearchMarks, searchMarkFolds, SearchTextBudgetError } from '@pdf-core/pdfSearchAlgorithms';
import { matchPdfSearchPageWindow } from '@pdf-core/matchPdfSearchPageWindow';

const {
    buildPdfSearchExcerpt,
    assembleSearchablePageText,
    collapseRepeatedPdfSearchPageText,
    collectSearchMatchWords,
    findPdfSearchMatches,
    iteratePdfSearchMatches,
    SearchRegexLimitError,
    validateSearchQuery,
} = pdfSearchCore;

describe('contracts search compatibility exports', () => {
    it('owns the shared limits and strictly decodes the search wire shape', () => {
        expect(contractsSearch.SEARCH_RESULT_LIMIT).toBe(500);
        expect(contractsSearch.SEARCH_EXCERPT_CONTEXT_CHARS).toBe(56);
        const response = {
            results: [
                {
                    pageNumber: 1,
                    pageMatchIndex: 0,
                    matchIndex: 0,
                    startOffset: 2,
                    endOffset: 5,
                    excerpt: {
                        prefix: false,
                        suffix: false,
                        before: 'a ',
                        match: 'foo',
                        after: ' b',
                    },
                },
            ],
            truncated: false,
        };

        expect(contractsSearch.SEARCH_WIRE_CODEC.decodeResponse(response)).toEqual(response);
        expect(
            contractsSearch.SEARCH_WIRE_CODEC.decodeResponse({
                ...response,
                ignored: true,
                results: [
                    {
                        ...response.results[0],
                        ignored: true,
                        excerpt: {
                            ...response.results[0]!.excerpt,
                            ignored: true,
                        },
                        words: [
                            {
                                text: 'foo',
                                x: 1,
                                y: 2,
                                width: 3,
                                height: 4,
                                ignored: true,
                            },
                        ],
                    },
                ],
            }),
        ).toEqual({
            ...response,
            results: [
                {
                    ...response.results[0],
                    words: [
                        {
                            text: 'foo',
                            x: 1,
                            y: 2,
                            width: 3,
                            height: 4,
                            ignored: true,
                        },
                    ],
                },
            ],
        });
        expect(
            contractsSearch.SEARCH_WIRE_CODEC.decodeResult({
                ...response.results[0],
                startOffset: Number.NaN,
            }),
        ).toBeNull();
        expect(
            contractsSearch.SEARCH_WIRE_CODEC.decodeResponse(
                {
                    ...response,
                    results: [
                        {
                            ...response.results[0],
                            pageNumber: 2,
                        },
                    ],
                },
                1,
            ),
        ).toBeNull();
    });
});

describe('collapseRepeatedPdfSearchPageText', () => {
    it('collapses OCR overlay stacks with more than four copies', () => {
        const pageText = 'В. 0. Гиргас АРАВСКО-РУССКИЙ СЛОВАРЬ К ВОТАНО и ХАДИСАМ\n';

        expect(collapseRepeatedPdfSearchPageText(pageText.repeat(6))).toBe(pageText);
    });

    it('keeps short repeated phrases because they can be real page content', () => {
        expect(collapseRepeatedPdfSearchPageText('ha '.repeat(4))).toBe('ha '.repeat(4));
    });
});

// The PDF.js text items of one line of a generated #937 fixture: forty words
// of nine `a`s in Courier, split by PDF.js where its spacing changed.
const RECORDED_PDFJS_LINE_ITEMS = [
    'aaaaaaaaa',
    ' ',
    Array(6).fill('aaaaaaaaa').join(' '),
    ' ',
    ...Array.from({ length: 21 }, () => ['aaaaaaaaa', ' ']).flat(),
    Array(12).fill('aaaaaaaaa').join(' '),
];

describe('assembleSearchablePageText', () => {
    it('joins adjacent PDF.js items with stable separators and line breaks', () => {
        const assembled = assembleSearchablePageText([
            { text: 'hello' },
            {
                text: 'world',
                separatorAfter: 'line',
            },
            { text: 'again' },
        ]);
        expect(assembled).toMatchObject({
            text: 'hello world\nagain',
            itemOffsets: [
                {
                    itemIndex: 0,
                    startOffset: 0,
                    endOffset: 5,
                },
                {
                    itemIndex: 1,
                    startOffset: 5,
                    endOffset: 12,
                },
                {
                    itemIndex: 2,
                    startOffset: 12,
                    endOffset: 17,
                },
            ],
        });
        expect(assembled.sourceOffsets).toHaveLength(17);
    });

    it('assembles a page of 400 long lines without exhausting the stack', () => {
        const items = Array.from({ length: 400 }, () =>
            RECORDED_PDFJS_LINE_ITEMS.map((text, index) => ({
                text,
                separatorAfter: index === RECORDED_PDFJS_LINE_ITEMS.length - 1 ? ('line' as const) : ('none' as const),
            })),
        ).flat();

        const assembled = assembleSearchablePageText(items);

        expect(assembled.sourceOffsets).toHaveLength(assembled.text.length);
    });

    it('keeps identical lines at different heights as separate text', () => {
        const items = Array.from({ length: 400 }, (_line, line) =>
            RECORDED_PDFJS_LINE_ITEMS.map((text, index) => ({
                text,
                separatorAfter: index === RECORDED_PDFJS_LINE_ITEMS.length - 1 ? ('line' as const) : ('none' as const),
                origin: {
                    x: 10 + index * 5,
                    y: 3180 - line * 20,
                },
            })),
        ).flat();

        expect(findPdfSearchMatches(assembleSearchablePageText(items).text, 'aaaaaaaaa')).toHaveLength(400 * 40);
    });

    it('preserves source Unicode offsets while joining line hyphenation', () => {
        expect(
            assembleSearchablePageText([
                {
                    text: 'Cafe\u0301 ex-',
                    separatorAfter: 'line',
                },
                { text: '\uFB01le' },
            ]).text,
        ).toBe('Cafe\u0301 ex\uFB01le');
    });
});

describe('findPdfSearchMatches', () => {
    it('maps normalized matches back to source UTF-16 offsets', () => {
        expect(findPdfSearchMatches('Cafe\u0301 and \uFB01le', 'café')).toEqual([
            {
                startOffset: 0,
                endOffset: 5,
            },
        ]);
        expect(findPdfSearchMatches('Cafe\u0301 and \uFB01le', 'file')).toEqual([
            {
                startOffset: 10,
                endOffset: 13,
            },
        ]);
        expect(findPdfSearchMatches('Baptiſtæ venerit feſtum', 'festum')).toEqual([
            {
                startOffset: 17,
                endOffset: 23,
            },
        ]);
    });

    it('preserves source offsets in unchanged Hangul clusters and reordered leading marks', () => {
        expect(findPdfSearchMatches('X각ᆨ', 'ᆨ')).toEqual([{ startOffset: 2, endOffset: 3 }]);
        expect(findPdfSearchMatches('\u0315\u0300a', '\u0300')).toEqual([{ startOffset: 0, endOffset: 2 }]);
    });

    describe('cumulative 8 MiB normalization limit', () => {
        // Four-byte variation selectors keep the group compact in code points.
        // Folding ﬃ into ffi changes its UTF-16 length, so the offset mapper
        // can detect the change without comparing the contents of a huge group.
        const largeGroup = `\uFB03${'\u{E0100}'.repeat((8 * 1024 * 1024 - 4) / 4)}`;
        const options = { useRegex: true, matchCase: true };

        it('accepts exactly 8 MiB across two NFC groups', () => {
            // The ASCII starter and folded ligature use four UTF-8 bytes.
            const text = `a${largeGroup}`;

            const now = vi.spyOn(Date, 'now').mockReturnValue(1_000);
            try {
                expect(findPdfSearchMatches(text, 'ffi', options)).toEqual([{ startOffset: 1, endOffset: text.length }]);
            } finally {
                now.mockRestore();
            }
        });

        it('rejects 8 MiB plus one byte across two NFC groups', () => {
            // The two-byte starter pushes the total over the limit.
            expect(() => findPdfSearchMatches(`é${largeGroup}`, 'ffi', options)).toThrow(SearchTextBudgetError);
        });
    });

    it('ignores zero-width regex matches without looping forever', () => {
        expect(findPdfSearchMatches('aaa', /(?=a)/gu)).toEqual([]);
    });

    it.each([
        ['ab', /b|(?:)/gu],
        ['\uFFFFb', /b|(?:)/gu],
        ['😀', /\uDE00|(?:)/g],
    ])('finds the next nonempty regex match in %j', (text, matcher) => {
        expect(findPdfSearchMatches(text, matcher)).toEqual([{ startOffset: 1, endOffset: 2 }]);
    });

    it.each([0, 1])('stops before the first regex hit at a %i ms deadline', (regexBudgetMs) => {
        const now = vi
            .spyOn(Date, 'now')
            .mockReturnValue(1_000 + regexBudgetMs)
            .mockReturnValueOnce(1_000);
        try {
            const matches = iteratePdfSearchMatches('a', /a/u, { useRegex: true, regexBudgetMs });
            expect(() => matches.next()).toThrow(SearchRegexLimitError);
        } finally {
            now.mockRestore();
        }
    });

    it('honors case sensitivity and literal escaping', () => {
        expect(findPdfSearchMatches('Foo foo f.o', 'foo')).toEqual([
            {
                startOffset: 0,
                endOffset: 3,
            },
            {
                startOffset: 4,
                endOffset: 7,
            },
        ]);
        expect(findPdfSearchMatches('Foo foo f.o', 'foo', { matchCase: true })).toEqual([
            {
                startOffset: 4,
                endOffset: 7,
            },
        ]);
        expect(findPdfSearchMatches('fao f.o foo', 'f.o')).toEqual([
            {
                startOffset: 4,
                endOffset: 7,
            },
        ]);
    });

    it.each(['[a-\\P{Ll}]', '[\\P{Ll}-a]', '[\\b]', '(a+)+$', '\\P{Ll', '\\P{Unknown_Property}'])(
        'rejects invalid or unsafe Unicode complement syntax %s',
        (pattern) => {
            expect(() =>
                pdfSearchCore.assertSafePdfSearchRegex(pattern, {
                    matchCase: false,
                    wholeWord: false,
                }),
            ).toThrow();
        },
    );

    it('skips empty Unicode matches without revisiting an astral character', () => {
        expect(findPdfSearchMatches('😀', '(?:)', { useRegex: true })).toEqual([]);
        expect(
            findPdfSearchMatches('😀😀a', 'a|(?:)', {
                useRegex: true,
                matchCase: true,
            }),
        ).toEqual([
            {
                startOffset: 4,
                endOffset: 5,
            },
        ]);
    });

    it('uses Unicode-aware whole-word boundaries', () => {
        expect(findPdfSearchMatches('cat bobcat кот cat_1 кот!', 'кот', { wholeWord: true })).toEqual([
            {
                startOffset: 11,
                endOffset: 14,
            },
            {
                startOffset: 21,
                endOffset: 24,
            },
        ]);
        expect(findPdfSearchMatches('cat bobcat cat!', 'cat', { wholeWord: true })).toEqual([
            {
                startOffset: 0,
                endOffset: 3,
            },
            {
                startOffset: 11,
                endOffset: 14,
            },
        ]);
    });
});

describe('validateSearchQuery', () => {
    it.each([
        { mode: 'regex', useRegex: true, maxUnits: 512 },
        { mode: 'literal', useRegex: false, maxUnits: 2_048 },
    ])('enforces the $maxUnits UTF-16 unit limit for $mode queries', ({ useRegex, maxUnits }) => {
        const query = '😀'.repeat(maxUnits / 2);

        expect(() => validateSearchQuery(query, { useRegex })).not.toThrow();
        expect(() => validateSearchQuery(`${query}a`, { useRegex })).toThrow(/maximum length/);
    });
});

describe('matchPdfSearchPageWindow', () => {
    const text = 'a a a a a a a';

    it('counts one lookahead match after a full window at a numeric offset', () => {
        const window = matchPdfSearchPageWindow(text, 'a', {}, 3, 1);

        expect(window.matches.map(({ pageMatchIndex, startOffset, endOffset }) => [pageMatchIndex, startOffset, endOffset])).toEqual([
            [1, 2, 3],
            [2, 4, 5],
            [3, 6, 7],
        ]);
        expect(window.truncated).toBe(true);
        expect(window.matchCount).toBe(5);
    });

    it('returns the last three matches in page order after wrapping', () => {
        const window = matchPdfSearchPageWindow(text, 'a', {}, 3, 'last');

        expect(window.matches.map(({ pageMatchIndex, startOffset, endOffset }) => [pageMatchIndex, startOffset, endOffset])).toEqual([
            [4, 8, 9],
            [5, 10, 11],
            [6, 12, 13],
        ]);
        expect(window.truncated).toBe(false);
        expect(window.matchCount).toBe(7);
    });
});

describe('buildPdfSearchExcerpt', () => {
    it('reports a prefix only when the start rounded to a code point leaves text before it', () => {
        // One unit of context lands inside the leading emoji; keeping it whole reaches the text start.
        expect(buildPdfSearchExcerpt('😀x😀', 2, 3, 1)).toEqual({
            prefix: false,
            suffix: true,
            before: '😀',
            match: 'x',
            after: '',
        });
        expect(buildPdfSearchExcerpt('a😀x😀', 3, 4, 1)).toEqual({
            prefix: true,
            suffix: true,
            before: '😀',
            match: 'x',
            after: '',
        });
    });
});

describe('foldSearchMarks', () => {
    const allFolds = searchMarkFolds('');

    it('folds marks and composes the rest once text leaves ASCII', () => {
        expect(foldSearchMarks('λόγος', allFolds)).toBe('λογος');
        expect(foldSearchMarks('plain בָּרָא text', allFolds)).toBe('plain ברא text');
        expect(foldSearchMarks('Cafe\u0301', allFolds)).toBe('Caf\u00e9');
        expect(foldSearchMarks('λόγος', searchMarkFolds('λόγος'))).toBe('λόγος');
    });
});

interface ISearchConformanceExpectedMatch {
    startOffset: number;
    endOffset: number;
    excerpt: ReturnType<typeof buildPdfSearchExcerpt>;
}

interface ISearchConformanceCase {
    id: string;
    text: string;
    query: string;
    options?: {
        matchCase?: boolean;
        wholeWord?: boolean;
        useRegex?: boolean;
    };
    contextChars: number;
    expectedMatches: ISearchConformanceExpectedMatch[];
}

interface ISearchConformanceGeometryCase {
    pageWidth: number;
    pageHeight: number;
    words: Array<{
        text: string;
        x: number;
        y: number;
        width: number;
        height: number;
    }>;
    range: {
        startOffset: number;
        endOffset: number;
    };
    expectedWords: Array<{
        text: string;
        x: number;
        y: number;
        width: number;
        height: number;
    }>;
}

interface ISearchConformanceCorpus {
    spec: { offsetEncoding: string };
    cases: ISearchConformanceCase[];
    geometryCase: ISearchConformanceGeometryCase;
}

const searchConformanceCorpus = JSON.parse(
    readFileSync(new URL('../../../packages/contracts/searchConformanceCorpus.json', import.meta.url), 'utf8'),
) as ISearchConformanceCorpus;

describe('search conformance corpus', () => {
    it.each(searchConformanceCorpus.cases)('matches corpus case $id', (fixture) => {
        const matches = findPdfSearchMatches(fixture.text, fixture.query, fixture.options);

        expect(matches).toEqual(
            fixture.expectedMatches.map((match) => ({
                startOffset: match.startOffset,
                endOffset: match.endOffset,
            })),
        );
        expect(
            matches.map((match) => buildPdfSearchExcerpt(fixture.text, match.startOffset, match.endOffset, fixture.contextChars)),
        ).toEqual(fixture.expectedMatches.map((match) => match.excerpt));
    });

    it('attaches OCR geometry from the same UTF-16 match range', () => {
        const fixture = searchConformanceCorpus.geometryCase;

        expect(
            collectSearchMatchWords(
                {
                    words: fixture.words,
                    pageWidth: fixture.pageWidth,
                    pageHeight: fixture.pageHeight,
                },
                fixture.range.startOffset,
                fixture.range.endOffset,
            ),
        ).toEqual(fixture.expectedWords);
    });

    it.each([
        { offsets: 'explicit', endOffsets: [1, 2] },
        { offsets: 'inferred', endOffsets: [undefined, undefined] },
    ])('excludes the preceding glyph with $offsets end offsets', ({ endOffsets }) => {
        const leftGlyph = { text: 'a', x: 0, y: 0, width: 7, height: 10 };
        const rightGlyph = { text: 'b', x: 7, y: 0, width: 23, height: 10 };
        const page = {
            text: 'ab',
            pageWidth: 100,
            pageHeight: 100,
            words: [
                {
                    text: 'ab',
                    x: 0,
                    y: 0,
                    width: 30,
                    height: 10,
                    chars: [
                        { ...leftGlyph, startOffset: 0, endOffset: endOffsets[0] },
                        { ...rightGlyph, startOffset: 1, endOffset: endOffsets[1] },
                    ],
                },
            ],
        };

        expect(collectSearchMatchWords(page, 1, 2)).toEqual([rightGlyph]);
    });

    it('preserves normalized offsets, fallback cursors, and glyph cropping across out-of-order queries', async () => {
        const { createSearchPageWordIndex, collectSearchMatchWordsFromIndex } = await import('@pdf-core/collectSearchMatchWords');
        const words = [
            {
                text: 'Alpha',
                x: 10,
                y: 10,
                width: 50,
                height: 12,
                chars: [
                    {
                        text: 'A',
                        x: 10,
                        y: 10,
                        width: 10,
                        height: 12,
                        startOffset: 0,
                        endOffset: 1,
                    },
                    {
                        text: 'lpha',
                        x: 20,
                        y: 10,
                        width: 40,
                        height: 12,
                        startOffset: 1,
                        endOffset: 5,
                    },
                ],
            },
            {
                // Missing from page.text: falls back to fallbackCursor (6) even though logicalTextCursor is past 10.
                text: 'Ghost',
                x: 70,
                y: 10,
                width: 50,
                height: 12,
            },
            {
                text: 'Omega',
                x: 130,
                y: 10,
                width: 50,
                height: 12,
            },
        ];
        const page = {
            text: 'prefix Alpha   Omega',
            words,
            pageWidth: 400,
            pageHeight: 200,
        };
        const index = createSearchPageWordIndex(page);
        expect(index).not.toBeNull();

        // Query late hit first, then earlier fallback hit, then glyph-cropped hit.
        const omega = collectSearchMatchWordsFromIndex(index!, 15, 20);
        expect(omega).toEqual([
            {
                text: 'Omega',
                x: 130,
                y: 10,
                width: 50,
                height: 12,
            },
        ]);
        const ghost = collectSearchMatchWordsFromIndex(index!, 6, 11);
        expect(ghost).toEqual([
            {
                text: 'Alph',
                x: 10,
                y: 10,
                width: 50,
                height: 12,
            },
            {
                text: 'Ghost',
                x: 70,
                y: 10,
                width: 50,
                height: 12,
            },
        ]);
        const alphaGlyph = collectSearchMatchWordsFromIndex(index!, 7, 8);
        expect(alphaGlyph).toEqual([
            {
                text: 'A',
                x: 10,
                y: 10,
                width: 10,
                height: 12,
            },
            {
                text: 'h',
                x: 80,
                y: 10,
                width: 10,
                height: 12,
            },
        ]);
        const alphaTailGlyph = collectSearchMatchWordsFromIndex(index!, 11, 12);
        expect(alphaTailGlyph).toEqual([
            {
                text: 'a',
                x: 20,
                y: 10,
                width: 40,
                height: 12,
            },
        ]);
    });
});
