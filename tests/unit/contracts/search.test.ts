import {describe, expect, it} from 'vitest';
import {readFileSync} from 'fs';
import * as contractsSearch from '@contracts/search';
import * as pdfSearchCore from '@pdf-core';
import {SEARCH_PLATFORM_FEATURE} from '@contracts/searchPlatformFeature';
import {foldSearchMarks, searchMarkFolds} from '@pdf-core/pdfSearchAlgorithms';

const {
    buildPdfSearchExcerpt,
    assembleSearchablePageText,
    assembleSearchablePageTextItems,
    collapseRepeatedPdfSearchPageText,
    collectSearchMatchWords,
    findPdfSearchMatches,
    iteratePdfSearchMatches,
    normalizeSearchablePageText,
    SearchRegexLimitError,
} = pdfSearchCore;

describe('contracts search compatibility exports', () => {
    it('defines all eight search option combinations exactly once', () => {
        const optionKeys = contractsSearch.SEARCH_OPTION_SEMANTICS.map(
            (options) => `${Number(options.matchCase)}${Number(options.wholeWord)}${Number(options.useRegex)}`,
        );

        expect(optionKeys).toHaveLength(8);
        expect(new Set(optionKeys).size).toBe(8);
    });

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

    it('preserves incomplete coverage separately from the match limit', () => {
        const coverage = {
            pageCount: 3,
            pagesScanned: 2,
            pagesWritten: 1,
            truncated: true,
            missingTextPageSample: [],
        };
        const response = {
            results: [],
            truncated: false,
            coverage,
        };
        expect(contractsSearch.SEARCH_WIRE_CODEC.decodeResponse(response)).toEqual(response);
        const progress = {
            requestId: 'coverage-test',
            processed: 1,
            total: 3,
            status: 'success',
            coverage,
        };
        expect(contractsSearch.SEARCH_WIRE_CODEC.decodeProgress(progress)).toEqual(progress);
        expect(
            contractsSearch.SEARCH_WIRE_CODEC.decodeResponse({
                ...response,
                coverage: {
                    ...coverage,
                    pagesWritten: 4,
                },
            }),
        ).toBeNull();
        const completeCoverage = {
            ...coverage,
            pagesScanned: coverage.pageCount,
        };
        expect(
            contractsSearch.SEARCH_WIRE_CODEC.decodeResponse({
                ...response,
                coverage: completeCoverage,
            }),
        ).toBeNull();
        expect(
            contractsSearch.SEARCH_WIRE_CODEC.decodeProgress({
                ...progress,
                coverage: completeCoverage,
            }),
        ).toBeNull();
        expect(
            contractsSearch.SEARCH_WIRE_CODEC.decodeResponse({
                ...response,
                coverage: {
                    ...completeCoverage,
                    truncated: false,
                },
            }),
        ).not.toBeNull();
        // Native input can end before pageCount without breaching its budget.
        expect(
            contractsSearch.SEARCH_WIRE_CODEC.decodeResponse({
                ...response,
                coverage: {
                    ...coverage,
                    truncated: false,
                },
            }),
        ).not.toBeNull();
    });

    it('keeps boundary helpers and moved ownership explicit', () => {
        const options = {
            matchCase: false,
            wholeWord: true,
            useRegex: false,
        };

        expect(() => pdfSearchCore.assertSafePdfSearchRegex('(a+)+$', options)).toThrow('pattern is too complex');
        expect(() =>
            pdfSearchCore.validateSearchQuery('x'.repeat(513), {
                matchCase: false,
                wholeWord: false,
                useRegex: true,
            }),
        ).toThrow('maximum length is 512');
        expect(contractsSearch).not.toHaveProperty('assembleSearchablePageText');
        expect(contractsSearch).not.toHaveProperty('assertSafePdfSearchRegex');
        expect(contractsSearch).not.toHaveProperty('buildPdfSearchRegex');
        expect(contractsSearch).not.toHaveProperty('collapseRepeatedPdfSearchPageText');
        expect(contractsSearch).not.toHaveProperty('escapeSearchRegex');
        expect(contractsSearch).not.toHaveProperty('validateSearchQuery');
        expect(contractsSearch).not.toHaveProperty('SearchRegexLimitError');
        expect(contractsSearch).not.toHaveProperty('findPdfSearchMatches');
        expect(contractsSearch).not.toHaveProperty('iteratePdfSearchMatches');
        expect(contractsSearch).not.toHaveProperty('buildPdfSearchExcerpt');
        expect(contractsSearch).not.toHaveProperty('normalizeSearchText');
    });
});

