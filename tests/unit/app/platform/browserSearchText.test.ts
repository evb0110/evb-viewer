import { collectSearchMatchWords, findPdfSearchMatches, normalizeSearchText } from '@pdf-core';
import type { IPdfTextContent, IPdfTextItem } from '@app/types/pdfDocument';
import { afterEach, describe, expect, it, vi } from 'vitest';
import { extractBrowserSearchPageData, extractBrowserSearchPageText } from '@app/platform/browser-api/extractBrowserSearchPageText';

describe('extractBrowserSearchPageText', () => {
    it('keeps text item offsets compatible with rendered text layers', async () => {
        const makeTextItem = (str: string, hasEOL: boolean): IPdfTextItem => ({
            str,
            hasEOL,
            dir: 'ltr',
            transform: [],
            width: 0,
            height: 0,
            fontName: 'f1',
        });
        const textContent: IPdfTextContent = {
            items: [makeTextItem('alpha', true), makeTextItem('beta  gamma', false)],
            styles: {},
            lang: null,
        };
        const cleanup = vi.fn(() => true);
        const page = {
            getTextContent: vi.fn(async () => textContent),
            cleanup,
        };

        await expect(extractBrowserSearchPageText(page)).resolves.toBe('alpha\nbeta  gamma');
        expect(page.getTextContent).toHaveBeenCalledWith({
            includeMarkedContent: true,
            disableNormalization: true,
            textBox: 'visible',
            omitUnmappedText: true,
        });
        expect(cleanup).toHaveBeenCalledOnce();
    });

    it('uses canonical joining and hyphenation while preserving source Unicode offsets', async () => {
        const makeTextItem = (str: string, hasEOL = false): IPdfTextItem => ({
            str,
            hasEOL,
            dir: 'ltr',
            transform: [],
            width: 0,
            height: 0,
            fontName: 'f1',
        });
        const page = {
            getTextContent: vi.fn(async (): Promise<IPdfTextContent> => ({
                items: [makeTextItem('Cafe\u0301'), makeTextItem('ex-', true), makeTextItem('\uFB01le')],
                styles: {},
                lang: null,
            })),
        };

        await expect(extractBrowserSearchPageText(page)).resolves.toBe('Cafe\u0301 ex\u00AD\uFB01le');
    });

    it.each([
        {
            label: 'adjacent mirrored glyphs',
            mirrored: true,
            x: 90,
            font: 'f1',
            separator: '',
            eol: false,
            expected: 'הַקְ',
        },
        {
            label: 'line break',
            mirrored: true,
            x: 90,
            font: 'f1',
            separator: '',
            eol: true,
            expected: 'הַ\nקְ',
        },
        {
            label: 'large gap',
            mirrored: true,
            x: 40,
            font: 'f1',
            separator: '',
            eol: false,
            expected: 'הַ קְ',
        },
    ])('retains RTL metadata boundaries: $label', async ({ mirrored, x, font, separator, eol, expected }) => {
        const item = (str: string, origin: number, fontName: string, hasEOL: boolean): IPdfTextItem => ({
            str,
            dir: 'rtl',
            transform: [mirrored ? -10 : 10, 0, 0, 10, origin, 100],
            width: 10,
            height: 10,
            fontName,
            hasEOL,
        });
        const page = {
            getTextContent: async (): Promise<IPdfTextContent> => ({
                items: [item('ַה', 100, 'f1', eol), item(`ְק${separator}`, x, font, false)],
                styles: {},
                lang: null,
            }),
        };
        await expect(extractBrowserSearchPageText(page)).resolves.toBe(expected);
    });

    it('collapses exact repeated hidden text streams before browser search indexes the page', async () => {
        const repeatedText = 'СЛОВАРЬ\nАРАБСКОЙ ХРЕСТОМАТИИ И КОРАНУ. СОСТАВИЛЪ ПРОФ. В. ГИРГАСЪ.\n';
        const makeTextItem = (str: string): IPdfTextItem => ({
            str,
            hasEOL: false,
            dir: 'ltr',
            transform: [12, 0, 0, 12, 72, 700],
            width: 240,
            height: 12,
            fontName: 'f1',
        });
        const textContent: IPdfTextContent = {
            items: [makeTextItem(repeatedText), makeTextItem(repeatedText), makeTextItem(repeatedText)],
            styles: {},
            lang: null,
        };
        const page = { getTextContent: vi.fn(async () => textContent) };

        await expect(extractBrowserSearchPageText(page)).resolves.toBe(repeatedText);
    });

    it('counts an overprinted text layer once even without trailing line breaks', async () => {
        const line = 'This layer is drawn twice at the same origin so that search sees it once. '.repeat(3).trimEnd();
        const item = (): IPdfTextItem => ({
            str: line,
            hasEOL: false,
            dir: 'ltr',
            transform: [6, 0, 0, 6, 20, 700],
            width: 571.56,
            height: 6,
            fontName: 'f1',
        });
        const page = {
            view: [0, 0, 612, 792],
            getTextContent: vi.fn(async (): Promise<IPdfTextContent> => ({
                items: [item(), item()],
                styles: { f1: { fontFamily: 'sans-serif', vertical: false } },
                lang: null,
            })),
        };
        const data = await extractBrowserSearchPageData(page, { includeWordBoxes: true });
        expect(data.text).toBe(line);
        expect(data.words?.length).toBeGreaterThan(0);
    });

    it('keeps identical text printed twice at different positions on the page', async () => {
        const paragraph = 'This paragraph is genuinely printed twice in different places on the page. '.repeat(3).trimEnd();
        const makeAt = (y: number): IPdfTextItem => ({
            str: paragraph,
            hasEOL: true,
            dir: 'ltr',
            transform: [10, 0, 0, 10, 72, y],
            width: 400,
            height: 10,
            fontName: 'f1',
        });
        const page = {
            view: [0, 0, 612, 792],
            getTextContent: vi.fn(async (): Promise<IPdfTextContent> => ({
                items: [makeAt(700), makeAt(500)],
                styles: { f1: { fontFamily: 'sans-serif', vertical: false } },
                lang: null,
            })),
        };
        await expect(extractBrowserSearchPageText(page)).resolves.toBe(`${paragraph}\n${paragraph}\n`);
    });

    it.each(['שלום', 'abc עולם 123'])('indexes logical %s with rendered-text offsets and declines word boxes', async (logical) => {
        const page = {
            view: [0, 0, 612, 792],
            getTextContent: async (): Promise<IPdfTextContent> => ({
                items: [
                    {
                        str: logical,
                        dir: 'rtl',
                        transform: [24, 0, 0, 24, 72, 700],
                        width: 200,
                        height: 24,
                        fontName: 'f1',
                        hasEOL: false,
                    },
                ],
                styles: { f1: { fontFamily: 'sans-serif', vertical: false } },
                lang: null,
            }),
        };
        const data = await extractBrowserSearchPageData(page, { includeWordBoxes: true });
        expect(data.text).toBe(logical);
        // Reuse the logical text layer's ranges rather than visual-order boxes.
        expect(data.words).toBeUndefined();
    });

    it('retains a standalone zero-advance accent item without inventing a word box', async () => {
        const page = {
            view: [0, 0, 612, 792],
            getTextContent: async (): Promise<IPdfTextContent> => ({
                items: [
                    {
                        str: 'Cafe',
                        dir: 'ltr',
                        transform: [20, 0, 0, 20, 100, 700],
                        width: 48,
                        height: 20,
                        fontName: 'f1',
                        hasEOL: false,
                    },
                    {
                        str: '\u0301',
                        dir: 'ltr',
                        transform: [20, 0, 0, 20, 148, 700],
                        width: 0,
                        height: 20,
                        fontName: 'f1',
                        hasEOL: false,
                    },
                ],
                styles: { f1: { fontFamily: 'sans-serif', vertical: false } },
                lang: null,
            }),
        };
        const data = await extractBrowserSearchPageData(page, { includeWordBoxes: true });
        expect(data.text).toBe('Cafe\u0301');
        expect(data.words).toBeUndefined();
        expect(collectSearchMatchWords(data, 0, 5)).toBeUndefined();
    });

    it('enforces cancellation, maxOutputBytes budget, and page cleanup', async () => {
        const cleanup = vi.fn();
        const overBudgetPage = {
            view: [0, 0, 612, 792],
            cleanup,
            getTextContent: async (): Promise<IPdfTextContent> => ({
                items: [
                    {
                        str: 'abcdefghij',
                        dir: 'ltr',
                        transform: [10, 0, 0, 10, 10, 700],
                        width: 60,
                        height: 10,
                        fontName: 'f1',
                        hasEOL: false,
                    },
                ],
                styles: { f1: { fontFamily: 'sans-serif', vertical: false } },
                lang: null,
            }),
        };
        await expect(extractBrowserSearchPageData(overBudgetPage, { includeWordBoxes: true, maxOutputBytes: 4 })).resolves.toEqual({
            text: '',
            overBudget: true,
        });
        expect(cleanup).toHaveBeenCalledOnce();

        const abortCleanup = vi.fn();
        const controller = new AbortController();
        controller.abort();
        await expect(
            extractBrowserSearchPageData(
                {
                    view: [0, 0, 612, 792],
                    cleanup: abortCleanup,
                    getTextContent: vi.fn(async () => ({ items: [], styles: {}, lang: null })),
                },
                { includeWordBoxes: true, signal: controller.signal },
            ),
        ).rejects.toThrow('ERR_BROWSER_SEARCH_CANCELED');
        expect(abortCleanup).toHaveBeenCalledOnce();
    });

    it('keeps accents, vowel points and cantillation in search normalization', () => {
        for (const [pointed, unpointed, folds] of [
            ['Cafe\u0301', 'Cafe', false],
            ['שָׁל֑וֹם', 'שלום', true],
            ['السَّلَام', 'السلام', true],
            ['ܫܠܵܡܵܐ', 'ܫܠܡܐ', true],
            ['λόγος', 'λογος', true],
        ] as const) {
            expect(normalizeSearchText(pointed)).toBe(pointed.normalize('NFC'));
            // An unpointed Semitic or unaccented Greek query folds the page's marks; Latin accents stay.
            expect(findPdfSearchMatches(pointed, unpointed)).toEqual(
                folds
                    ? [
                          {
                              startOffset: 0,
                              endOffset: pointed.length,
                          },
                      ]
                    : [],
            );
            expect(findPdfSearchMatches(pointed, pointed)).toHaveLength(1);
        }
        expect(normalizeSearchText('oﬃce')).toBe('office');
        expect(findPdfSearchMatches('co\u00ADoperate cooperate', 'cooperate')).toEqual([
            { startOffset: 0, endOffset: 10 },
            { startOffset: 11, endOffset: 20 },
        ]);
    });
});

