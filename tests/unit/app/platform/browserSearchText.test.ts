import type * as PdfCore from '@pdf-core';
import {findPdfSearchMatches, normalizeSearchText} from '@pdf-core';
import type {IPdfTextContent, IPdfTextItem} from '@app/types/pdfDocument';
import {afterEach, beforeEach, describe, expect, it, vi} from 'vitest';
import {extractBrowserSearchPageData, extractBrowserSearchPageText} from '@app/platform/browser-api/extractBrowserSearchPageText';

const mocks = vi.hoisted(() => ({
    extractPdfjsWordBoxesFromOperatorList: vi.fn(),
    getPdfjsPageViewBox: vi.fn(),
}));

vi.mock('@pdf-core', async (importOriginal) => {
    const actual = await importOriginal();
    return {
        ...(actual as object),
        extractPdfjsWordBoxesFromOperatorList: mocks.extractPdfjsWordBoxesFromOperatorList,
        getPdfjsPageViewBox: mocks.getPdfjsPageViewBox,
    };
});

describe('extractBrowserSearchPageText', () => {
    beforeEach(() => {
        vi.clearAllMocks();
        mocks.extractPdfjsWordBoxesFromOperatorList.mockReturnValue([]);
        mocks.getPdfjsPageViewBox.mockReturnValue({
            pageHeight: 200,
            pageWidth: 100,
        });
    });

    it('keeps PDF.js text item offsets compatible with rendered text layers', async () => {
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
            textBox: 'view',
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

        await expect(extractBrowserSearchPageText(page)).resolves.toBe('Cafe\u0301 ex\uFB01le');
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
    ])('retains RTL metadata boundaries: $label', async ({mirrored, x, font, separator, eol, expected}) => {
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
            transform: [],
            width: 0,
            height: 0,
            fontName: 'f1',
        });
        const textContent: IPdfTextContent = {
            items: [makeTextItem(repeatedText), makeTextItem(repeatedText), makeTextItem(repeatedText)],
            styles: {},
            lang: null,
        };
        const page = {getTextContent: vi.fn(async () => textContent)};

        await expect(extractBrowserSearchPageText(page)).resolves.toBe(repeatedText);
    });

    it.each([
        ['שלום', 'םולש'],
        ['abc עולם 123', 'abc םלוע 123'],
    ])('indexes logical %s with rendered-text offsets', async (logical, painted) => {
        const page = {
            view: [0, 0, 612, 792],
            getOperatorList: async () => ({
                fnArray: [1, 2, 3, 4, 5],
                argsArray: [
                    [],
                    ['f1', 24],
                    [1, 0, 0, 1, 72, 700],
                    [
                        [...painted].map((unicode) => ({
                            unicode,
                            width: 600,
                        })),
                    ],
                    [],
                ],
            }),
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
                styles: {},
                lang: null,
            }),
        };
        const data = await extractBrowserSearchPageData(page, {
            beginText: 1,
            setFont: 2,
            setTextMatrix: 3,
            showText: 4,
            endText: 5,
        });
        expect(data.text).toBe(logical);
        // Reuse the logical text layer's ranges rather than visual-order boxes.
        expect(data.words).toBeUndefined();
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
    });
});