describe('Search platform feature schemas', () => {
    const channels = SEARCH_PLATFORM_FEATURE.invokeChannels;
    const codecs = SEARCH_PLATFORM_FEATURE.ipcCodecs;

    it('preserves public IPC channels and replay policy', () => {
        expect(SEARCH_PLATFORM_FEATURE.methods.run.ipc.timeoutMs).toBe(30 * 60 * 1_000);
        expect(SEARCH_PLATFORM_FEATURE.methods.warmIndex.ipc.timeoutMs).toBe(30 * 60 * 1_000);
    });

    it('normalizes representative boundary arguments', () => {
        const expectArgs = (channel: string, wire: unknown[], normalized: unknown[]) =>
            expect(codecs[channel]!.decodeArgs(wire)).toEqual(normalized);
        expectArgs(
            channels.run,
            [
                {
                    pdfPath: ' /tmp/a.pdf ',
                    query: 'needle',
                    requestId: ' request-1 ',
                },
            ],
            [
                {
                    pdfPath: '/tmp/a.pdf',
                    query: 'needle',
                    requestId: 'request-1',
                },
            ],
        );
        expectArgs(
            channels.warmIndex,
            [
                {
                    pdfPath: ' /tmp/a.pdf ',
                    pageCount: 4,
                },
            ],
            [
                {
                    pdfPath: '/tmp/a.pdf',
                    pageCount: 4,
                },
            ],
        );
        expectArgs(channels.cancel, [' request-1 '], ['request-1']);
        expectArgs(channels.cancel, [undefined], []);
        expectArgs(channels.resetCache, [], []);
    });

    it('preserves bounded-window offsets through the existing request codec', () => {
        for (const resultOffset of [0, 500, 'last']) {
            const request = {
                pdfPath: '/tmp/manual.pdf',
                query: 'valve',
                resultOffset,
            };
            expect(codecs[channels.run]!.decodeArgs([request])).toEqual([request]);
        }
        for (const resultOffset of [-1, 0.5, Number.MAX_SAFE_INTEGER + 1, 'first', null]) {
            expect(() =>
                codecs[channels.run]!.decodeArgs([
                    {
                        pdfPath: '/tmp/manual.pdf',
                        query: 'valve',
                        resultOffset,
                    },
                ]),
            ).toThrow();
        }
    });

    it('keeps malformed argument and result messages stable', () => {
        expect(() => codecs[channels.run]!.decodeArgs([])).toThrow('expected 1 arguments, received 0');
        expect(() => codecs[channels.cancel]!.decodeArgs([1])).toThrow('requestId must be a string');
        expect(() => codecs[channels.run]!.decodeResult({results: 'invalid'})).toThrow('invalid search response');
        expect(() => codecs[channels.cancel]!.decodeResult({canceled: 'yes'})).toThrow('invalid search cancellation result');
    });

    it('round-trips valid results and validates progress payloads', () => {
        const response = {
            results: [],
            truncated: false,
        };
        expect(codecs[channels.run]!.decodeResult(response)).toEqual(response);
        const progress = {
            requestId: 'request-1',
            processed: 1,
            total: 2,
            status: 'running' as const,
        };
        expect(contractsSearch.SEARCH_WIRE_CODEC.decodeProgress(progress)).toEqual(progress);
        expect(
            contractsSearch.SEARCH_WIRE_CODEC.decodeProgress({
                requestId: 'request-1',
                processed: '1',
                total: 2,
            }),
        ).toBeNull();
    });
});

