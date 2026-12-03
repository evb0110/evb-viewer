import '@electron/features/search/domPolyfill';
import {createHash} from 'node:crypto';
import {readFileSync} from 'node:fs';
import {resolve} from 'node:path';
import {DOMMatrix, ImageData, Path2D, createCanvas} from '@napi-rs/canvas';
import {describe, expect, it, vi} from 'vitest';
import {getDocument, OPS} from 'pdfjs-dist/legacy/build/pdf.mjs';
import {createPdfjsNodeDocumentOptions} from '@electron/features/search/pdfjsPageTexts';
import {readPdfjsPageText, resolvePdfjsPageCropStatus, type IPdfjsPageTextSource} from '@pdf-core/pdfjsPageText';
import {canAttachOperatorWordsToCanonicalText} from '@pdf-core/pdfjsTextGeometry';
import {assembleSearchablePageTextItems} from '@pdf-core/pdfSearchAlgorithms';
import {mergePositionedPdfjsGlyphItems, type IPdfjsTextItem} from '@pdf-core/pdfjsTextItems';

function sha256Hex(value: string | Uint8Array): string {
    return createHash('sha256').update(value).digest('hex');
}

function buildSyntheticPdf({
    catalogExtra = '',
    pageExtra = '/MediaBox [0 0 612 792]',
    fontBase = '/Courier',
    resourcesExtra = '',
    content = '',
    extraObjects = [],
}: {
    catalogExtra?: string;
    pageExtra?: string;
    fontBase?: string;
    resourcesExtra?: string;
    content?: string;
    extraObjects?: string[];
}) {
    const objects = [
        `1 0 obj\n<< /Type /Catalog /Pages 2 0 R ${catalogExtra} >>\nendobj\n`,
        '2 0 obj\n<< /Type /Pages /Kids [3 0 R] /Count 1 >>\nendobj\n',
        `3 0 obj\n<< /Type /Page /Parent 2 0 R ${pageExtra} /Resources << /Font << /F1 5 0 R >> ${resourcesExtra} >> /Contents 4 0 R >>\nendobj\n`,
        `4 0 obj\n<< /Length ${content.length} >>\nstream\n${content}\nendstream\nendobj\n`,
        `5 0 obj\n<< /Type /Font /Subtype /Type1 /BaseFont ${fontBase} >>\nendobj\n`,
        ...extraObjects,
    ];
    let pdf = '%PDF-1.5\n';
    const offsets = [0];
    for (const obj of objects) {
        offsets.push(pdf.length);
        pdf += obj;
    }
    const xrefOffset = pdf.length;
    pdf += `xref\n0 ${offsets.length}\n0000000000 65535 f \n`;
    for (let index = 1; index < offsets.length; index += 1) {
        pdf += `${String(offsets[index]).padStart(10, '0')} 00000 n \n`;
    }
    pdf += `trailer\n<< /Size ${offsets.length} /Root 1 0 R >>\nstartxref\n${xrefOffset}\n%%EOF\n`;
    return new Uint8Array(Array.from(pdf, (ch) => ch.charCodeAt(0) & 0xff));
}

async function openFixtureDocument(relativePath: string) {
    const absolutePath = resolve(process.cwd(), relativePath);
    const loadingTask = getDocument({
        url: absolutePath,
        disableAutoFetch: true,
        disableStream: true,
        ...createPdfjsNodeDocumentOptions(),
    });
    const doc = await loadingTask.promise;
    return {
        doc,
        destroy: () => loadingTask.destroy(),
    };
}