describe('fallback search CropBox intersections', () => {
    const style = {
        fontFamily: 'sans-serif',
        vertical: false,
        ascent: 0.8,
        descent: -0.2,
    };
    const item = (str: string, transform: number[], width = 50, height = 10, hasEOL = false): IPdfTextItem => ({
        str,
        transform,
        width,
        height,
        hasEOL,
        dir: 'ltr',
        fontName: 'f1',
    });
    function extract(items: IPdfTextItem[], fontStyle = style, includeWordBoxes = false) {
        return extractBrowserSearchPageData(
            {
                view: [0, 0, 100, 100],
                getTextContent: async () => ({
                    items,
                    styles: { f1: fontStyle },
                    lang: null,
                }),
            },
            { includeWordBoxes },
        );
    }
    it.each([
        {
            name: 'horizontal',
            transform: [10, 0, 0, 10, -5, 50],
            vertical: false,
            width: 50,
            height: 10,
        },
        {
            name: 'vertical',
            transform: [10, 0, 0, 10, 50, 105],
            vertical: true,
            width: 10,
            height: 50,
        },
    ])('keeps visible $name text whose baseline origin is outside', async ({ transform, vertical, width, height }) => {
        const fontStyle = {
            ...style,
            vertical,
        };
        await expect(extract([item('VISIBLE', transform, width, height)], fontStyle, false)).resolves.toEqual({ text: 'VISIBLE' });
        const withBoxes = await extract([item('VISIBLE', transform, width, height)], fontStyle, true);
        if (vertical) {
            expect(withBoxes).toEqual({ text: 'VISIBLE' });
        } else {
            expect(withBoxes).toEqual({
                text: 'VISIBLE',
                pageWidth: 100,
                pageHeight: 100,
                words: [{ text: 'VISIBLE', x: -5, y: 40, width: 50, height: 10 }],
            });
        }
    });
    it('leaves GlyphlessFont search geometry to the positioned text layer and keeps ordinary monospace boxes', async () => {
        const text = 'Wide letters in print';
        const items = [item(text, [10, 0, 0, 10, 5, 50], 90)];
        const monospace = { ...style, fontFamily: 'monospace' };
        const ocr = { ...monospace, ascent: 1, descent: -0.001 };
        await expect(extract(items, ocr, true)).resolves.toEqual({ text });
        const ordinary = await extract(items, monospace, true);
        expect(ordinary.words?.map((word) => word.text)).toEqual(text.split(' '));
    });
    it('omits disjoint text and keeps its line break for the visible prefix', async () => {
        const items = [
            item('alpha', [10, 0, 0, 10, 10, 70], 20),
            item('hidden', [10, 0, 0, 10, 150, 70], 20, 10, true),
            item('beta', [10, 0, 0, 10, 10, 50], 20),
        ];
        await expect(extract(items, style, false)).resolves.toEqual({
            text: 'alpha\nbeta',
            croppedText: true,
        });
        await expect(extract(items, style, true)).resolves.toEqual({
            text: 'alpha\nbeta',
            croppedText: true,
            pageWidth: 100,
            pageHeight: 100,
            words: [
                { text: 'alpha', x: 10, y: 20, width: 20, height: 10 },
                { text: 'beta', x: 10, y: 40, width: 20, height: 10 },
            ],
        });
    });
    it.each([[], [10, 0, 0, 10, Number.NaN, 50]])('keeps text with unusable geometry (%j)', async (...transform) => {
        await expect(extract([item('UNKNOWN', transform)], style, false)).resolves.toEqual({ text: 'UNKNOWN' });
        await expect(extract([item('UNKNOWN', transform)], style, true)).resolves.toEqual({ text: 'UNKNOWN' });
    });
});