describe('collapseRepeatedPdfSearchPageText', () => {
    it('collapses large exact repeated PDF page text streams', () => {
        const pageText = 'СЛОВАРЬ\nАРАБСКОЙ ХРЕСТОМАТИИ И КОРАНУ. СОСТАВИЛЪ ПРОФ. В. ГИРГАСЪ.\n';

        expect(collapseRepeatedPdfSearchPageText(pageText.repeat(3))).toBe(pageText);
    });

    it('refuses normalized page text that exceeds the output budget', () => {
        expect(() => pdfSearchCore.normalizeSearchText('\uFB03'.repeat(8), 16)).toThrow('normalized search text exceeds 16 bytes');
    });

    it('collapses OCR overlay stacks with more than four copies', () => {
        const pageText = 'В. 0. Гиргас АРАВСКО-РУССКИЙ СЛОВАРЬ К ВОТАНО и ХАДИСАМ\n';

        expect(collapseRepeatedPdfSearchPageText(pageText.repeat(6))).toBe(pageText);
    });

    it('keeps short repeated phrases because they can be real page content', () => {
        expect(collapseRepeatedPdfSearchPageText('ha '.repeat(4))).toBe('ha '.repeat(4));
    });

    it('keeps non-repeated text unchanged', () => {
        const pageText = 'alpha beta gamma\nalpha beta delta\n';

        expect(collapseRepeatedPdfSearchPageText(pageText)).toBe(pageText);
    });
});

// The PDF.js text items of one line of a generated #937 fixture: forty words
// of nine `a`s in Courier, split by PDF.js where its spacing changed.
const RECORDED_PDFJS_LINE_ITEMS = [
    'aaaaaaaaa',
    ' ',
    Array(6).fill('aaaaaaaaa').join(' '),
    ' ',
    ...Array.from({length: 21}, () => ['aaaaaaaaa', ' ']).flat(),
    Array(12).fill('aaaaaaaaa').join(' '),
];