describe('P2-03 catalog reading order, tagged-table veto, and canonical visible projections', () => {
    it('reorders six two-column pitches (10 to 16 pt) into authored A-then-B column sequence', async () => {
        const {doc, destroy} = await openFixtureDocument('tests/fixtures/pdf-text/two-col-six-pitches.pdf');
        try {
            expect(doc.numPages).toBe(6);
            const expectedLines = [
                ...Array.from({length: 12}, (_, index) => `A${String(index + 1).padStart(2, '0')} The author writes a full sentence.`),
                ...Array.from({length: 12}, (_, index) => `B${String(index + 1).padStart(2, '0')} The author writes a full sentence.`),
            ].join('\n');

            for (let pageNumber = 1; pageNumber <= 6; pageNumber += 1) {
                const page = await doc.getPage(pageNumber);
                const result = await readPdfjsPageText(page as unknown as IPdfjsPageTextSource, {purpose: 'catalog'});
                expect(result, `pitch page ${pageNumber}`).toEqual({
                    status: 'available',
                    text: expectedLines,
                });
                page.cleanup();
            }
        } finally {
            await destroy();
        }
    });

    it('reorders two- and three-column bands with title, caption, and footnote while keeping the 5-row numeric table row-paired', async () => {
        const {doc, destroy} = await openFixtureDocument('tests/fixtures/pdf-text/layout-bands.pdf');
        try {
            expect(doc.numPages).toBe(3);

            for (const [pageNumber, columnCount] of [
                [1, 2],
                [2, 3],
            ] as const) {
                const page = await doc.getPage(pageNumber);
                const result = await readPdfjsPageText(page as unknown as IPdfjsPageTextSource, {purpose: 'catalog'});
                const expectedBody = Array.from({length: columnCount}, (_, col) =>
                    Array.from(
                        {length: 12},
                        (_, row) => `${String.fromCharCode(65 + col)}${String(row + 1).padStart(2, '0')} with several words here.`,
                    ),
                ).flat();
                const expectedText = [
                    'Research on reading order',
                    ...expectedBody,
                    'Figure 1. Caption describes the complete diagram.',
                    '1. Author footnote at bottom.',
                ].join('\n');
                expect(result, `${columnCount}-col layout page`).toEqual({
                    status: 'available',
                    text: expectedText,
                });
                page.cleanup();
            }

            // 5-row numeric table stays row-paired (not reordered).
            const numericPage = await doc.getPage(3);
            const numericSpy = vi.spyOn(numericPage, 'getStructTree');
            const numericResult = await readPdfjsPageText(numericPage as unknown as IPdfjsPageTextSource, {purpose: 'catalog'});
            expect(numericResult).toEqual({
                status: 'available',
                text: ['Species Count Year', 'Oak 14 2024', 'Pine 22 2025', 'Ash 15 2026', 'Elm 11 2027'].join('\n'),
            });
            // Pages with no admitted band never pay for getStructTree().
            expect(numericSpy).not.toHaveBeenCalled();
            numericPage.cleanup();
        } finally {
            await destroy();
        }
    });

    it('preserves 12-row ActualText ligatures and bidi runs, 5 pt staggered columns, and untagged vs tagged prose table semantics (D12)', async () => {
        const adversarial = await openFixtureDocument('tests/fixtures/pdf-text/adversarial-columns.pdf');
        try {
            // Page 1: 12 rows with touching (o) + /ActualText (ffi) + (ce) and logical 123 עולם abc.
            const p1 = await adversarial.doc.getPage(1);
            const r1 = await readPdfjsPageText(p1 as unknown as IPdfjsPageTextSource, {purpose: 'catalog'});
            expect(r1).toEqual({
                status: 'available',
                text: [
                    ...Array.from({length: 12}, (_, index) => `A${String(index + 1).padStart(2, '0')} at the office again`),
                    ...Array.from({length: 12}, (_, index) => `B${String(index + 1).padStart(2, '0')} says these words 123 עולם abc`),
                ].join('\n'),
            });
            p1.cleanup();

            // Page 2: 5 pt staggered two-column prose.
            const p2 = await adversarial.doc.getPage(2);
            const r2 = await readPdfjsPageText(p2 as unknown as IPdfjsPageTextSource, {purpose: 'catalog'});
            expect(r2).toEqual({
                status: 'available',
                text: [
                    ...Array.from({length: 12}, (_, index) => `A${String(index + 1).padStart(2, '0')} The author writes a full sentence.`),
                    ...Array.from({length: 12}, (_, index) => `B${String(index + 1).padStart(2, '0')} The author writes a full sentence.`),
                ].join('\n'),
            });
            p2.cleanup();

            // Page 3: untagged prose table emits column-major (D12).
            const p3 = await adversarial.doc.getPage(3);
            const r3 = await readPdfjsPageText(p3 as unknown as IPdfjsPageTextSource, {purpose: 'catalog'});
            expect(r3).toEqual({
                status: 'available',
                text: [
                    ...Array.from({length: 12}, () => 'Approval condition includes prior consent'),
                    ...Array.from({length: 12}, () => 'Review response requires signed notice'),
                ].join('\n'),
            });
            p3.cleanup();
        } finally {
            await adversarial.destroy();
        }

        // Tagged copy of the exact same prose table emits row-major via D12 tagged-table veto.
        const tagged = await openFixtureDocument('tests/fixtures/pdf-text/tagged-prose-table.pdf');
        try {
            const page = await tagged.doc.getPage(1);
            const result = await readPdfjsPageText(page as unknown as IPdfjsPageTextSource, {purpose: 'catalog'});
            expect(result).toEqual({
                status: 'available',
                text: Array.from(
                    {length: 12},
                    () => 'Approval condition includes prior consent Review response requires signed notice',
                ).join('\n'),
            });
            page.cleanup();
        } finally {
            await tagged.destroy();
        }
    });

    it('pins generated-text.pdf intact catalog text and keeps forms.pdf visible text empty with and without OPS (D13, D14)', async () => {
        const generated = await openFixtureDocument('tests/fixtures/electron/generated-text.pdf');
        try {
            const page = await generated.doc.getPage(1);
            const catalog = await readPdfjsPageText(page as unknown as IPdfjsPageTextSource, {purpose: 'catalog'});
            const visibleNoOps = await readPdfjsPageText(page as unknown as IPdfjsPageTextSource, {purpose: 'visible-search'});
            const visibleWithOps = await readPdfjsPageText(page as unknown as IPdfjsPageTextSource, {
                purpose: 'visible-search',
                ops: OPS,
            });
            expect(catalog.status).toBe('available');
            if (catalog.status === 'available') {
                expect(catalog.text).toContain('Первый\nFirst text box');
            }
            expect(visibleNoOps).toEqual({
                status: 'available',
                text: 'Hello Arabic world\nOther\nSome more text\nПервый',
            });
            // D14: operator path never appends widget appearance text or diverges from canonical visible text.
            expect(visibleWithOps).toEqual(visibleNoOps);
            page.cleanup();
        } finally {
            await generated.destroy();
        }

        const forms = await openFixtureDocument('tests/fixtures/electron/pdf-preservation/forms.pdf');
        try {
            expect(forms.doc.numPages).toBe(2);
            for (const pageNumber of [1, 2]) {
                const page = await forms.doc.getPage(pageNumber);
                const visibleNoOps = await readPdfjsPageText(page as unknown as IPdfjsPageTextSource, {purpose: 'visible-search'});
                const visibleWithOps = await readPdfjsPageText(page as unknown as IPdfjsPageTextSource, {
                    purpose: 'visible-search',
                    ops: OPS,
                });
                expect(visibleNoOps, `forms.pdf page ${pageNumber} without OPS`).toEqual({
                    status: 'available',
                    text: '',
                });
                expect(visibleWithOps, `forms.pdf page ${pageNumber} with OPS`).toEqual({
                    status: 'available',
                    text: '',
                });
                page.cleanup();
            }
        } finally {
            await forms.destroy();
        }
    });

    it('matches exact S2 crop-boundary literals and exact D15 crop classification on all four fractional edges', async () => {
        const s2Bytes = readFileSync(resolve(process.cwd(), 'tests/fixtures/pdf-text/s2-crop-boundary.pdf'));
        expect(sha256Hex(s2Bytes)).toBe('59b1558e587a7acae73709436c688773d936f6642c4306b3aac919d346704e6c');

        const s2 = await openFixtureDocument('tests/fixtures/pdf-text/s2-crop-boundary.pdf');
        try {
            const p1 = await s2.doc.getPage(1);
            const p1NoOps = await readPdfjsPageText(p1 as unknown as IPdfjsPageTextSource, {purpose: 'visible-search'});
            const p1WithOps = await readPdfjsPageText(p1 as unknown as IPdfjsPageTextSource, {purpose: 'visible-search', ops: OPS});
            expect(p1NoOps.status).toBe('available');
            expect(p1WithOps.status).toBe('available');
            if (p1NoOps.status === 'available' && p1WithOps.status === 'available') {
                expect(p1NoOps.text).toBe('INSIDE_100\nX');
                expect(p1WithOps.text).toBe('INSIDE_100\nX');
                expect(p1NoOps.text).not.toContain('OUTSIDE_100');
                expect(p1WithOps.words?.map((w) => w.text)).toEqual(['INSIDE_100', 'X']);
            }
            p1.cleanup();

            const p2 = await s2.doc.getPage(2);
            const p2NoOps = await readPdfjsPageText(p2 as unknown as IPdfjsPageTextSource, {purpose: 'visible-search'});
            const p2WithOps = await readPdfjsPageText(p2 as unknown as IPdfjsPageTextSource, {purpose: 'visible-search', ops: OPS});
            expect(p2NoOps.status).toBe('available');
            expect(p2WithOps.status).toBe('available');
            if (p2NoOps.status === 'available' && p2WithOps.status === 'available') {
                expect(p2NoOps.text).toBe('T VISIBLE_275');
                expect(p2WithOps.text).toBe('T VISIBLE_275');
                expect(p2NoOps.text).not.toContain('LEFT');
            }
            p2.cleanup();
        } finally {
            await s2.destroy();
        }

        // MediaBox 100.75 vs CropBox 100.499 and all four fractional edges.
        expect(resolvePdfjsPageCropStatus({x: 0, y: 0, width: 100.75, height: 200}, {x: 0, y: 0, width: 100.499, height: 200})).toBe(
            'cropped',
        );
        expect(resolvePdfjsPageCropStatus({x: 0, y: 0, width: 100, height: 200}, {x: 0.001, y: 0, width: 99.999, height: 200})).toBe(
            'cropped',
        );
        expect(resolvePdfjsPageCropStatus({x: 0, y: 0, width: 100, height: 200}, {x: 0, y: 0.001, width: 100, height: 199.999})).toBe(
            'cropped',
        );
        expect(resolvePdfjsPageCropStatus({x: 0, y: 0, width: 100, height: 200}, {x: 0, y: 0, width: 99.999, height: 200})).toBe('cropped');
        expect(resolvePdfjsPageCropStatus({x: 0, y: 0, width: 100, height: 200}, {x: 0, y: 0, width: 100, height: 199.999})).toBe(
            'cropped',
        );
    });

    it('keeps catalog output byte-identical across the RTL, ligature, vertical, and rotated corpus', async () => {
        const expectedDigests: ReadonlyArray<[string, readonly string[]]> = [
            ['tests/fixtures/browser/search/foreign-rtl.pdf', ['bf234437d2b8', 'a18835d7699a']],
            ['tests/fixtures/electron/semtext/search.pdf', ['aa7df5eedbe6', 'aa7df5eedbe6']],
            ['tests/fixtures/electron/search/mixed-ligature-dictionary.pdf', ['30746a31aca6', '30746a31aca6']],
            ['tests/fixtures/browser/search/vertical.pdf', ['dc7b928ee0ed']],
            ['tests/fixtures/browser/search/mixed-vertical.pdf', ['ced954dd74f9']],
            ['tests/fixtures/browser/search/rotated-horizontal.pdf', ['69b273a2e991']],
        ];

        for (const [fixturePath, pagePrefixes] of expectedDigests) {
            const {doc, destroy} = await openFixtureDocument(fixturePath);
            try {
                expect(doc.numPages, fixturePath).toBe(pagePrefixes.length);
                for (let pageNumber = 1; pageNumber <= doc.numPages; pageNumber += 1) {
                    const page = await doc.getPage(pageNumber);
                    const structSpy = vi.spyOn(page, 'getStructTree');
                    const result = await readPdfjsPageText(page as unknown as IPdfjsPageTextSource, {purpose: 'catalog'});
                    expect(result.status, `${fixturePath} p${pageNumber}`).toBe('available');
                    if (result.status === 'available') {
                        expect(sha256Hex(result.text).slice(0, 12), `${fixturePath} p${pageNumber}`).toBe(pagePrefixes[pageNumber - 1]);
                    }
                    expect(structSpy, `${fixturePath} p${pageNumber} should not query structTree`).not.toHaveBeenCalled();
                    page.cleanup();
                }
            } finally {
                await destroy();
            }
        }
    });

    it('matches whole-array assembly across 256-item flush boundaries, including RTL mark repair and rejected-item EOL carry', async () => {
        const items: Array<{
            str: string;
            dir: string;
            transform: number[];
            width: number;
            height: number;
            fontName: string;
            hasEOL: boolean;
        }> = [];
        for (let index = 0; index < 320; index += 1) {
            const y = 780 - Math.floor(index / 4) * 10;
            // Place mirrored RTL pair spanning the 256-item boundary (indices 255..258).
            if (index === 255) {
                items.push({
                    str: '\u05B7\u05D4',
                    dir: 'rtl',
                    transform: [-10, 0, 0, 10, 90, y],
                    width: 10,
                    height: 10,
                    fontName: 'f1',
                    hasEOL: false,
                });
                items.push({str: ' ', dir: 'rtl', transform: [10, 0, 0, 10, 80, y], width: 2, height: 10, fontName: 'f1', hasEOL: false});
                items.push({
                    str: '\u05B0\u05E7',
                    dir: 'rtl',
                    transform: [-10, 0, 0, 10, 79, y],
                    width: 10,
                    height: 10,
                    fontName: 'f1',
                    hasEOL: false,
                });
                // Add an out-of-box rejected item right after the flush boundary carrying hasEOL: true.
                items.push({
                    str: 'CLIPPED',
                    dir: 'ltr',
                    transform: [10, 0, 0, 10, 900, y],
                    width: 40,
                    height: 10,
                    fontName: 'f1',
                    hasEOL: true,
                });
            } else {
                items.push({
                    str: `word${index}`,
                    dir: 'ltr',
                    transform: [10, 0, 0, 10, 10 + (index % 4) * 50, y],
                    width: 30,
                    height: 10,
                    fontName: 'f1',
                    hasEOL: index % 4 === 3,
                });
            }
        }

        const page: IPdfjsPageTextSource = {
            view: [0, 0, 300, 800],
            getTextContent: async () => ({
                items,
                styles: {f1: {fontFamily: 'sans-serif', vertical: false, ascent: 0.8, descent: -0.2}},
            }),
        };

        const streamed = await readPdfjsPageText(page, {purpose: 'visible-search'});
        expect(streamed.status).toBe('available');

        // Build reference via full unbounded array path.
        const visibleItems: IPdfjsTextItem[] = [];
        for (const item of items) {
            if (item.str === 'CLIPPED') {
                if (item.hasEOL && visibleItems.length > 0) {
                    visibleItems[visibleItems.length - 1]!.separatorAfter = 'line';
                }
                continue;
            }
            visibleItems.push({
                text: item.str,
                dir: item.dir,
                separatorAfter: item.hasEOL ? 'line' : 'none',
                transform: item.transform,
                width: item.width,
                fontName: item.fontName,
            });
        }
        const expectedVisible = assembleSearchablePageTextItems(mergePositionedPdfjsGlyphItems(visibleItems)).text;
        expect(streamed).toEqual({
            status: 'available',
            text: expectedVisible,
            croppedText: true,
        });
        expect(expectedVisible).toContain('\u05D4\u05B7\u05E7\u05B0\n');
    });

    it('validates complete monotonic operator word mapping and recovers missing explicit spaces once in shared projection (D14)', async () => {
        const box = (text: string) => ({text, x: 10, y: 10, width: 20, height: 10});
        expect(canAttachOperatorWordsToCanonicalText('', [box('VISIBLE')])).toBe(false);
        expect(canAttachOperatorWordsToCanonicalText('Alpha', [box('Alpha'), box('Extra')])).toBe(false);
        expect(canAttachOperatorWordsToCanonicalText('Alpha Beta', [box('Alpha')])).toBe(false);
        expect(canAttachOperatorWordsToCanonicalText('Alpha Beta', [box('Beta'), box('Alpha')])).toBe(false);
        expect(canAttachOperatorWordsToCanonicalText('Alpha\nBeta', [box('Alpha'), box('Beta')])).toBe(true);
        expect(canAttachOperatorWordsToCanonicalText('Alpha  Beta', [box('Alpha'), box('Beta')])).toBe(true);

        // Missing explicit space between positioned words (including an intervening empty item) is recovered once in the shared projection.
        const page: IPdfjsPageTextSource = {
            view: [0, 0, 300, 200],
            getTextContent: async () => ({
                items: [
                    {str: 'Alpha', dir: 'ltr', transform: [10, 0, 0, 10, 10, 100], width: 25, height: 10, hasEOL: false},
                    {str: '', dir: 'ltr', transform: [10, 0, 0, 10, 35, 100], width: 0, height: 10, hasEOL: false},
                    {str: 'Beta', dir: 'ltr', transform: [10, 0, 0, 10, 50, 100], width: 20, height: 10, hasEOL: false},
                ],
                styles: {},
            }),
        };
        expect(await readPdfjsPageText(page, {purpose: 'visible-search'})).toEqual({
            status: 'available',
            text: 'Alpha Beta',
        });
    });

    it('keeps canvas render pixels byte-identical across render-after-text, text-after-render, and simultaneous extraction on one document', async () => {
        Object.assign(globalThis, {DOMMatrix, ImageData, Path2D});

        async function renderPixels(page: Awaited<ReturnType<Awaited<ReturnType<typeof getDocument>['promise']>['getPage']>>) {
            const viewport = page.getViewport({scale: 1});
            const canvas = createCanvas(Math.ceil(viewport.width), Math.ceil(viewport.height));
            const context = canvas.getContext('2d');
            await page.render({
                canvas: canvas as unknown as HTMLCanvasElement,
                canvasContext: context as unknown as CanvasRenderingContext2D,
                viewport,
            }).promise;
            const imageData = context.getImageData(0, 0, canvas.width, canvas.height);
            return sha256Hex(new Uint8Array(imageData.data.buffer, imageData.data.byteOffset, imageData.data.byteLength));
        }

        const fixture = 'tests/fixtures/electron/generated-text.pdf';

        // 1. Fresh baseline render only.
        const baselineDoc = await openFixtureDocument(fixture);
        let baselinePixelHash = '';
        try {
            const page = await baselineDoc.doc.getPage(1);
            baselinePixelHash = await renderPixels(page);
            page.cleanup();
        } finally {
            await baselineDoc.destroy();
        }

        // 2. Render after text extraction on one document.
        const afterTextDoc = await openFixtureDocument(fixture);
        try {
            const page = await afterTextDoc.doc.getPage(1);
            const catalog = await readPdfjsPageText(page as unknown as IPdfjsPageTextSource, {purpose: 'catalog'});
            const visible = await readPdfjsPageText(page as unknown as IPdfjsPageTextSource, {purpose: 'visible-search'});
            expect(catalog.status).toBe('available');
            expect(visible.status).toBe('available');
            expect(await renderPixels(page)).toBe(baselinePixelHash);
            page.cleanup();
        } finally {
            await afterTextDoc.destroy();
        }

        // 3. Text after render, followed by another render on the same document.
        const textAfterRenderDoc = await openFixtureDocument(fixture);
        try {
            const page = await textAfterRenderDoc.doc.getPage(1);
            expect(await renderPixels(page)).toBe(baselinePixelHash);
            const catalog = await readPdfjsPageText(page as unknown as IPdfjsPageTextSource, {purpose: 'catalog'});
            expect(catalog.status).toBe('available');
            expect(await renderPixels(page)).toBe(baselinePixelHash);
            page.cleanup();
        } finally {
            await textAfterRenderDoc.destroy();
        }

        // 4. Simultaneous render + catalog + visible-search on one document.
        const simultaneousDoc = await openFixtureDocument(fixture);
        try {
            const page = await simultaneousDoc.doc.getPage(1);
            const [pixelHash, catalog, visible] = await Promise.all([
                renderPixels(page),
                readPdfjsPageText(page as unknown as IPdfjsPageTextSource, {purpose: 'catalog'}),
                readPdfjsPageText(page as unknown as IPdfjsPageTextSource, {purpose: 'visible-search'}),
            ]);
            expect(pixelHash).toBe(baselinePixelHash);
            expect(catalog.status).toBe('available');
            expect(visible.status).toBe('available');
            page.cleanup();
        } finally {
            await simultaneousDoc.destroy();
        }
    });

    it('S2: fires D12 tagged-table veto when BDC operators reference indirect named /Properties resources', async () => {
        const rows = [
            ['Approval condition includes prior consent', 'Review response requires signed notice'],
            ['Contract amendment requires written notice', 'Delivery schedule follows agreed terms'],
            ['Payment obligation remains strictly active', 'Service commitment covers every region'],
            ['Warranty statement applies across models', 'Support directive governs field repairs'],
        ];
        // Objects:
        // 6: StructTreeRoot, 7: ParentTree, 8: Table, 9..12: TR, 13..20: TD, 21..28: indirect /Properties MCID dicts.
        const contentLines: string[] = [];
        const propEntries: string[] = [];
        const extraObjects: string[] = [];
        const trRefs: string[] = [];
        const tdRefsByRow: string[][] = [];
        const parentTreeNums: string[] = [];

        let mcid = 0;
        for (let rowIndex = 0; rowIndex < rows.length; rowIndex += 1) {
            const y = 720 - rowIndex * 16;
            const trObjNum = 9 + rowIndex;
            trRefs.push(`${trObjNum} 0 R`);
            const rowTdRefs: string[] = [];
            for (let colIndex = 0; colIndex < 2; colIndex += 1) {
                const tdObjNum = 13 + mcid;
                const propObjNum = 21 + mcid;
                const propName = `MC${mcid}`;
                const x = colIndex === 0 ? 40 : 320;
                contentLines.push(`/TD /${propName} BDC BT /F1 10 Tf 1 0 0 1 ${x} ${y} Tm (${rows[rowIndex]![colIndex]}) Tj ET EMC`);
                propEntries.push(`/${propName} ${propObjNum} 0 R`);
                rowTdRefs.push(`${tdObjNum} 0 R`);
                parentTreeNums.push(`${tdObjNum} 0 R`);
                mcid += 1;
            }
            tdRefsByRow.push(rowTdRefs);
        }

        extraObjects.push('6 0 obj\n<< /Type /StructTreeRoot /K [8 0 R] /ParentTree 7 0 R >>\nendobj\n');
        extraObjects.push(`7 0 obj\n<< /Nums [0 [${parentTreeNums.join(' ')}]] >>\nendobj\n`);
        extraObjects.push(`8 0 obj\n<< /Type /StructElem /S /Table /P 6 0 R /K [${trRefs.join(' ')}] >>\nendobj\n`);
        for (let rowIndex = 0; rowIndex < rows.length; rowIndex += 1) {
            extraObjects.push(
                `${9 + rowIndex} 0 obj\n<< /Type /StructElem /S /TR /P 8 0 R /K [${tdRefsByRow[rowIndex]!.join(' ')}] >>\nendobj\n`,
            );
        }
        for (let index = 0; index < rows.length * 2; index += 1) {
            const trObjNum = 9 + Math.floor(index / 2);
            extraObjects.push(`${13 + index} 0 obj\n<< /Type /StructElem /S /TD /P ${trObjNum} 0 R /Pg 3 0 R /K ${index} >>\nendobj\n`);
        }
        for (let index = 0; index < rows.length * 2; index += 1) {
            extraObjects.push(`${21 + index} 0 obj\n<< /MCID ${index} >>\nendobj\n`);
        }

        const pdfBytes = buildSyntheticPdf({
            catalogExtra: '/StructTreeRoot 6 0 R',
            pageExtra: '/MediaBox [0 0 612 792] /StructParents 0',
            fontBase: '/Helvetica',
            resourcesExtra: `/Properties << ${propEntries.join(' ')} >>`,
            content: contentLines.join('\n'),
            extraObjects,
        });

        const loadingTask = getDocument({data: pdfBytes, useWorkerFetch: false, stopAtErrors: true});
        try {
            const doc = await loadingTask.promise;
            const page = await doc.getPage(1);

            // Confirm PDF.js resolves named /Properties MCIDs identically to inline /MCID dicts.
            const marked = await page.getTextContent({includeMarkedContent: true});
            const resolvedIds = marked.items
                .filter((item) => 'type' in item && item.type === 'beginMarkedContentProps')
                .map((item) => ('id' in item ? item.id : null));
            expect(resolvedIds.length).toBe(8);
            expect(resolvedIds.every((id) => typeof id === 'string' && /_mc\d+$/u.test(id))).toBe(true);

            // D12 veto fires: tagged table stays row-major instead of reordering column-major.
            const result = await readPdfjsPageText(page as unknown as IPdfjsPageTextSource, {purpose: 'catalog'});
            expect(result).toEqual({
                status: 'available',
                text: rows.map(([left, right]) => `${left} ${right}`).join('\n'),
            });
            page.cleanup();
        } finally {
            await loadingTask.destroy();
        }
    });

    it('S3: reorders a 4-row 1-column tagged table beside untagged prose column-major while keeping a true multi-column tagged table row-major', async () => {
        const leftRows = [
            'L1 alpha beta gamma delta',
            'L2 alpha beta gamma delta',
            'L3 alpha beta gamma delta',
            'L4 alpha beta gamma delta',
        ];
        const rightRows = [
            'R1 first second third fourth',
            'R2 first second third fourth',
            'R3 first second third fourth',
            'R4 first second third fourth',
        ];

        // 1-column tagged Table on the left (MCIDs 0..3) beside untagged prose on the right.
        const contentLines: string[] = [];
        const trRefs: string[] = [];
        const parentTreeNums: string[] = [];
        const extraObjects: string[] = [];
        for (let rowIndex = 0; rowIndex < 4; rowIndex += 1) {
            const y = 720 - rowIndex * 16;
            const trObjNum = 9 + rowIndex;
            const tdObjNum = 13 + rowIndex;
            contentLines.push(
                `/TD << /MCID ${rowIndex} >> BDC BT /F1 10 Tf 1 0 0 1 40 ${y} Tm (${leftRows[rowIndex]}) Tj ET EMC`,
                `BT /F1 10 Tf 1 0 0 1 320 ${y} Tm (${rightRows[rowIndex]}) Tj ET`,
            );
            trRefs.push(`${trObjNum} 0 R`);
            parentTreeNums.push(`${tdObjNum} 0 R`);
        }
        extraObjects.push('6 0 obj\n<< /Type /StructTreeRoot /K [8 0 R] /ParentTree 7 0 R >>\nendobj\n');
        extraObjects.push(`7 0 obj\n<< /Nums [0 [${parentTreeNums.join(' ')}]] >>\nendobj\n`);
        extraObjects.push(`8 0 obj\n<< /Type /StructElem /S /Table /P 6 0 R /K [${trRefs.join(' ')}] >>\nendobj\n`);
        for (let rowIndex = 0; rowIndex < 4; rowIndex += 1) {
            extraObjects.push(`${9 + rowIndex} 0 obj\n<< /Type /StructElem /S /TR /P 8 0 R /K [${13 + rowIndex} 0 R] >>\nendobj\n`);
        }
        for (let rowIndex = 0; rowIndex < 4; rowIndex += 1) {
            extraObjects.push(
                `${13 + rowIndex} 0 obj\n<< /Type /StructElem /S /TD /P ${9 + rowIndex} 0 R /Pg 3 0 R /K ${rowIndex} >>\nendobj\n`,
            );
        }

        const oneColTableBesideProse = buildSyntheticPdf({
            catalogExtra: '/StructTreeRoot 6 0 R',
            pageExtra: '/MediaBox [0 0 612 792] /StructParents 0',
            fontBase: '/Helvetica',
            content: contentLines.join('\n'),
            extraObjects,
        });

        const loadingTask = getDocument({data: oneColTableBesideProse, useWorkerFetch: false, stopAtErrors: true});
        try {
            const doc = await loadingTask.promise;
            const page = await doc.getPage(1);
            const result = await readPdfjsPageText(page as unknown as IPdfjsPageTextSource, {purpose: 'catalog'});
            expect(result).toEqual({
                status: 'available',
                text: [...leftRows, ...rightRows].join('\n'),
            });
            page.cleanup();
        } finally {
            await loadingTask.destroy();
        }

        // Two separate 1-column tagged Tables side-by-side also must not combine across Table identities to veto the band.
        const twoSeparateTablesContent: string[] = [];
        const leftTrRefs: string[] = [];
        const rightTrRefs: string[] = [];
        const separateParentNums: string[] = [];
        const separateExtra: string[] = [];
        for (let rowIndex = 0; rowIndex < 4; rowIndex += 1) {
            const y = 720 - rowIndex * 16;
            const leftMcid = rowIndex * 2;
            const rightMcid = rowIndex * 2 + 1;
            const leftTr = 10 + rowIndex;
            const rightTr = 14 + rowIndex;
            const leftTd = 18 + leftMcid;
            const rightTd = 18 + rightMcid;
            twoSeparateTablesContent.push(
                `/TD << /MCID ${leftMcid} >> BDC BT /F1 10 Tf 1 0 0 1 40 ${y} Tm (${leftRows[rowIndex]}) Tj ET EMC`,
                `/TD << /MCID ${rightMcid} >> BDC BT /F1 10 Tf 1 0 0 1 320 ${y} Tm (${rightRows[rowIndex]}) Tj ET EMC`,
            );
            leftTrRefs.push(`${leftTr} 0 R`);
            rightTrRefs.push(`${rightTr} 0 R`);
            separateParentNums.push(`${leftTd} 0 R`, `${rightTd} 0 R`);
        }
        separateExtra.push('6 0 obj\n<< /Type /StructTreeRoot /K [8 0 R 9 0 R] /ParentTree 7 0 R >>\nendobj\n');
        separateExtra.push(`7 0 obj\n<< /Nums [0 [${separateParentNums.join(' ')}]] >>\nendobj\n`);
        separateExtra.push(`8 0 obj\n<< /Type /StructElem /S /Table /P 6 0 R /K [${leftTrRefs.join(' ')}] >>\nendobj\n`);
        separateExtra.push(`9 0 obj\n<< /Type /StructElem /S /Table /P 6 0 R /K [${rightTrRefs.join(' ')}] >>\nendobj\n`);
        for (let rowIndex = 0; rowIndex < 4; rowIndex += 1) {
            separateExtra.push(
                `${10 + rowIndex} 0 obj\n<< /Type /StructElem /S /TR /P 8 0 R /K [${18 + rowIndex * 2} 0 R] >>\nendobj\n`,
                `${14 + rowIndex} 0 obj\n<< /Type /StructElem /S /TR /P 9 0 R /K [${18 + rowIndex * 2 + 1} 0 R] >>\nendobj\n`,
                `${18 + rowIndex * 2} 0 obj\n<< /Type /StructElem /S /TD /P ${10 + rowIndex} 0 R /Pg 3 0 R /K ${rowIndex * 2} >>\nendobj\n`,
                `${18 + rowIndex * 2 + 1} 0 obj\n<< /Type /StructElem /S /TD /P ${14 + rowIndex} 0 R /Pg 3 0 R /K ${rowIndex * 2 + 1} >>\nendobj\n`,
            );
        }
        const twoTablesTask = getDocument({
            data: buildSyntheticPdf({
                catalogExtra: '/StructTreeRoot 6 0 R',
                pageExtra: '/MediaBox [0 0 612 792] /StructParents 0',
                fontBase: '/Helvetica',
                content: twoSeparateTablesContent.join('\n'),
                extraObjects: separateExtra,
            }),
            useWorkerFetch: false,
            stopAtErrors: true,
        });
        try {
            const doc = await twoTablesTask.promise;
            const page = await doc.getPage(1);
            expect(await readPdfjsPageText(page as unknown as IPdfjsPageTextSource, {purpose: 'catalog'})).toEqual({
                status: 'available',
                text: [...leftRows, ...rightRows].join('\n'),
            });
            page.cleanup();
        } finally {
            await twoTablesTask.destroy();
        }
    });

    it('S4: admits an exact 2.0 em gutter (20 pt in 10 pt Courier) while rejecting a narrower 1.9 em gutter', async () => {
        // In 10 pt Courier, every character advance is 6 pt: 22 chars = 132 pt wide.
        const leftRows = ['L1 one two three four!', 'L2 one two three four!', 'L3 one two three four!', 'L4 one two three four!'];
        const rightRows = ['R1 five six seven eight', 'R2 five six seven eight', 'R3 five six seven eight', 'R4 five six seven eight'];
        const buildGutterPdf = (gutterPt: number) => {
            const leftX = 50;
            const rightX = leftX + 22 * 6 + gutterPt;
            const content = leftRows
                .map((left, index) => {
                    const y = 720 - index * 14;
                    return [
                        `BT /F1 10 Tf 1 0 0 1 ${leftX} ${y} Tm (${left}) Tj ET`,
                        `BT /F1 10 Tf 1 0 0 1 ${rightX} ${y} Tm (${rightRows[index]}) Tj ET`,
                    ].join('\n');
                })
                .join('\n');
            return buildSyntheticPdf({fontBase: '/Courier', content});
        };

        // Exact 2.0 em (20 pt) -> admitted, reorders column-major.
        const exact2EmTask = getDocument({data: buildGutterPdf(20), useWorkerFetch: false, stopAtErrors: true});
        try {
            const doc = await exact2EmTask.promise;
            const page = await doc.getPage(1);
            expect(await readPdfjsPageText(page as unknown as IPdfjsPageTextSource, {purpose: 'catalog'})).toEqual({
                status: 'available',
                text: [...leftRows, ...rightRows].join('\n'),
            });
            page.cleanup();
        } finally {
            await exact2EmTask.destroy();
        }

        // 1.9 em (19 pt) -> below 2.0 em threshold, stays row-major.
        const narrowTask = getDocument({data: buildGutterPdf(19), useWorkerFetch: false, stopAtErrors: true});
        try {
            const doc = await narrowTask.promise;
            const page = await doc.getPage(1);
            expect(await readPdfjsPageText(page as unknown as IPdfjsPageTextSource, {purpose: 'catalog'})).toEqual({
                status: 'available',
                text: leftRows.map((left, index) => `${left} ${rightRows[index]}`).join('\n'),
            });
            page.cleanup();
        } finally {
            await narrowTask.destroy();
        }
    });

    it('S1: defers D12 structTree/marked-content veto past primary output-budget short-circuit and streams bounded coverage without retaining spans', async () => {
        let structTreeCalls = 0;
        let secondScanCalls = 0;
        let primaryCancelled = false;
        let chunksProduced = 0;

        const earlyBandRows = Array.from({length: 4}, (_, rowIndex) => [
            {
                str: `A0${rowIndex + 1} one two three four`,
                dir: 'ltr',
                transform: [10, 0, 0, 10, 40, 720 - rowIndex * 14],
                width: 120,
                height: 10,
                hasEOL: false,
            },
            {
                str: `B0${rowIndex + 1} five six seven eight`,
                dir: 'ltr',
                transform: [10, 0, 0, 10, 320, 720 - rowIndex * 14],
                width: 120,
                height: 10,
                hasEOL: true,
            },
        ]).flat();

        const oversizedTaggedPage: IPdfjsPageTextSource = {
            getTextContent: async () => {
                throw new Error('should stream');
            },
            getStructTree: async () => {
                structTreeCalls += 1;
                return {role: 'Table', children: [{type: 'content', id: 'p3R_mc0'}]};
            },
            streamTextContent: (opts) => {
                if (opts?.includeMarkedContent) {
                    secondScanCalls += 1;
                    throw new Error('must not run second marked-content scan before primary budget check');
                }
                return new ReadableStream({
                    pull(controller) {
                        chunksProduced += 1;
                        if (chunksProduced === 1) {
                            // Emit early candidate band + closing single-column line.
                            controller.enqueue({
                                items: [
                                    ...earlyBandRows,
                                    {
                                        str: 'Body start',
                                        dir: 'ltr',
                                        transform: [10, 0, 0, 10, 40, 620],
                                        width: 60,
                                        height: 10,
                                        hasEOL: true,
                                    },
                                ],
                            });
                            return;
                        }
                        if (chunksProduced > 1000) {
                            controller.close();
                            return;
                        }
                        controller.enqueue({
                            items: [
                                {
                                    str: 'x'.repeat(2048),
                                    dir: 'ltr',
                                    transform: [10, 0, 0, 10, 40, 600 - chunksProduced],
                                    width: 100,
                                    height: 10,
                                    hasEOL: true,
                                },
                            ],
                        });
                    },
                    cancel() {
                        primaryCancelled = true;
                    },
                });
            },
        };

        const result = await readPdfjsPageText(oversizedTaggedPage, {
            purpose: 'catalog',
            maxOutputBytes: 16_384,
        });
        expect(result).toEqual({
            status: 'unavailable',
            reason: 'output-budget-exceeded',
            message: 'Page text output exceeded 16384 bytes',
        });
        expect(primaryCancelled).toBe(true);
        expect(structTreeCalls).toBe(0);
        expect(secondScanCalls).toBe(0);
        expect(chunksProduced).toBeLessThanOrEqual(12);

        // Under budget with an early tagged-table band + many trailing tagged items:
        // the bounded marked-content scan vetoes on the early band and cancels early without scanning the whole page.
        let markedChunks = 0;
        let markedCancelled = false;
        const earlyTaggedTablePage: IPdfjsPageTextSource = {
            getTextContent: async () => {
                throw new Error('should stream');
            },
            getStructTree: async () => ({
                role: 'Table',
                children: [{type: 'content', id: 'p3R_mc0'}],
            }),
            streamTextContent: (opts) => {
                if (opts?.includeMarkedContent) {
                    return new ReadableStream({
                        pull(controller) {
                            markedChunks += 1;
                            if (markedChunks === 1) {
                                controller.enqueue({
                                    items: [{type: 'beginMarkedContentProps', id: 'p3R_mc0'}, ...earlyBandRows],
                                });
                                return;
                            }
                            if (markedChunks > 500) {
                                controller.enqueue({items: [{type: 'endMarkedContent'}]});
                                controller.close();
                                return;
                            }
                            controller.enqueue({
                                items: [
                                    {
                                        str: 'tail',
                                        dir: 'ltr',
                                        transform: [10, 0, 0, 10, 40, 500 - markedChunks],
                                        width: 20,
                                        height: 10,
                                        hasEOL: true,
                                    },
                                ],
                            });
                        },
                        cancel() {
                            markedCancelled = true;
                        },
                    });
                }
                let primaryStep = 0;
                return new ReadableStream({
                    pull(controller) {
                        primaryStep += 1;
                        if (primaryStep === 1) {
                            controller.enqueue({items: earlyBandRows});
                        } else if (primaryStep === 2) {
                            controller.enqueue({
                                items: [{str: 'tail', dir: 'ltr', transform: [10, 0, 0, 10, 40, 500], width: 20, height: 10, hasEOL: true}],
                            });
                        } else {
                            controller.close();
                        }
                    },
                });
            },
        };

        const vetoedResult = await readPdfjsPageText(earlyTaggedTablePage, {
            purpose: 'catalog',
            maxOutputBytes: 4 * 1024 * 1024,
        });
        expect(vetoedResult.status).toBe('available');
        if (vetoedResult.status === 'available') {
            expect(vetoedResult.text.split('\n')[0]).toBe('A01 one two three four B01 five six seven eight');
        }
        expect(markedCancelled).toBe(true);
        expect(markedChunks).toBeLessThanOrEqual(2);

        // Pathological >100,000-item page under 4 MiB output cap: skips full-page
        // getStructTree() materialization and conservatively keeps incoming row-major
        // order so 48/8 MiB text workers never OOM.
        let denseStructTreeCalls = 0;
        const totalDenseItems = 100_050;
        let emittedDenseItems = 0;
        const denseUnderBudgetPage: IPdfjsPageTextSource = {
            getTextContent: async () => {
                throw new Error('should stream');
            },
            getStructTree: async () => {
                denseStructTreeCalls += 1;
                throw new Error('must not materialize getStructTree() above 100,000 page items');
            },
            streamTextContent: () =>
                new ReadableStream({
                    pull(controller) {
                        if (emittedDenseItems === 0) {
                            emittedDenseItems += earlyBandRows.length;
                            controller.enqueue({items: earlyBandRows});
                            return;
                        }
                        if (emittedDenseItems >= totalDenseItems) {
                            controller.close();
                            return;
                        }
                        const batchSize = Math.min(2000, totalDenseItems - emittedDenseItems);
                        const batch = Array.from({length: batchSize}, (_, idx) => ({
                            str: 'a',
                            dir: 'ltr',
                            transform: [10, 0, 0, 10, 40 + (idx % 20) * 10, 500],
                            width: 6,
                            height: 10,
                            hasEOL: idx === batchSize - 1,
                        }));
                        emittedDenseItems += batchSize;
                        controller.enqueue({items: batch});
                    },
                }),
        };

        const denseResult = await readPdfjsPageText(denseUnderBudgetPage, {
            purpose: 'catalog',
            maxOutputBytes: 4 * 1024 * 1024,
        });
        expect(denseResult.status).toBe('available');
        expect(denseStructTreeCalls).toBe(0);
        if (denseResult.status === 'available') {
            expect(denseResult.text.split('\n')[0]).toBe('A01 one two three four B01 five six seven eight');
        }
    });
});
