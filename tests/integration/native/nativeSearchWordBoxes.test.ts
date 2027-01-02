import { describe, expect, it } from 'vitest';
import { extractPdfDocumentText, readNativeTextPages } from '@tests/helpers/enginePdf';
import { collectSearchMatchWords, findPdfSearchMatches } from '@pdf-core';
import { extractBrowserSearchPageData } from '@app/platform/browser-api/extractBrowserSearchPageText';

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
        const desktop = await extractPdfDocumentText(path);
        const [page] = await readNativeTextPages(path, 'visible-search', [pageNumber]);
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
                    getTextContent: (opts) =>
                        page.getTextContent({
                            ...(opts?.includeMarkedContent !== undefined
                                ? { includeMarkedContent: opts.includeMarkedContent }
                                : {}),
                            ...(opts?.disableNormalization !== undefined
                                ? { disableNormalization: opts.disableNormalization }
                                : {}),
                        }),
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
        const bytes = onePagePdf(stream, form, cropBox);
        const dir = mkdtempSync(join(tmpdir(), 'evb-browser-search-rust-'));
        const pdfPath = join(dir, 'synthetic.pdf');
        writeFileSync(pdfPath, bytes);
        try {
            const [page] = await readNativeTextPages(pdfPath, 'visible-search', [1]);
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