// Real PDF.js operator lists for one-line PDFs, read by the real geometry helper.
describe('word boxes from real PDF operators', () => {
    beforeEach(async () => {
        const geometry = await vi.importActual<typeof PdfCore>('@pdf-core');
        mocks.extractPdfjsWordBoxesFromOperatorList.mockImplementation(geometry.extractPdfjsWordBoxesFromOperatorList);
        mocks.getPdfjsPageViewBox.mockImplementation(geometry.getPdfjsPageViewBox);
    });

    async function readFixture(name: string, pageNumber = 1) {
        const {readFileSync} = await import('node:fs');
        const {resolve} = await import('node:path');
        const {extractTextWithPdfjs, createPdfjsNodeDocumentOptions} = await import('@electron/features/search/pdfjsPageTexts');
        const pdfjs = await import('pdfjs-dist/legacy/build/pdf.mjs');
        const path = resolve('tests/fixtures/browser/search', `${name}.pdf`);
        const desktop = await extractTextWithPdfjs(path);
        const task = pdfjs.getDocument({
            data: new Uint8Array(readFileSync(path)),
            ...createPdfjsNodeDocumentOptions(),
        });
        try {
            const page = await (await task.promise).getPage(pageNumber);
            return {
                data: await extractBrowserSearchPageData(page, pdfjs.OPS),
                desktop: desktop[pageNumber - 1]!.text,
            };
        } finally {
            await task.destroy();
        }
    }

    it('retains a zero-advance accent without inventing a word box', async () => {
        const {collectSearchMatchWords} = await import('@pdf-core');
        const {data, desktop} = await readFixture('zero-mark');
        expect(data.text).toBe(desktop);
        expect(data.text).toBe('Cafe\u0301');
        expect(findPdfSearchMatches(data.text, 'café')).toEqual([
            {
                startOffset: 0,
                endOffset: 5,
            },
        ]);
        expect(findPdfSearchMatches(data.text, 'Cafe')).toEqual([]);
        expect(data.words).toBeUndefined();
        expect(collectSearchMatchWords(data, 0, 5)).toBeUndefined();
    });

    // Derived from saved-rtl-ocr.pdf: all EVB markers renamed and 3 Tr changed
    // to painted 0 Tr. The eligible invisible EVB override cannot satisfy this.
    it.each([
        {
            page: 1,
            query: 'السلام',
        },
        {
            page: 2,
            query: 'הַקְדְשָה',
        },
    ])('repairs painted foreign RTL page $page', async ({page, query}) => {
        const {data, desktop} = await readFixture('foreign-rtl', page);
        expect(data.text).toBe(desktop);
        const expected = findPdfSearchMatches(desktop, query);
        expect(expected).toHaveLength(1);
        if (page === 1) {
            expect(expected).toEqual([
                {
                    startOffset: 0,
                    endOffset: 6,
                },
            ]);
        }
        expect(findPdfSearchMatches(data.text, query)).toEqual(expected);
        expect(data.words).toBeUndefined();
    });

    it.each(['vertical'])('uses text-layer geometry for $0 writing', async (name) => {
        const {collectSearchMatchWords} = await import('@pdf-core');
        const {data, desktop} = await readFixture(name);
        expect(data.text).toBe(desktop);
        expect(findPdfSearchMatches(data.text, '本語')).toEqual([
            {
                startOffset: 1,
                endOffset: 3,
            },
        ]);
        expect(data.words).toBeUndefined();
        expect(data.pageWidth).toBeUndefined();
        expect(data.pageHeight).toBeUndefined();
        expect(collectSearchMatchWords(data, 1, 3)).toBeUndefined();
    });

    function onePagePdf(stream: string, form?: string, cropBox = '[0 0 300 200]') {
        const objects = [
            '<< /Type /Catalog /Pages 2 0 R >>',
            '<< /Type /Pages /Count 1 /Kids [3 0 R] >>',
            `<< /Type /Page /Parent 2 0 R /MediaBox [0 0 300 200] /CropBox ${cropBox} /Resources << /Font << /F1 4 0 R >> /XObject << /Fm1 6 0 R >> >> /Contents 5 0 R >>`,
            '<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>',
            `<< /Length ${String(stream.length)} >>\nstream\n${stream}\nendstream`,
            // A Form drawing its text twice as large, 50 points to the right.
            `<< /Type /XObject /Subtype /Form /BBox [0 0 150 100] /Matrix [2 0 0 2 50 0] /Resources << /Font << /F1 4 0 R >> >> /Length ${String((form ?? '').length)} >>\nstream\n${form ?? ''}\nendstream`,
        ];
        let text = '%PDF-1.4\n';
        const offsets: number[] = [];
        objects.forEach((object, index) => {
            offsets.push(text.length);
            text += `${String(index + 1)} 0 obj\n${object}\nendobj\n`;
        });
        const xref = text.length;
        text += `xref\n0 ${String(objects.length + 1)}\n0000000000 65535 f \n`;
        for (const offset of offsets) {
            text += `${String(offset).padStart(10, '0')} 00000 n \n`;
        }
        text += `trailer\n<< /Size ${String(objects.length + 1)} /Root 1 0 R >>\nstartxref\n${String(xref)}\n%%EOF\n`;
        return new TextEncoder().encode(text);
    }

    async function wordBoxes(stream: string, form?: string) {
        const pdfjs = await import('pdfjs-dist/legacy/build/pdf.mjs');
        const geometry = await vi.importActual<typeof PdfCore>('@pdf-core');
        const task = pdfjs.getDocument({
            data: onePagePdf(stream, form),
            useSystemFonts: true,
        });
        try {
            const page = await (await task.promise).getPage(1);
            const operators = await page.getOperatorList();
            return geometry.extractPdfjsWordBoxesFromOperatorList(operators, geometry.getPdfjsPageViewBox(page), pdfjs.OPS);
        } finally {
            await task.destroy();
        }
    }

    it('keeps a word together when TJ moves back over a letter, as for an overstruck accent', async () => {
        const words = await wordBoxes('BT /F1 10 Tf 1 0 0 1 10 170 Tm [(cafe) 556 (\\047s) -600 (menu)] TJ ET');

        expect(words.map((word) => word.text)).toEqual(['cafe’s', 'menu']);
    });

    it('splits words a wide TJ gap separates and keeps kerned letters together', async () => {
        const words = await wordBoxes('BT /F1 10 Tf 1 0 0 1 10 170 Tm [(he) -40 (llo) -600 (world)] TJ ET');

        expect(words.map((word) => word.text)).toEqual(['hello', 'world']);
    });

    it('leaves out the words a CropBox hides', async () => {
        const pdfjs = await import('pdfjs-dist/legacy/build/pdf.mjs');
        const task = pdfjs.getDocument({
            data: onePagePdf('BT /F1 10 Tf 1 0 0 1 10 170 Tm (visible) Tj 1 0 0 1 200 170 Tm (hidden) Tj ET', '', '[0 0 150 200]'),
            useSystemFonts: true,
        });
        try {
            const page = await (await task.promise).getPage(1);
            const pageData = await extractBrowserSearchPageData(page, pdfjs.OPS);

            expect(pageData.text).toContain('visible');
            expect(pageData.text).not.toContain('hidden');
        } finally {
            await task.destroy();
        }
    });

    it('finds 0 Tz text without producing a phantom highlight rectangle', async () => {
        const {collectSearchMatchWords} = await import('@pdf-core');
        const pdfjs = await import('pdfjs-dist/legacy/build/pdf.mjs');
        const stream = 'BT /F1 15 Tf 0 Tz 20 100 Td (ZERO-HSCALE) Tj ET';

        expect(await wordBoxes(stream)).toEqual([]);

        const task = pdfjs.getDocument({
            data: onePagePdf(stream),
            useSystemFonts: true,
        });
        try {
            const page = await (await task.promise).getPage(1);
            const pageData = await extractBrowserSearchPageData(page, pdfjs.OPS);

            expect(pageData.text).toBe('ZERO-HSCALE');
            expect(findPdfSearchMatches(pageData.text, 'ZERO-HSCALE')).toEqual([
                {
                    startOffset: 0,
                    endOffset: 11,
                },
            ]);
            expect(pageData.words).toBeUndefined();
            expect(collectSearchMatchWords(pageData, 0, 11)).toBeUndefined();
        } finally {
            await task.destroy();
        }
    });

    it('restores the font size a graphics-state restore brings back', async () => {
        const words = await wordBoxes(
            'BT /F1 10 Tf 1 0 0 1 10 170 Tm (A) Tj ET\nq\nBT /F1 20 Tf 1 0 0 1 10 130 Tm (B) Tj ET\nQ\nBT 1 0 0 1 10 90 Tm (C) Tj ET',
        );
        const a = words.find((word) => word.text === 'A')!;
        const c = words.find((word) => word.text === 'C')!;

        expect(c.height).toBeCloseTo(a.height, 5);
    });

    it("places text a Form draws under the Form's matrix", async () => {
        const words = await wordBoxes(
            'q /Fm1 Do Q BT /F1 10 Tf 1 0 0 1 10 170 Tm (outside) Tj ET',
            'BT /F1 10 Tf 1 0 0 1 10 20 Tm (inside) Tj ET',
        );
        const inside = words.find((word) => word.text === 'inside')!;
        const outside = words.find((word) => word.text === 'outside')!;

        expect(inside.height).toBeCloseTo(outside.height * 2, 5);
        expect(inside.x).toBeGreaterThan(outside.x);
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
    function extract(items: IPdfTextItem[], fontStyle = style) {
        return extractBrowserSearchPageData(
            {
                view: [0, 0, 100, 100],
                getTextContent: async () => ({
                    items,
                    styles: {f1: fontStyle},
                    lang: null,
                }),
            },
            {},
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
    ])('keeps visible $name text whose baseline origin is outside', async ({transform, vertical, width, height}) => {
        await expect(
            extract([item('VISIBLE', transform, width, height)], {
                ...style,
                vertical,
            }),
        ).resolves.toEqual({text: 'VISIBLE'});
    });
    it('omits disjoint text and keeps its line break for the visible prefix', async () => {
        await expect(
            extract([
                item('alpha', [10, 0, 0, 10, 10, 70], 20),
                item('hidden', [10, 0, 0, 10, 150, 70], 20, 10, true),
                item('beta', [10, 0, 0, 10, 10, 50], 20),
            ]),
        ).resolves.toEqual({
            text: 'alpha\nbeta',
            croppedText: true,
        });
    });
    it.each([[], [10, 0, 0, 10, Number.NaN, 50]])('keeps text with unusable geometry (%j)', async (...transform) => {
        await expect(extract([item('UNKNOWN', transform)])).resolves.toEqual({text: 'UNKNOWN'});
    });
});

describe('S6: pure-EVB uncropped bypass and windowed crop geometry in browser search', () => {
    const mockedModules = [
        '@app/platform/browser-api/browserPageOpsWorkerClient',
        '@app/platform/browser-api/loadBrowserPdfjsDocument',
        '@app/platform/browserDocumentStore',
        '@app/utils/yieldToBrowser',
    ] as const;

    afterEach(() => {
        for (const modulePath of mockedModules) {
            vi.doUnmock(modulePath);
        }
        vi.resetModules();
    });

    it('bypasses PDF.js getTextContent/getOperatorList on pure-EVB uncropped pages, batches geometry per window, and retains positioned extraction on cropped pages', async () => {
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
            styles: {f1: {fontFamily: 'sans-serif', vertical: false}},
            lang: null,
        }));
        const getOperatorList = vi.fn(async () => ({fnArray: [], argsArray: []}));
        const getPage = vi.fn(async () => ({
            view: [0, 0, 200, 200],
            getTextContent,
            getOperatorList,
            cleanup: vi.fn(),
        }));
        const pageOps = vi.fn(async (type: string, payload: {pages?: number[]}) => {
            if (type === 'ocrTextVisibility') {
                return {
                    format: 'evb-pdf-ocr-text-visibility',
                    schemaVersion: 3,
                    pages: (payload.pages ?? []).map((pageNumber) => ({
                        pageNumber,
                        evbOcrLayer: true,
                        paintedText: false,
                        // Page 5 carries a mixed non-EVB hidden text stream and MUST NOT bypass PDF.js.
                        hiddenText: pageNumber === 5,
                        uncertain: null,
                        unsupported: null,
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
                };
            }
            if (type === 'readPageCropStatuses') {
                return {
                    pages: (payload.pages ?? []).map((pageNumber) => ({
                        pageNumber,
                        cropStatus: pageNumber === 4 ? 'cropped' : 'uncropped',
                    })),
                };
            }
            throw new Error(`Unexpected page-ops request: ${type}`);
        });

        vi.resetModules();
        vi.doMock('@app/platform/browser-api/browserPageOpsWorkerClient', () => ({
            runBrowserPageOpsWorkerRequest: pageOps,
        }));
        vi.doMock('@app/platform/browser-api/loadBrowserPdfjsDocument', () => ({
            loadBrowserPdfjsDocument: vi.fn(async () => ({
                numPages: 5,
                getPage,
                loadingTask: {destroy: vi.fn(async () => undefined)},
            })),
        }));
        vi.doMock('@app/platform/browserDocumentStore', () => ({
            browserDocumentStore: {
                readableBlob: vi.fn(async () => new Blob([Uint8Array.of(1)])),
            },
        }));
        vi.doMock('@app/utils/yieldToBrowser', () => ({
            yieldToBrowser: vi.fn(async () => undefined),
        }));

        const {streamBrowserSearchDocumentPages} = await import('@app/platform/browser-api/browserSearchCore');
        const extracted = [];
        for await (const page of streamBrowserSearchDocumentPages('/tmp/rtl-book.pdf')) {
            extracted.push({
                pageNumber: page.pageNumber,
                text: page.text,
                words: page.words,
            });
        }

        // (a) Pages 1-3 are pure-EVB uncropped: bypassed PDF.js getPage/getTextContent/getOperatorList directly.
        expect(extracted.slice(0, 3)).toEqual([
            {pageNumber: 1, text: 'שלום 1', words: undefined},
            {pageNumber: 2, text: 'שלום 2', words: undefined},
            {pageNumber: 3, text: 'שלום 3', words: undefined},
        ]);
        // (b) Crop geometry was queried once for the document, never once per page or per window.
        expect(pageOps.mock.calls.filter(([type]) => type === 'readPageCropStatuses')).toHaveLength(1);
        expect(pageOps.mock.calls.filter(([type]) => type === 'getPageGeometry')).toHaveLength(0);
        // (c) Page 4 (cropped pure-EVB) and page 5 (uncropped mixed hiddenText: true) both ran positioned PDF.js extraction
        //     without requesting getOperatorList during background text-only streaming.
        expect(extracted[3]).toEqual({pageNumber: 4, text: 'CLIPPED VISIBLE', words: undefined});
        expect(extracted[4]).toEqual({pageNumber: 5, text: 'CLIPPED VISIBLE', words: undefined});
        expect(getPage).toHaveBeenCalledTimes(2);
        expect(getPage).toHaveBeenNthCalledWith(1, 4);
        expect(getPage).toHaveBeenNthCalledWith(2, 5);
        expect(getOperatorList).not.toHaveBeenCalled();
        expect(getTextContent).toHaveBeenCalledTimes(2);

        // (d) Requesting word boxes explicitly via `loadBrowserSearchDocument` invokes `getOperatorList` only on demand.
        const {loadBrowserSearchDocument} = await import('@app/platform/browser-api/browserSearchCore');
        const doc = await loadBrowserSearchDocument('/tmp/rtl-book.pdf');
        try {
            await doc.extractPage(4, {includeWordBoxes: true});
        } finally {
            await doc.destroy();
        }
        expect(getOperatorList).toHaveBeenCalledTimes(1);
    });
});