describe('S6: pure-EVB uncropped bypass and windowed crop geometry in browser search', () => {
    const mockedModules = [
        '@app/platform/browser-api/runBrowserEngine',
        '@app/platform/browser-api/loadBrowserPdfDocument',
        '@app/platform/browserDocumentStore',
        '@app/utils/yieldToBrowser',
    ] as const;

    afterEach(() => {
        for (const modulePath of mockedModules) {
            vi.doUnmock(modulePath);
        }
        vi.resetModules();
    });

    it('bypasses text extraction on pure-EVB uncropped pages, batches geometry per window, and retains positioned extraction on cropped pages', async () => {
        const getTextContent = vi.fn(async (): Promise<IPdfTextContent> => ({
            items: [
                {
                    str: 'CLIPPED VISIBLE',
                    dir: 'ltr',
                    transform: [10, 0, 0, 10, 10, 50],
                    width: 60,
                    height: 10,
                    fontName: 'f1',
                    hasEOL: false,
                },
            ],
            styles: { f1: { fontFamily: 'sans-serif', vertical: false } },
            lang: null,
        }));
        const getPage = vi.fn(async () => ({
            view: [0, 0, 200, 200],
            getTextContent,
            cleanup: vi.fn(),
        }));
        const engineRun = vi.fn(async (job: { kind: string; options?: { operation?: string; pages?: number[] } }) => {
            if (job.kind === 'pdf-operation' && job.options?.operation === 'ocrTextVisibility') {
                return {
                    output: null,
                    report: {
                        pageCount: 5,
                        bytes: 0,
                        appended: false,
                        data: {
                            format: 'evb-pdf-ocr-text-visibility',
                            schemaVersion: 5,
                            pages: (job.options.pages ?? []).map((pageNumber) => ({
                                pageNumber,
                                evbOcrLayer: true,
                                uncropped: pageNumber !== 4,
                                paintedText: false,
                                // Page 5 carries a mixed non-EVB hidden text stream and MUST NOT bypass positioned extraction.
                                hiddenText: pageNumber === 5,
                                uncertain: null,
                                unsupported: null,
                                imageCoverage: 0,
                                bitonalImageCoverage: 0,
                                rotation: 0,
                                evbOcrLines: [
                                    {
                                        block: 0,
                                        text: pageNumber === 4 ? 'CROPPED EVB FULL LINE' : `שלום ${pageNumber}`,
                                        left: 0,
                                        right: 100,
                                        baseline: 100,
                                        size: 12,
                                    },
                                ],
                            })),
                        },
                    },
                };
            }
            throw new Error(`Unexpected engine job: ${JSON.stringify(job)}`);
        });

        vi.resetModules();
        vi.doMock('@app/platform/browser-api/runBrowserEngine', () => ({
            runBrowserEngine: engineRun,
        }));
        vi.doMock('@app/platform/browser-api/loadBrowserPdfDocument', () => ({
            loadBrowserPdfDocument: vi.fn(async () => ({
                numPages: 5,
                getPage,
                loadingTask: { destroy: vi.fn(async () => undefined) },
            })),
        }));
        vi.doMock('@app/platform/browserDocumentStore', () => ({
            browserDocumentStore: {
                readableRevision: async () => ({
                    blob: new Blob([Uint8Array.of(1)]),
                    token: 'drt1:browser:rev-1',
                    instance: 1,
                    byteRevision: 1,
                }),
                assertDocumentRevisionCurrent: async () => undefined,
            },
        }));
        vi.doMock('@app/utils/yieldToBrowser', () => ({
            yieldToBrowser: vi.fn(async () => undefined),
        }));

        const { streamBrowserSearchDocumentPages } = await import('@app/platform/browser-api/browserSearchCore');
        const extracted = [];
        for await (const page of streamBrowserSearchDocumentPages('/tmp/rtl-book.pdf')) {
            extracted.push({
                pageNumber: page.pageNumber,
                text: page.text,
                words: page.words,
            });
        }

        // (a) Pages 1-3 are pure-EVB uncropped: bypassed getPage/getTextContent directly.
        expect(extracted.slice(0, 3)).toEqual([
            { pageNumber: 1, text: 'שלום 1', words: undefined },
            { pageNumber: 2, text: 'שלום 2', words: undefined },
            { pageNumber: 3, text: 'שלום 3', words: undefined },
        ]);
        // (b) The visibility answer already says which page is cropped: one engine call serves the whole document.
        expect(engineRun).toHaveBeenCalledTimes(1);
        // (c) Page 4 (cropped pure-EVB) and page 5 (uncropped mixed hiddenText: true) both ran positioned extraction
        //     without attaching word boxes during background text-only streaming.
        expect(extracted[3]).toEqual({ pageNumber: 4, text: 'CLIPPED VISIBLE', words: undefined });
        expect(extracted[4]).toEqual({ pageNumber: 5, text: 'CLIPPED VISIBLE', words: undefined });
        expect(getPage).toHaveBeenCalledTimes(2);
        expect(getPage).toHaveBeenNthCalledWith(1, 4);
        expect(getPage).toHaveBeenNthCalledWith(2, 5);
        expect(getTextContent).toHaveBeenCalledTimes(2);

        // (d) Requesting word boxes explicitly via `loadBrowserSearchDocument` derives boxes from positioned text items.
        const { loadBrowserSearchDocument } = await import('@app/platform/browser-api/browserSearchCore');
        const doc = await loadBrowserSearchDocument('/tmp/rtl-book.pdf');
        try {
            const page4 = await doc.extractPage(4, { includeWordBoxes: true });
            expect(page4.text).toBe('CLIPPED VISIBLE');
            expect(page4.pageWidth).toBe(200);
            expect(page4.pageHeight).toBe(200);
            expect(page4.words?.map((word) => word.text)).toEqual(['CLIPPED', 'VISIBLE']);
            expect(doc.canExtractWordBoxes(4)).toBe(true);
        } finally {
            await doc.destroy();
        }
    });
});