describe('assembleSearchablePageText', () => {
    it('joins adjacent PDF.js items with stable separators and line breaks', () => {
        const assembled = assembleSearchablePageText([
            {text: 'hello'},
            {
                text: 'world',
                separatorAfter: 'line',
            },
            {text: 'again'},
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
        const items = Array.from({length: 400}, () =>
            RECORDED_PDFJS_LINE_ITEMS.map((text, index) => ({
                text,
                separatorAfter: index === RECORDED_PDFJS_LINE_ITEMS.length - 1 ? ('line' as const) : ('none' as const),
            })),
        ).flat();

        const assembled = assembleSearchablePageText(items);

        expect(assembled.sourceOffsets).toHaveLength(assembled.text.length);
    });

    it('keeps identical lines at different heights as separate text', () => {
        const items = Array.from({length: 400}, (_line, line) =>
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

    it('gives callers without a character map the same text and item spans', () => {
        const spans = (
            offsets: ReadonlyArray<{
                startOffset: number;
                endOffset: number;
            }>,
        ) => offsets.map(({startOffset, endOffset}) => `${startOffset}-${endOffset}`).join(' ');
        const joined = [
            {
                text: 'Cafe\u0301 ex-',
                separatorAfter: 'line' as const,
            },
            {text: ''},
            {
                text: '\uFB01le',
                separatorAfter: 'space' as const,
            },
            {text: 'next'},
            {text: 'ex-'},
            {text: '\nample'},
        ];
        const assembled = assembleSearchablePageTextItems(joined);
        expect(assembled.text).toBe('Cafe\u0301 ex\uFB01le next example');
        expect(spans(assembled.itemOffsets)).toBe('0-8 0-0 8-12 12-16 16-19 19-24');
        // Hyphenation drops source offsets 8, 18 and 19, the last pair across
        // two items; inserted spaces map to empty ranges.
        expect(spans(assembleSearchablePageText(joined).sourceOffsets)).toBe(
            [
                '0-1 1-2 2-3 3-4 4-5 5-6 6-7 7-8 9-10 10-11 11-12 12-12',
                '12-13 13-14 14-15 15-16 16-16 16-17 17-18 20-21 21-22 22-23 23-24 24-25',
            ].join(' '),
        );

        const line = {
            text: 'The same heading drawn again over itself, word for word.',
            separatorAfter: 'line' as const,
        };
        const drawnInPlace = [0, 1, 2].map(() => ({
            ...line,
            origin: {
                x: 10,
                y: 700,
            },
        }));
        const drawnLower = [0, 1, 2].map((copy) => ({
            ...line,
            origin: {
                x: 10,
                y: 700 - copy * 20,
            },
        }));
        expect(spans(assembleSearchablePageTextItems(drawnInPlace).itemOffsets)).toBe('0-57 0-0 0-0');
        expect(spans(assembleSearchablePageTextItems(drawnLower).itemOffsets)).toBe('0-57 57-114 114-171');
        for (const items of [joined, drawnInPlace, drawnLower]) {
            const full = assembleSearchablePageText(items);
            expect(assembleSearchablePageTextItems(items)).toEqual({
                text: full.text,
                itemOffsets: full.itemOffsets,
            });
            expect(full.sourceOffsets).toHaveLength(full.text.length);
        }
    });

    it('preserves source Unicode offsets while joining line hyphenation', () => {
        expect(
            assembleSearchablePageText([
                {
                    text: 'Cafe\u0301 ex-',
                    separatorAfter: 'line',
                },
                {text: '\uFB01le'},
            ]).text,
        ).toBe('Cafe\u0301 ex\uFB01le');
    });
});

describe('normalizeSearchablePageText', () => {
    it('produces the assembled text of a page read as one item', () => {
        const repeated = `${'The same OCR line repeated on this page. '.repeat(5)}\n`;
        for (const text of [
            'plain words',
            'line hyphen-\nation and soft\u00ADhyphen',
            'Cafe\u0301 ex-  \n  \uFB01le',
            repeated.repeat(3),
            '',
        ]) {
            expect(normalizeSearchablePageText(text)).toBe(assembleSearchablePageText([{text}]).text);
        }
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
    it('ignores zero-width regex matches without looping forever', () => {
        expect(findPdfSearchMatches('aaa', /(?=a)/gu)).toEqual([]);
    });

    it('iterates matches incrementally', () => {
        const iterator = iteratePdfSearchMatches('foo bar foo', 'foo');

        expect(iterator.next().value).toEqual({
            startOffset: 0,
            endOffset: 3,
        });
        expect(iterator.next().value).toEqual({
            startOffset: 8,
            endOffset: 11,
        });
        expect(iterator.next().done).toBe(true);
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
        expect(findPdfSearchMatches('Foo foo f.o', 'foo', {matchCase: true})).toEqual([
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

    it('supports regex and non-global regex inputs', () => {
        expect(findPdfSearchMatches('a1 b22 c333', '\\p{L}\\d+', {useRegex: true})).toEqual([
            {
                startOffset: 0,
                endOffset: 2,
            },
            {
                startOffset: 3,
                endOffset: 6,
            },
            {
                startOffset: 7,
                endOffset: 11,
            },
        ]);
        expect(findPdfSearchMatches('foo foo', /foo/u)).toEqual([
            {
                startOffset: 0,
                endOffset: 3,
            },
            {
                startOffset: 4,
                endOffset: 7,
            },
        ]);
    });

    it('validates precompiled regex inputs when regex search is enabled', () => {
        expect(() => findPdfSearchMatches('a'.repeat(40), /(a|aa)+b/u, {useRegex: true})).toThrow(
            'pattern is too complex for document search',
        );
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

    it('rejects regex patterns that are unsafe for document search', () => {
        expect(() => findPdfSearchMatches('aaaaaaaaaaaaaaaa!', '(a+)+$', {useRegex: true})).toThrow(
            'pattern is too complex for document search',
        );
        expect(() => findPdfSearchMatches('aaaaaaaaaaaaaaaa!', '(?:a|aa)+$', {useRegex: true})).toThrow(
            'pattern is too complex for document search',
        );
        expect(() => findPdfSearchMatches('a'.repeat(100), 'a*a*a*a*a*a*a*a*b', {useRegex: true})).toThrow(
            'pattern is too complex for document search',
        );
        expect(() => findPdfSearchMatches('alpha alpha', '(alpha) \\1', {useRegex: true})).toThrow(
            'pattern is too complex for document search',
        );
    });

    it('rejects alternation hidden behind nested groups before matching', () => {
        for (const pattern of ['((a|aa))+b', '(((a|aa)))+b', '(?:((a|aa)))+b']) {
            expect(() => findPdfSearchMatches('a'.repeat(40), pattern, {useRegex: true})).toThrow(
                'pattern is too complex for document search',
            );
        }
    });

    it('allows safe regexes with several separated quantifiers', () => {
        expect(findPdfSearchMatches('abc-123-def', '[a-z]+-\\d+-[a-z]+', {useRegex: true})).toEqual([
            {
                startOffset: 0,
                endOffset: 11,
            },
        ]);
    });

    it('applies the regex execution budget to precompiled matchers', () => {
        const originalNow = Date.now;
        let now = 10_000;
        Date.now = () => now;
        try {
            const iterator = iteratePdfSearchMatches('a'.repeat(100), /a+/u, {useRegex: true});
            expect(iterator.next().done).toBe(false);
            now += 251;
            expect(() => iterator.next()).toThrow(SearchRegexLimitError);
        } finally {
            Date.now = originalNow;
        }
    });

    it('skips empty Unicode matches without revisiting an astral character', () => {
        expect(findPdfSearchMatches('😀', '(?:)', {useRegex: true})).toEqual([]);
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
        expect(findPdfSearchMatches('cat bobcat кот cat_1 кот!', 'кот', {wholeWord: true})).toEqual([
            {
                startOffset: 11,
                endOffset: 14,
            },
            {
                startOffset: 21,
                endOffset: 24,
            },
        ]);
        expect(findPdfSearchMatches('cat bobcat cat!', 'cat', {wholeWord: true})).toEqual([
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

describe('buildPdfSearchExcerpt', () => {
    it('normalizes surrounding whitespace and reports prefix/suffix truncation', () => {
        expect(buildPdfSearchExcerpt('alpha \n beta target gamma \t delta', 13, 19, 7)).toEqual({
            prefix: true,
            suffix: true,
            before: 'beta ',
            match: 'target',
            after: ' gamma',
        });
    });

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

    it('returns ASCII text unchanged, including controls and DEL', () => {
        for (const text of ['', 'plain ASCII query', 'tab\tnew\nline\u0000\u007f']) {
            expect(foldSearchMarks(text, allFolds)).toBe(text);
        }
    });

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
    spec: {offsetEncoding: string};
    cases: ISearchConformanceCase[];
    geometryCase: ISearchConformanceGeometryCase;
}

const searchConformanceCorpus = JSON.parse(
    readFileSync(new URL('../../../packages/contracts/searchConformanceCorpus.json', import.meta.url), 'utf8'),
) as ISearchConformanceCorpus;

describe('search conformance corpus', () => {
    it('documents UTF-16 as the normative search offset encoding', () => {
        expect(searchConformanceCorpus.spec.offsetEncoding).toBe('utf-16');
    });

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

    it('preserves normalized offsets, fallback cursors, and glyph cropping across out-of-order queries', async () => {
        const {createSearchPageWordIndex, collectSearchMatchWordsFromIndex} = await import('@pdf-core/collectSearchMatchWords');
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

    it('collects 500 late hits on a 10,000-word dense page without quadratic rescanning', () => {
        const wordCount = 10_000;
        const words = Array.from({length: wordCount}, (_, index) => ({
            text: `w${index}`,
            x: (index % 100) * 10,
            y: Math.floor(index / 100) * 12,
            width: 8,
            height: 10,
        }));
        const page = {
            words,
            pageWidth: 1200,
            pageHeight: 1600,
        };
        const lateOffsets: Array<[number, number, string]> = [];
        let cursor = 0;
        for (let index = 0; index < wordCount; index += 1) {
            const word = words[index]!;
            if (index >= wordCount - 500) {
                lateOffsets.push([cursor, cursor + word.text.length, word.text]);
            }
            cursor += word.text.length + 1;
            if (index === wordCount - 1 || Math.abs(words[index + 1]!.y - word.y) > word.height * 0.5) {
                cursor += 1;
            }
        }

        const matchedResults: Array<ReturnType<typeof collectSearchMatchWords>> = [];
        const startedAt = performance.now();
        for (const [startOffset, endOffset] of lateOffsets) {
            matchedResults.push(collectSearchMatchWords(page, startOffset, endOffset));
        }
        const elapsedMs = performance.now() - startedAt;

        for (let index = 0; index < lateOffsets.length; index += 1) {
            const matched = matchedResults[index];
            expect(matched).toHaveLength(1);
            expect(matched?.[0]?.text).toBe(lateOffsets[index]![2]);
        }
        expect(elapsedMs).toBeLessThan(200);
    });

    it('does not rescan normalized page text quadratically when soft hyphens strip every leading word', async () => {
        const {buildOcrTextLayerIndexText} = await import('@pdf-core');
        const count = 4_000;
        const words = [
            ...Array.from({length: count}, (_, index) => ({
                text: 'a\u00AD',
                x: index * 2,
                y: 10,
                width: 2,
                height: 10,
            })),
            {
                text: `${'z'.repeat(count * 2)}hit`,
                x: count * 2,
                y: 10,
                width: 200,
                height: 10,
            },
        ];
        const text = buildOcrTextLayerIndexText(words);
        const hitStart = text.indexOf('hit');
        expect(hitStart).toBeGreaterThan(0);

        const startedAt = performance.now();
        const matched = collectSearchMatchWords(
            {
                text,
                words,
                pageWidth: 10_000,
                pageHeight: 100,
            },
            hitStart,
            hitStart + 3,
        );
        const elapsedMs = performance.now() - startedAt;

        expect(matched).toHaveLength(1);
        expect(matched?.[0]?.text).toBe('hit');
        expect(elapsedMs).toBeLessThan(150);
    });

    it('avoids quadratic scans on distinct line-ending hyphens even when every char and bigram exists later on the page', async () => {
        const {buildOcrTextLayerIndexText} = await import('@pdf-core');
        const count = 16_000;
        const words = [
            ...Array.from({length: count}, (_, index) => ({
                text: `w${String(index).padStart(5, '0')}-`,
                x: 10,
                y: index * 12,
                width: 40,
                height: 10,
            })),
            {
                text: `0-x1-x2-x3-x4-x5-x6-x7-x8-x9-x${'w'.repeat(count * 4)}hit`,
                x: 10,
                y: count * 12,
                width: 500,
                height: 10,
            },
        ];
        const text = buildOcrTextLayerIndexText(words);
        const hitStart = text.indexOf('hit');
        expect(hitStart).toBeGreaterThan(0);

        const startedAt = performance.now();
        const matched = collectSearchMatchWords(
            {
                text,
                words,
                pageWidth: 1_000,
                pageHeight: count * 12 + 20,
            },
            hitStart,
            hitStart + 3,
        );
        const elapsedMs = performance.now() - startedAt;

        expect(matched).toHaveLength(1);
        expect(matched?.[0]?.text).toBe('hit');
        expect(elapsedMs).toBeLessThan(500);
    });

    it('does not stall on a large page with only a handful of failed line-ending hyphen lookups before an early hit', async () => {
        const {buildOcrTextLayerIndexText} = await import('@pdf-core');
        const words = [
            ...Array.from({length: 16}, (_, index) => ({
                text: `h${index}-`,
                x: 10,
                y: index * 12,
                width: 30,
                height: 10,
            })),
            {
                text: 'p'.repeat(120),
                x: 10,
                y: 192,
                width: 200,
                height: 10,
            },
            {
                text: 'target',
                x: 10,
                y: 204,
                width: 50,
                height: 10,
            },
            ...Array.from({length: 50_000}, (_, index) => ({
                text: `word${index % 997}`,
                x: (index % 50) * 15,
                y: 220 + Math.floor(index / 50) * 12,
                width: 12,
                height: 10,
            })),
        ];
        const text = buildOcrTextLayerIndexText(words);
        const targetStart = text.indexOf('target');
        expect(targetStart).toBeGreaterThan(0);

        const startedAt = performance.now();
        const matched = collectSearchMatchWords(
            {
                text,
                words,
                pageWidth: 1_000,
                pageHeight: 15_000,
            },
            targetStart,
            targetStart + 6,
        );
        const elapsedMs = performance.now() - startedAt;

        expect(matched).toHaveLength(1);
        expect(matched?.[0]?.text).toBe('target');
        expect(elapsedMs).toBeLessThan(80);
    });
});
