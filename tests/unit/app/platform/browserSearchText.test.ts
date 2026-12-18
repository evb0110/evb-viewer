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
            textBox: 'view',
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
        const page = { getTextContent: vi.fn(async () => textContent) };

        await expect(extractBrowserSearchPageText(page)).resolves.toBe(repeatedText);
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
    });
});

// Real Rust native text items checked on public fixtures
// and synthetic PDFs, with independent test-only PDF.js differential comparisons.
describe('word boxes from Rust native text items', () => {
    async function loadTestOnlyPdfjs() {
        if (typeof globalThis.DOMMatrix === 'undefined') {
            await import('@tests/helpers/pdfjsNodeOracleDomPolyfill');
        }
        return import('pdfjs-dist/legacy/build/pdf.mjs');
    }

    async function readRustFixturePath(path: string, pageNumber = 1, includeWordBoxes = true) {
        const { extractPdfDocumentText } = await import('@electron/features/search/pdfTextExtraction');
        const { readNativeTextPages } = await import('@electron/features/search/pdfTextExtraction');
        const desktop = await extractPdfDocumentText(path);
        const [page] = await Array.fromAsync(readNativeTextPages(path, 'visible-search', [pageNumber]));
        return { data: await extractBrowserSearchPageData(page!, { includeWordBoxes }), desktop: desktop[pageNumber - 1]!.text };
    }

    async function readRustFixture(name: string, pageNumber = 1) {
        const { resolve } = await import('node:path');
        return readRustFixturePath(resolve('tests/fixtures/browser/search', `${name}.pdf`), pageNumber, true);
    }

    async function readPdfjsOperatorReference(source: string | Uint8Array, pageNumber = 1) {
        const { readFileSync } = await import('node:fs');
        const { createPdfjsNodeDocumentOptions } = await import('@tests/helpers/pdfjsNodeOracleOptions');
        const { extractPdfjsWordBoxesFromOperatorList } = await import('@tests/helpers/pdfjsOperatorWordBoxes');
        const { getPdfPageViewBox } = await import('@pdf-core/pdfTextGeometry');
        const pdfjs = await loadTestOnlyPdfjs();
        const bytes = typeof source === 'string' ? new Uint8Array(readFileSync(source)) : source;
        const task = pdfjs.getDocument({
            data: bytes,
            ...createPdfjsNodeDocumentOptions(),
        });
        try {
            const page = await (await task.promise).getPage(pageNumber);
            try {
                const pageBox = getPdfPageViewBox(page);
                const operators = await page.getOperatorList();
                const allWords = extractPdfjsWordBoxesFromOperatorList(operators, pageBox, pdfjs.OPS);
                const visibleWords = allWords.filter((word) => {
                    const centerX = word.x + word.width / 2;
                    const centerY = word.y + word.height / 2;
                    return centerX >= 0 && centerX <= pageBox.pageWidth && centerY >= 0 && centerY <= pageBox.pageHeight;
                });
                return {
                    pageBox,
                    allWords,
                    visibleWords,
                };
            } finally {
                page.cleanup();
            }
        } finally {
            await task.destroy();
        }
    }

    async function readPdfjsTextOnlyFixture(name: string, pageNumber = 1) {
        const { readFileSync } = await import('node:fs');
        const { resolve } = await import('node:path');
        const { createPdfjsNodeDocumentOptions } = await import('@tests/helpers/pdfjsNodeOracleOptions');
        const pdfjs = await loadTestOnlyPdfjs();
        const path = resolve('tests/fixtures/browser/search', `${name}.pdf`);
        const task = pdfjs.getDocument({
            data: new Uint8Array(readFileSync(path)),
            ...createPdfjsNodeDocumentOptions(),
        });
        try {
            const page = await (await task.promise).getPage(pageNumber);
            const data = await extractBrowserSearchPageData(
                {
                    view: page.view,
                    getTextContent: (opts) => page.getTextContent(opts),
                    cleanup: () => page.cleanup(),
                },
                { includeWordBoxes: true },
            );
            return data;
        } finally {
            await task.destroy();
        }
    }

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

    async function extractRustSyntheticPage(stream: string, form?: string, cropBox = '[0 0 300 200]') {
        const { mkdtempSync, rmSync, writeFileSync } = await import('node:fs');
        const { tmpdir } = await import('node:os');
        const { join } = await import('node:path');
        const { readNativeTextPages } = await import('@electron/features/search/pdfTextExtraction');
        const bytes = onePagePdf(stream, form, cropBox);
        const dir = mkdtempSync(join(tmpdir(), 'evb-browser-search-rust-'));
        const pdfPath = join(dir, 'synthetic.pdf');
        writeFileSync(pdfPath, bytes);
        try {
            const [page] = await Array.fromAsync(readNativeTextPages(pdfPath, 'visible-search', [1]));
            return { bytes, data: await extractBrowserSearchPageData(page!, { includeWordBoxes: true }) };
        } finally {
            rmSync(dir, { recursive: true, force: true });
        }
    }

    it('matches public s2-crop-boundary.pdf canonical text and differential PDF.js operator geometry', async () => {
        const { resolve } = await import('node:path');
        const s2Path = resolve('tests/fixtures/pdf-text/s2-crop-boundary.pdf');

        const p1 = await readRustFixturePath(s2Path, 1, true);
        const p1Ref = await readPdfjsOperatorReference(s2Path, 1);
        expect(p1.data.text).toBe(p1.desktop);
        expect(p1.data.text).toBe('INSIDE_100\nX');
        expect(p1.data.pageWidth).toBeCloseTo(p1Ref.pageBox.pageWidth, 5);
        expect(p1.data.pageHeight).toBeCloseTo(p1Ref.pageBox.pageHeight, 5);
        expect(p1.data.words).toHaveLength(2);
        expect(p1Ref.visibleWords).toHaveLength(2);
        for (let index = 0; index < 2; index += 1) {
            expect(p1.data.words![index]!.text).toBe(p1Ref.visibleWords[index]!.text);
            expect(p1.data.words![index]!.x).toBeCloseTo(p1Ref.visibleWords[index]!.x, 4);
            expect(p1.data.words![index]!.y).toBeCloseTo(p1Ref.visibleWords[index]!.y, 4);
            expect(p1.data.words![index]!.width).toBeCloseTo(p1Ref.visibleWords[index]!.width, 4);
            expect(p1.data.words![index]!.height).toBeCloseTo(p1Ref.visibleWords[index]!.height, 4);
        }

        // Page 2 has a partially cropped leading glyph (`T` from `LEFT`) whose center falls
        // outside the CropBox, so word boxes decline cleanly and text-layer geometry takes over.
        const p2 = await readRustFixturePath(s2Path, 2, true);
        expect(p2.data.text).toBe(p2.desktop);
        expect(p2.data.text).toBe('T VISIBLE_275');
        expect(p2.data.words).toBeUndefined();
    });

    it('produces full-coverage monotonic word boxes aligned with PDF.js operator geometry on two-col-six-pitches.pdf', async () => {
        const { resolve } = await import('node:path');
        const fixturePath = resolve('tests/fixtures/pdf-text/two-col-six-pitches.pdf');
        const { data, desktop } = await readRustFixturePath(fixturePath, 1, true);
        const reference = await readPdfjsOperatorReference(fixturePath, 1);

        expect(data.text).toBe(desktop);
        expect(data.pageWidth).toBe(600);
        expect(data.pageHeight).toBe(800);
        expect(data.words).toHaveLength(reference.visibleWords.length);
        expect(data.words!.map((word) => word.text)).toEqual(reference.visibleWords.map((word) => word.text));
        for (let index = 0; index < reference.visibleWords.length; index += 1) {
            const actual = data.words![index]!;
            const expected = reference.visibleWords[index]!;
            expect(actual.y).toBeCloseTo(expected.y, 4);
            expect(actual.height).toBeCloseTo(expected.height, 4);
            // Word box overlaps the operator-list reference box horizontally along the same line.
            const overlap = Math.min(actual.x + actual.width, expected.x + expected.width) - Math.max(actual.x, expected.x);
            expect(overlap).toBeGreaterThan(0);
        }
    });

    it('keeps generated-text.pdf and forms.pdf visible text free of widget appearances while attaching valid visible word boxes', async () => {
        const { resolve } = await import('node:path');
        const generatedPath = resolve('tests/fixtures/electron/generated-text.pdf');
        const generated = await readRustFixturePath(generatedPath, 1, true);
        expect(generated.data.text).toBe('Hello Arabic world\nOther\nSome more text\nПервый');
        expect(generated.data.text).not.toContain('First text box');
        expect(generated.data.words?.map((word) => word.text)).toEqual([
            'Hello',
            'Arabic',
            'world',
            'Other',
            'Some',
            'more',
            'text',
            'Первый',
        ]);
        const cyrillicMatch = findPdfSearchMatches(generated.data.text, 'первый');
        expect(cyrillicMatch).toHaveLength(1);
        const cyrillicBoxes = collectSearchMatchWords(generated.data, cyrillicMatch[0]!.startOffset, cyrillicMatch[0]!.endOffset);
        expect(cyrillicBoxes).toHaveLength(1);
        expect(cyrillicBoxes![0]!.text).toBe('Первый');

        const formsPath = resolve('tests/fixtures/electron/pdf-preservation/forms.pdf');
        for (const pageNumber of [1, 2]) {
            const formPage = await readRustFixturePath(formsPath, pageNumber, true);
            expect(formPage.data).toEqual({ text: '' });
        }
    });

    it('retains a zero-advance accent in zero-mark.pdf with its exact native run box', async () => {
        const { data, desktop } = await readRustFixture('zero-mark');
        expect(data.text).toBe(desktop);
        expect(data.text).toBe('Cafe\u0301');
        expect(findPdfSearchMatches(data.text, 'café')).toEqual([
            {
                startOffset: 0,
                endOffset: 5,
            },
        ]);
        expect(findPdfSearchMatches(data.text, 'Cafe')).toEqual([]);
        expect(data.words).toEqual([{ text: 'Cafe\u0301', x: 100, y: 72, width: 48, height: 20 }]);
        expect(collectSearchMatchWords(data, 0, 5)).toEqual([{ text: 'Cafe\u0301', x: 100, y: 72, width: 48, height: 20 }]);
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
    ])('repairs painted foreign RTL page $page and declines word boxes', async ({ page, query }) => {
        const { data, desktop } = await readRustFixture('foreign-rtl', page);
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

    it.each(['vertical', 'mixed-vertical'])('uses text-layer geometry for %s writing', async (name) => {
        const { data, desktop } = await readRustFixture(name);
        const reference = await readPdfjsTextOnlyFixture(name);
        expect(data.text).toBe(reference.text);
        expect(desktop).toBe(reference.text);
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

    it('keeps canonical text and aligned word boxes when TJ moves back over a letter', async () => {
        const { data } = await extractRustSyntheticPage('BT /F1 10 Tf 1 0 0 1 10 170 Tm [(cafe) 556 (\\047s) -600 (menu)] TJ ET');

        expect(data.text).toBe('cafe ’s menu');
        expect(data.words?.map((word) => word.text)).toEqual(['cafe', '’s', 'menu']);
        expect(data.words![0]).toMatchObject({ x: 10, y: 20, height: 10 });
        expect(data.words![2]!.x).toBeGreaterThan(data.words![0]!.x);
    });

    it('splits words a wide TJ gap separates and keeps kerned letters together', async () => {
        const { data } = await extractRustSyntheticPage('BT /F1 10 Tf 1 0 0 1 10 170 Tm [(he) -40 (llo) -600 (world)] TJ ET');

        expect(data.text).toBe('hello world');
        expect(data.words?.map((word) => word.text)).toEqual(['hello', 'world']);
        expect(data.words![0]!.x).toBeCloseTo(10, 4);
        expect(data.words![1]!.x).toBeGreaterThan(data.words![0]!.x + data.words![0]!.width);
    });

    it('leaves out the words a CropBox hides', async () => {
        const { data } = await extractRustSyntheticPage(
            'BT /F1 10 Tf 1 0 0 1 10 170 Tm (visible) Tj 1 0 0 1 200 170 Tm (hidden) Tj ET',
            '',
            '[0 0 150 200]',
        );

        expect(data.text).toContain('visible');
        expect(data.text).not.toContain('hidden');
        expect(data.words?.map((word) => word.text)).toEqual(['visible']);
    });

    it('finds 0 Tz text without producing a phantom highlight rectangle', async () => {
        const { data } = await extractRustSyntheticPage('BT /F1 15 Tf 0 Tz 20 100 Td (ZERO-HSCALE) Tj ET');

        expect(data.text).toBe('ZERO-HSCALE');
        expect(findPdfSearchMatches(data.text, 'ZERO-HSCALE')).toEqual([
            {
                startOffset: 0,
                endOffset: 11,
            },
        ]);
        expect(data.words).toBeUndefined();
        expect(collectSearchMatchWords(data, 0, 11)).toBeUndefined();
    });

    it('restores the font size a graphics-state restore brings back', async () => {
        const { data, bytes } = await extractRustSyntheticPage(
            'BT /F1 10 Tf 1 0 0 1 10 170 Tm (A) Tj ET\nq\nBT /F1 20 Tf 1 0 0 1 10 130 Tm (B) Tj ET\nQ\nBT 1 0 0 1 10 90 Tm (C) Tj ET',
        );
        const reference = await readPdfjsOperatorReference(bytes, 1);
        const a = data.words!.find((word) => word.text === 'A')!;
        const c = data.words!.find((word) => word.text === 'C')!;

        expect(c.height).toBeCloseTo(a.height, 5);
        expect(data.words!.map(({ text, x, y, width, height }) => ({ text, x, y, width, height }))).toEqual(
            reference.visibleWords.map(({ text, x, y, width, height }) => ({
                text,
                x: expect.closeTo(x, 4),
                y: expect.closeTo(y, 4),
                width: expect.closeTo(width, 4),
                height: expect.closeTo(height, 4),
            })),
        );
    });

    it("places text a Form draws under the Form's matrix", async () => {
        const { data, bytes } = await extractRustSyntheticPage(
            'q /Fm1 Do Q BT /F1 10 Tf 1 0 0 1 10 170 Tm (outside) Tj ET',
            'BT /F1 10 Tf 1 0 0 1 10 20 Tm (inside) Tj ET',
        );
        const reference = await readPdfjsOperatorReference(bytes, 1);
        const inside = data.words!.find((word) => word.text === 'inside')!;
        const outside = data.words!.find((word) => word.text === 'outside')!;

        expect(inside.height).toBeCloseTo(outside.height * 2, 5);
        expect(inside.x).toBeGreaterThan(outside.x);
        const refInside = reference.visibleWords.find((word) => word.text === 'inside')!;
        expect(inside.x).toBeCloseTo(refInside.x, 4);
        expect(inside.y).toBeCloseTo(refInside.y, 4);
        expect(inside.width).toBeCloseTo(refInside.width, 4);
    });

    it('computes exact rotated horizontal word boxes matching the operator-list reference', async () => {
        const { data, bytes } = await extractRustSyntheticPage('BT /F1 10 Tf 0 1 -1 0 100 50 Tm (Rotated) Tj ET');
        const reference = await readPdfjsOperatorReference(bytes, 1);

        expect(data.text).toBe('Rotated');
        expect(data.words).toHaveLength(1);
        expect(reference.visibleWords).toHaveLength(1);
        expect(data.words![0]!.x).toBeCloseTo(reference.visibleWords[0]!.x, 4);
        expect(data.words![0]!.y).toBeCloseTo(reference.visibleWords[0]!.y, 4);
        expect(data.words![0]!.width).toBeCloseTo(reference.visibleWords[0]!.width, 4);
        expect(data.words![0]!.height).toBeCloseTo(reference.visibleWords[0]!.height, 4);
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
            if (job.kind === 'pdf-operation' && job.options?.operation === 'readPageSizesSidecar') {
                const sidecar = [
                    JSON.stringify({ format: 'evb-pdf-page-sizes', version: 1 }),
                    JSON.stringify({
                        pages: [1, 2, 3, 4, 5].map((pageNumber) => ({
                            pageNumber,
                            mediaXPoints: 0,
                            mediaYPoints: 0,
                            mediaWidthPoints: 612,
                            mediaHeightPoints: 792,
                            cropXPoints: pageNumber === 4 ? 20 : 0,
                            cropYPoints: pageNumber === 4 ? 20 : 0,
                            cropWidthPoints: pageNumber === 4 ? 500 : 612,
                            cropHeightPoints: pageNumber === 4 ? 700 : 792,
                        })),
                    }),
                ].join('\n');
                const sidecarBytes = new TextEncoder().encode(`${sidecar}\n`);
                return {
                    output: new Blob([sidecarBytes]),
                    report: {
                        pageCount: 5,
                        bytes: sidecarBytes.byteLength,
                        appended: false,
                        data: null,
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
        // (b) Crop geometry was queried once for the document via sidecar, never once per page.
        expect(
            engineRun.mock.calls.filter(([job]) => job.kind === 'pdf-operation' && job.options?.operation === 'readPageSizesSidecar'),
        ).toHaveLength(1);
        expect(
            engineRun.mock.calls.filter(([job]) => job.kind === 'pdf-operation' && job.options?.operation === 'getPageGeometry'),
        ).toHaveLength(0);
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
