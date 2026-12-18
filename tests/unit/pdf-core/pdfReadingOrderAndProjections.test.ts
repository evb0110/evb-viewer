import '@tests/helpers/pdfjsNodeOracleDomPolyfill';
import { resolve } from 'node:path';
import { describe, expect, it, vi } from 'vitest';
import { getDocument } from 'pdfjs-dist/legacy/build/pdf.mjs';
import { createPdfjsNodeDocumentOptions } from '@tests/helpers/pdfjsNodeOracleOptions';
import { readPdfPageText, resolvePdfPageCropStatus, type IPdfPageTextSource } from '@pdf-core/pdfPageText';
import { canAttachWordsToCanonicalText } from '@pdf-core/pdfTextGeometry';
import { assembleSearchablePageTextItems } from '@pdf-core/pdfSearchAlgorithms';
import {
    coalesceMirroredRtlTextContent,
    coalesceMirroredRtlTextLayerItems,
    coalescePdfTextLayerContent,
    coalescePdfTextLayerItems,
    mergePositionedPdfGlyphItems,
    type IPositionedPdfTextItem,
    type IPdfTextLayerRawItem,
} from '@pdf-core/pdfTextItems';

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
        const { doc, destroy } = await openFixtureDocument('tests/fixtures/pdf-text/two-col-six-pitches.pdf');
        try {
            expect(doc.numPages).toBe(6);
            const expectedLines = [
                ...Array.from({ length: 12 }, (_, index) => `A${String(index + 1).padStart(2, '0')} The author writes a full sentence.`),
                ...Array.from({ length: 12 }, (_, index) => `B${String(index + 1).padStart(2, '0')} The author writes a full sentence.`),
            ].join('\n');

            for (let pageNumber = 1; pageNumber <= 6; pageNumber += 1) {
                const page = await doc.getPage(pageNumber);
                const result = await readPdfPageText(page as unknown as IPdfPageTextSource, { purpose: 'catalog' });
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
        const { doc, destroy } = await openFixtureDocument('tests/fixtures/pdf-text/layout-bands.pdf');
        try {
            expect(doc.numPages).toBe(3);

            for (const [pageNumber, columnCount] of [
                [1, 2],
                [2, 3],
            ] as const) {
                const page = await doc.getPage(pageNumber);
                const result = await readPdfPageText(page as unknown as IPdfPageTextSource, { purpose: 'catalog' });
                const expectedBody = Array.from({ length: columnCount }, (_, col) =>
                    Array.from(
                        { length: 12 },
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
            const numericResult = await readPdfPageText(numericPage as unknown as IPdfPageTextSource, { purpose: 'catalog' });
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
            const r1 = await readPdfPageText(p1 as unknown as IPdfPageTextSource, { purpose: 'catalog' });
            expect(r1).toEqual({
                status: 'available',
                text: [
                    ...Array.from({ length: 12 }, (_, index) => `A${String(index + 1).padStart(2, '0')} at the office again`),
                    ...Array.from({ length: 12 }, (_, index) => `B${String(index + 1).padStart(2, '0')} says these words 123 עולם abc`),
                ].join('\n'),
            });
            p1.cleanup();

            // Page 2: 5 pt staggered two-column prose.
            const p2 = await adversarial.doc.getPage(2);
            const r2 = await readPdfPageText(p2 as unknown as IPdfPageTextSource, { purpose: 'catalog' });
            expect(r2).toEqual({
                status: 'available',
                text: [
                    ...Array.from(
                        { length: 12 },
                        (_, index) => `A${String(index + 1).padStart(2, '0')} The author writes a full sentence.`,
                    ),
                    ...Array.from(
                        { length: 12 },
                        (_, index) => `B${String(index + 1).padStart(2, '0')} The author writes a full sentence.`,
                    ),
                ].join('\n'),
            });
            p2.cleanup();

            // Page 3: untagged prose table emits column-major (D12).
            const p3 = await adversarial.doc.getPage(3);
            const r3 = await readPdfPageText(p3 as unknown as IPdfPageTextSource, { purpose: 'catalog' });
            expect(r3).toEqual({
                status: 'available',
                text: [
                    ...Array.from({ length: 12 }, () => 'Approval condition includes prior consent'),
                    ...Array.from({ length: 12 }, () => 'Review response requires signed notice'),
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
            const result = await readPdfPageText(page as unknown as IPdfPageTextSource, { purpose: 'catalog' });
            expect(result).toEqual({
                status: 'available',
                text: Array.from(
                    { length: 12 },
                    () => 'Approval condition includes prior consent Review response requires signed notice',
                ).join('\n'),
            });
            page.cleanup();
        } finally {
            await tagged.destroy();
        }
    });

    it('pins generated-text.pdf intact catalog text and keeps forms.pdf visible text empty with and without word boxes (D13, D14)', async () => {
        const generated = await openFixtureDocument('tests/fixtures/electron/generated-text.pdf');
        try {
            const page = await generated.doc.getPage(1);
            const catalog = await readPdfPageText(page as unknown as IPdfPageTextSource, { purpose: 'catalog' });
            const visibleWithoutBoxes = await readPdfPageText(page as unknown as IPdfPageTextSource, { purpose: 'visible-search' });
            const visibleWithBoxes = await readPdfPageText(page as unknown as IPdfPageTextSource, {
                purpose: 'visible-search',
                includeWordBoxes: true,
            });
            expect(catalog.status).toBe('available');
            if (catalog.status === 'available') {
                expect(catalog.text).toContain('Первый\nFirst text box');
            }
            expect(visibleWithoutBoxes).toEqual({
                status: 'available',
                text: 'Hello Arabic world\nOther\nSome more text\nПервый',
            });
            // Highlight geometry covers only the visible text, excluding widget appearances.
            expect(visibleWithBoxes).toMatchObject(visibleWithoutBoxes);
            if (visibleWithBoxes.status === 'available') {
                expect(visibleWithBoxes.words?.map((word) => word.text)).toEqual([
                    'Hello',
                    'Arabic',
                    'world',
                    'Other',
                    'Some',
                    'more',
                    'text',
                    'Первый',
                ]);
            }
            page.cleanup();
        } finally {
            await generated.destroy();
        }

        const forms = await openFixtureDocument('tests/fixtures/electron/pdf-preservation/forms.pdf');
        try {
            expect(forms.doc.numPages).toBe(2);
            for (const pageNumber of [1, 2]) {
                const page = await forms.doc.getPage(pageNumber);
                const visibleWithoutBoxes = await readPdfPageText(page as unknown as IPdfPageTextSource, { purpose: 'visible-search' });
                const visibleWithBoxes = await readPdfPageText(page as unknown as IPdfPageTextSource, {
                    purpose: 'visible-search',
                    includeWordBoxes: true,
                });
                expect(visibleWithoutBoxes, `forms.pdf page ${pageNumber} without word boxes`).toEqual({
                    status: 'available',
                    text: '',
                });
                expect(visibleWithBoxes, `forms.pdf page ${pageNumber} with word boxes`).toEqual({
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
        const s2 = await openFixtureDocument('tests/fixtures/pdf-text/s2-crop-boundary.pdf');
        try {
            const p1 = await s2.doc.getPage(1);
            const p1WithoutBoxes = await readPdfPageText(p1 as unknown as IPdfPageTextSource, { purpose: 'visible-search' });
            const p1WithBoxes = await readPdfPageText(p1 as unknown as IPdfPageTextSource, {
                purpose: 'visible-search',
                includeWordBoxes: true,
            });
            expect(p1WithoutBoxes.status).toBe('available');
            expect(p1WithBoxes.status).toBe('available');
            if (p1WithoutBoxes.status === 'available' && p1WithBoxes.status === 'available') {
                expect(p1WithoutBoxes.text).toBe('INSIDE_100\nX');
                expect(p1WithBoxes.text).toBe('INSIDE_100\nX');
                expect(p1WithoutBoxes.text).not.toContain('OUTSIDE_100');
                expect(p1WithBoxes.words?.map((w) => w.text)).toEqual(['INSIDE_100', 'X']);
            }
            p1.cleanup();

            const p2 = await s2.doc.getPage(2);
            const p2WithoutBoxes = await readPdfPageText(p2 as unknown as IPdfPageTextSource, { purpose: 'visible-search' });
            const p2WithBoxes = await readPdfPageText(p2 as unknown as IPdfPageTextSource, {
                purpose: 'visible-search',
                includeWordBoxes: true,
            });
            expect(p2WithoutBoxes.status).toBe('available');
            expect(p2WithBoxes.status).toBe('available');
            if (p2WithoutBoxes.status === 'available' && p2WithBoxes.status === 'available') {
                expect(p2WithoutBoxes.text).toBe('T VISIBLE_275');
                expect(p2WithBoxes.text).toBe('T VISIBLE_275');
                expect(p2WithoutBoxes.text).not.toContain('LEFT');
            }
            p2.cleanup();
        } finally {
            await s2.destroy();
        }

        // MediaBox 100.75 vs CropBox 100.499 and all four fractional edges.
        expect(resolvePdfPageCropStatus({ x: 0, y: 0, width: 100.75, height: 200 }, { x: 0, y: 0, width: 100.499, height: 200 })).toBe(
            'cropped',
        );
        expect(resolvePdfPageCropStatus({ x: 0, y: 0, width: 100, height: 200 }, { x: 0.001, y: 0, width: 99.999, height: 200 })).toBe(
            'cropped',
        );
        expect(resolvePdfPageCropStatus({ x: 0, y: 0, width: 100, height: 200 }, { x: 0, y: 0.001, width: 100, height: 199.999 })).toBe(
            'cropped',
        );
        expect(resolvePdfPageCropStatus({ x: 0, y: 0, width: 100, height: 200 }, { x: 0, y: 0, width: 99.999, height: 200 })).toBe(
            'cropped',
        );
        expect(resolvePdfPageCropStatus({ x: 0, y: 0, width: 100, height: 200 }, { x: 0, y: 0, width: 100, height: 199.999 })).toBe(
            'cropped',
        );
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
                items.push({ str: ' ', dir: 'rtl', transform: [10, 0, 0, 10, 80, y], width: 2, height: 10, fontName: 'f1', hasEOL: false });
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

        const page: IPdfPageTextSource = {
            view: [0, 0, 300, 800],
            getTextContent: async () => ({
                items,
                styles: { f1: { fontFamily: 'sans-serif', vertical: false, ascent: 0.8, descent: -0.2 } },
            }),
        };

        const streamed = await readPdfPageText(page, { purpose: 'visible-search' });
        expect(streamed.status).toBe('available');

        // Build reference via full unbounded array path.
        const visibleItems: IPositionedPdfTextItem[] = [];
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
        const expectedVisible = assembleSearchablePageTextItems(mergePositionedPdfGlyphItems(visibleItems)).text;
        expect(streamed).toEqual({
            status: 'available',
            text: expectedVisible,
            croppedText: true,
        });
        expect(expectedVisible).toContain('\u05D4\u05B7\u05E7\u05B0\n');
    });

    it('validates complete monotonic operator word mapping and recovers missing explicit spaces once in shared projection (D14)', async () => {
        const box = (text: string) => ({ text, x: 10, y: 10, width: 20, height: 10 });
        expect(canAttachWordsToCanonicalText('', [box('VISIBLE')])).toBe(false);
        expect(canAttachWordsToCanonicalText('Alpha', [box('Alpha'), box('Extra')])).toBe(false);
        expect(canAttachWordsToCanonicalText('Alpha Beta', [box('Alpha')])).toBe(false);
        expect(canAttachWordsToCanonicalText('Alpha Beta', [box('Beta'), box('Alpha')])).toBe(false);
        expect(canAttachWordsToCanonicalText('Alpha\nBeta', [box('Alpha'), box('Beta')])).toBe(true);
        expect(canAttachWordsToCanonicalText('Alpha  Beta', [box('Alpha'), box('Beta')])).toBe(true);

        // Missing explicit space between positioned words (including an intervening empty item) is recovered once in the shared projection.
        const page: IPdfPageTextSource = {
            view: [0, 0, 300, 200],
            getTextContent: async () => ({
                items: [
                    { str: 'Alpha', dir: 'ltr', transform: [10, 0, 0, 10, 10, 100], width: 25, height: 10, hasEOL: false },
                    { str: '', dir: 'ltr', transform: [10, 0, 0, 10, 35, 100], width: 0, height: 10, hasEOL: false },
                    { str: 'Beta', dir: 'ltr', transform: [10, 0, 0, 10, 50, 100], width: 20, height: 10, hasEOL: false },
                ],
                styles: {},
            }),
        };
        expect(await readPdfPageText(page, { purpose: 'visible-search' })).toEqual({
            status: 'available',
            text: 'Alpha Beta',
        });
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
            return buildSyntheticPdf({ fontBase: '/Courier', content });
        };

        // Exact 2.0 em (20 pt) -> admitted, reorders column-major.
        const exact2EmTask = getDocument({ data: buildGutterPdf(20), useWorkerFetch: false, stopAtErrors: true });
        try {
            const doc = await exact2EmTask.promise;
            const page = await doc.getPage(1);
            expect(await readPdfPageText(page as unknown as IPdfPageTextSource, { purpose: 'catalog' })).toEqual({
                status: 'available',
                text: [...leftRows, ...rightRows].join('\n'),
            });
            page.cleanup();
        } finally {
            await exact2EmTask.destroy();
        }

        // 1.9 em (19 pt) -> below 2.0 em threshold, stays row-major.
        const narrowTask = getDocument({ data: buildGutterPdf(19), useWorkerFetch: false, stopAtErrors: true });
        try {
            const doc = await narrowTask.promise;
            const page = await doc.getPage(1);
            expect(await readPdfPageText(page as unknown as IPdfPageTextSource, { purpose: 'catalog' })).toEqual({
                status: 'available',
                text: leftRows.map((left, index) => `${left} ${rightRows[index]}`).join('\n'),
            });
            page.cleanup();
        } finally {
            await narrowTask.destroy();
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

        const loadingTask = getDocument({ data: pdfBytes, useWorkerFetch: false, stopAtErrors: true });
        try {
            const doc = await loadingTask.promise;
            const page = await doc.getPage(1);

            // Confirm PDF.js resolves named /Properties MCIDs identically to inline /MCID dicts.
            const marked = await page.getTextContent({ includeMarkedContent: true });
            const resolvedIds = marked.items
                .filter((item) => 'type' in item && item.type === 'beginMarkedContentProps')
                .map((item) => ('id' in item ? item.id : null));
            expect(resolvedIds.length).toBe(8);
            expect(resolvedIds.every((id) => typeof id === 'string' && /_mc\d+$/u.test(id))).toBe(true);

            // D12 veto fires: tagged table stays row-major instead of reordering column-major.
            const result = await readPdfPageText(page as unknown as IPdfPageTextSource, { purpose: 'catalog' });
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

        const loadingTask = getDocument({ data: oneColTableBesideProse, useWorkerFetch: false, stopAtErrors: true });
        try {
            const doc = await loadingTask.promise;
            const page = await doc.getPage(1);
            const result = await readPdfPageText(page as unknown as IPdfPageTextSource, { purpose: 'catalog' });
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
            expect(await readPdfPageText(page as unknown as IPdfPageTextSource, { purpose: 'catalog' })).toEqual({
                status: 'available',
                text: [...leftRows, ...rightRows].join('\n'),
            });
            page.cleanup();
        } finally {
            await twoTablesTask.destroy();
        }
    });

    it('coalesces mirrored single-glyph RTL OCR lines into unified positive-scale dir=rtl items while keeping columns and non-mirrored text intact', async () => {
        const glyph = (
            str: string,
            x: number,
            y: number,
            width: number,
            dir: 'rtl' | 'ltr' = 'rtl',
            hasEOL = false,
        ): IPdfTextLayerRawItem => ({
            str,
            dir,
            transform: [-width * 2, 0, 0, 12, x, y],
            width,
            height: 12,
            fontName: 'g_d0_f1',
            hasEOL,
        });

        // Two Syriac words on one mildly tilted line (including Seyame U+0308 reversed by PDF.js
        // + fake mark-advance space + real inter-word space + trailing period), followed by an
        // empty EOL item and a second line, plus a wide-gutter column word.
        const rawItems: IPdfTextLayerRawItem[] = [
            glyph('ܕ', 400, 600, 8),
            glyph('̈ܣ', 392, 600, 8),
            { str: ' ', dir: 'ltr', transform: [-16, 0, 0, 12, 384, 600], width: 8, height: 0, fontName: 'g_d0_f1', hasEOL: false },
            glyph('ܐ', 376, 600, 8),
            { str: ' ', dir: 'ltr', transform: [-16, 0, 0, 12, 368, 600], width: 10, height: 0, fontName: 'g_d0_f1', hasEOL: false },
            glyph('ܠ', 358, 603, 8),
            glyph('ܼܗ', 350, 603, 8),
            { str: ' ', dir: 'ltr', transform: [-16, 0, 0, 12, 342, 603], width: 8, height: 0, fontName: 'g_d0_f1', hasEOL: false },
            glyph('.', 334, 603, 8, 'ltr'),
            { str: '', dir: 'ltr', transform: [-16, 0, 0, 12, 400, 560], width: 0, height: 0, fontName: 'g_d0_f1', hasEOL: true },
            // Second line with a 50pt (> 2.5 * 12) column gutter separating two columns.
            glyph('ܡ', 400, 560, 8),
            glyph('ܢ', 392, 560, 8),
            glyph('ܗ', 330, 560, 8),
            glyph('ܘ', 322, 560, 8),
        ];

        const coalesced = coalesceMirroredRtlTextLayerItems(rawItems, { g_d0_f1: { vertical: false } });
        expect(coalesced).toHaveLength(3);

        const line1 = coalesced[0] as IPdfTextLayerRawItem;
        expect(line1.str).toBe('ܕܣ̈ܐ ܠܗܼ.');
        expect(line1.dir).toBe('rtl');
        expect(line1.hasEOL).toBe(true);
        // Positive determinant -> non-mirrored positive --scale-x in PDF.js TextLayer.
        expect(line1.transform[0]! * line1.transform[3]! - line1.transform[1]! * line1.transform[2]!).toBeGreaterThan(0);
        // Left origin at 334 - 8 = 326, total visual width 400 - 326 = 74, midpoint y = 601.5.
        expect(line1.transform[4]).toBeCloseTo(326, 4);
        expect(line1.transform[5]).toBeCloseTo(601.5, 4);
        expect(line1.width).toBeCloseTo(74, 4);

        const col1 = coalesced[1] as IPdfTextLayerRawItem;
        const col2 = coalesced[2] as IPdfTextLayerRawItem;
        expect(col1.str).toBe('ܡܢ');
        expect(col2.str).toBe('ܗܘ');
        expect(col1.transform[4]).toBeCloseTo(384, 4);
        expect(col2.transform[4]).toBeCloseTo(314, 4);

        // Non-mirrored visual-order RTL and LTR text passes through by reference without allocation.
        const normalContent = {
            items: [
                { str: 'שלום', dir: 'rtl', transform: [12, 0, 0, 12, 100, 700], width: 32, height: 12, fontName: 'f1', hasEOL: false },
                { str: 'Hello', dir: 'ltr', transform: [12, 0, 0, 12, 150, 700], width: 30, height: 12, fontName: 'f1', hasEOL: true },
            ],
            styles: { f1: { vertical: false } },
            lang: null,
        };
        expect(coalesceMirroredRtlTextContent(normalContent)).toBe(normalContent);
    });

    it('keeps non-uniform justified gaps as run boundaries when coalescing mirrored RTL items with spaceWidth', () => {
        const items: IPdfTextLayerRawItem[] = [
            {
                str: 'אב גד',
                dir: 'rtl',
                transform: [-12, 0, 0, 12, 400, 600],
                width: 30,
                height: 12,
                fontName: 'f_rtl',
                hasEOL: false,
                spaceWidth: 3.0,
            },
            {
                str: ' ',
                dir: 'ltr',
                transform: [-12, 0, 0, 12, 370, 600],
                width: 9.0,
                height: 12,
                fontName: 'f_rtl',
                hasEOL: false,
            },
            {
                str: 'הו זח',
                dir: 'rtl',
                transform: [-12, 0, 0, 12, 361, 600],
                width: 30,
                height: 12,
                fontName: 'f_rtl',
                hasEOL: true,
                spaceWidth: 3.0,
            },
        ];
        const result = coalesceMirroredRtlTextContent({
            items,
            styles: { f_rtl: { vertical: false } },
            lang: 'he',
        });
        const out = result.items as IPdfTextLayerRawItem[];
        expect(out.map((item) => item.str)).toEqual(['אב גד', ' ', 'הו זח']);
        expect(out[0]!.spaceWidth).toBeCloseTo(3.0, 4);
        expect(out[1]!.width).toBeCloseTo(9.0, 4);
        expect(out[2]!.spaceWidth).toBeCloseTo(3.0, 4);
    });

    it('coalesces contiguous same-font inline word+space runs while preserving gutters, font changes, and justified gaps', async () => {
        const items: IPdfTextLayerRawItem[] = [
            { str: 'Alpha', dir: 'ltr', transform: [10, 0, 0, 10, 50, 700], width: 28, height: 10, fontName: 'f1', hasEOL: false },
            { str: ' ', dir: 'ltr', transform: [10, 0, 0, 10, 78, 700], width: 3.2, height: 10, fontName: 'f1', hasEOL: false },
            { str: 'Beta', dir: 'ltr', transform: [10, 0, 0, 10, 81.2, 700], width: 22, height: 10, fontName: 'f1', hasEOL: false },
            { str: ' ', dir: 'ltr', transform: [10, 0, 0, 10, 103.2, 700], width: 3.4, height: 10, fontName: 'f1', hasEOL: false },
            { str: 'Gamma', dir: 'ltr', transform: [10, 0, 0, 10, 106.6, 700], width: 34, height: 10, fontName: 'f1', hasEOL: false },
            // Wide column gutter (30 pt = 3 em) must NOT merge.
            { str: ' ', dir: 'ltr', transform: [10, 0, 0, 10, 140.6, 700], width: 30, height: 10, fontName: 'f1', hasEOL: false },
            { str: 'Col2', dir: 'ltr', transform: [10, 0, 0, 10, 170.6, 700], width: 22, height: 10, fontName: 'f1', hasEOL: false },
            // Font switch must NOT merge.
            { str: 'Bold', dir: 'ltr', transform: [10, 0, 0, 10, 193, 700], width: 24, height: 10, fontName: 'f2', hasEOL: true },
        ];
        const styles = {
            f1: { vertical: false, fontFamily: 'sans-serif', charWidths: { ' ': 320, A: 600 } },
            f2: { vertical: false, fontFamily: 'serif', charWidths: { ' ': 320, B: 600 } },
        };

        const coalesced = coalescePdfTextLayerItems(items, styles) as IPdfTextLayerRawItem[];
        expect(coalesced.map((item) => item.str)).toEqual(['Alpha Beta Gamma', ' ', 'Col2', 'Bold']);
        expect(coalesced[0]!.width).toBeCloseTo(90.6, 4);
        expect(coalesced[0]!.spaceWidth).toBeCloseTo(3.3, 4);
        expect(coalesced[0]!.hasEOL).toBe(false);
        expect(coalesced[3]!.hasEOL).toBe(true);

        // Without charWidths, items pass through untouched to preserve exact browser glyph alignment.
        const noMetricsStyles = {
            f1: { vertical: false, fontFamily: 'sans-serif' },
            f2: { vertical: false, fontFamily: 'serif' },
        };
        expect(coalescePdfTextLayerItems(items, noMetricsStyles)).toBe(items);

        // Non-uniform justified spaces (> 0.25 em variance) break the run instead of distorting word spacing.
        const justified: IPdfTextLayerRawItem[] = [
            { str: 'One', dir: 'ltr', transform: [10, 0, 0, 10, 10, 600], width: 18, height: 10, fontName: 'f1', hasEOL: false },
            { str: ' ', dir: 'ltr', transform: [10, 0, 0, 10, 28, 600], width: 2.5, height: 10, fontName: 'f1', hasEOL: false },
            { str: 'Two', dir: 'ltr', transform: [10, 0, 0, 10, 30.5, 600], width: 18, height: 10, fontName: 'f1', hasEOL: false },
            { str: ' ', dir: 'ltr', transform: [10, 0, 0, 10, 48.5, 600], width: 9.0, height: 10, fontName: 'f1', hasEOL: false },
            { str: 'Three', dir: 'ltr', transform: [10, 0, 0, 10, 57.5, 600], width: 26, height: 10, fontName: 'f1', hasEOL: true },
        ];
        const justifiedOut = coalescePdfTextLayerContent({ items: justified, styles, lang: 'en' }).items as IPdfTextLayerRawItem[];
        expect(justifiedOut.map((item) => item.str)).toEqual(['One Two', ' ', 'Three']);

        // Whole-page coalescing merges a 257-item continuous line into one span instead of splitting across 128-item slice boundaries.
        const continuousLine: IPdfTextLayerRawItem[] = [];
        let cursorX = 10;
        for (let index = 0; index < 257; index += 1) {
            const isSpace = index % 2 === 1;
            const width = isSpace ? 3 : 5;
            continuousLine.push({
                str: isSpace ? ' ' : 'A',
                dir: 'ltr',
                transform: [10, 0, 0, 10, cursorX, 450],
                width,
                height: 10,
                fontName: 'f1',
                hasEOL: index === 256,
            });
            cursorX += width;
        }
        const wholeLine = coalescePdfTextLayerContent({ items: continuousLine, styles, lang: 'en' }).items as IPdfTextLayerRawItem[];
        expect(wholeLine).toHaveLength(1);
        expect(wholeLine[0]!.str).toBe(continuousLine.map((item) => item.str).join(''));
        expect(wholeLine[0]!.hasEOL).toBe(true);

        // Balanced ID-less marked-content markers are elided without breaking coalescing, while ID-bearing MCIDs are preserved.
        const withMarkedContent = [
            { type: 'beginMarkedContentProps', id: 'p1_mc0' },
            { str: 'Foo', dir: 'ltr', transform: [10, 0, 0, 10, 10, 500], width: 18, height: 10, fontName: 'f1', hasEOL: false },
            { type: 'beginMarkedContentProps' },
            { str: ' ', dir: 'ltr', transform: [10, 0, 0, 10, 28, 500], width: 3, height: 10, fontName: 'f1', hasEOL: false },
            { str: 'Bar', dir: 'ltr', transform: [10, 0, 0, 10, 31, 500], width: 18, height: 10, fontName: 'f1', hasEOL: false },
            { type: 'endMarkedContent' },
            { type: 'endMarkedContent' },
        ];
        const mcOut = coalescePdfTextLayerItems(withMarkedContent, styles);
        expect(mcOut).toEqual([
            { type: 'beginMarkedContentProps', id: 'p1_mc0' },
            expect.objectContaining({ str: 'Foo Bar' }),
            { type: 'endMarkedContent' },
        ]);

        // Differing horizontal scale (e.g. PDF Tz changes) must never coalesce into one span.
        const variedTz: IPdfTextLayerRawItem[] = [
            { str: 'Narrow', dir: 'ltr', transform: [10, 0, 0, 10, 10, 400], width: 30, height: 10, fontName: 'f1', hasEOL: false },
            { str: ' ', dir: 'ltr', transform: [10, 0, 0, 10, 40, 400], width: 3, height: 10, fontName: 'f1', hasEOL: false },
            { str: 'Stretched', dir: 'ltr', transform: [16, 0, 0, 10, 43, 400], width: 72, height: 10, fontName: 'f1', hasEOL: true },
        ];
        const variedTzOut = coalescePdfTextLayerItems(variedTz, styles) as IPdfTextLayerRawItem[];
        expect(variedTzOut.map((item) => item.str)).toEqual(['Narrow ', 'Stretched']);
        expect(variedTzOut[0]!.width).toBeCloseTo(33, 4);
        expect(variedTzOut[1]!.transform[4]).toBe(43);
        expect(variedTzOut[1]!.width).toBe(72);

        // Uniform-500 GlyphlessFont OCR words keep their per-word boxes even when two adjacent words share the same Tz.
        const glyphlessStyles = {
            ocr: {
                vertical: false,
                fontFamily: 'monospace',
                ascent: 1,
                descent: -0.001,
                charWidths: { "'": 500, S: 500, y: 500, r: 500, i: 500, s: 500, c: 500, h: 500, e: 500, ' ': 500 },
            },
        };
        const ocrWords: IPdfTextLayerRawItem[] = [
            { str: 'Dieses', dir: 'ltr', transform: [10, 0, 0, 10, 100, 300], width: 30, height: 10, fontName: 'ocr', hasEOL: false },
            { str: ' ', dir: 'ltr', transform: [10, 0, 0, 10, 130, 300], width: 3, height: 10, fontName: 'ocr', hasEOL: false },
            { str: "'Syrische", dir: 'ltr', transform: [10, 0, 0, 10, 133, 300], width: 45, height: 10, fontName: 'ocr', hasEOL: true },
        ];
        expect(coalescePdfTextLayerItems(ocrWords, glyphlessStyles)).toBe(ocrWords);
    });
});
