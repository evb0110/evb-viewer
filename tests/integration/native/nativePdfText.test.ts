import { mkdtemp, readFile, rm, writeFile } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import { join, resolve } from 'node:path';
import { crc32 as zlibCrc32, deflateSync } from 'node:zlib';
import { buildPdfWithUnsupportedText, EXPECTED_VISIBLE_PDF_TEXT } from '@tests/helpers/pdfWithUnsupportedText';
import { PDFDocument, StandardFonts, beginText, degrees, endText, setFontAndSize, setTextMatrix, showText } from 'pdf-lib';
import { afterAll, afterEach, describe, expect, it } from 'vitest';
import type { OcrSupersessionPolicy } from '@contracts/engine.generated';
import { runDesktopEngine, shutdownDesktopEngine } from '@electron/engine';
import { readNativeTextPages, extractPdfDocumentText, type TExtractPdfPageTextPurpose } from '@electron/features/search/pdfTextExtraction';
import { buildNonEmbeddedCjkSearchFixtureBytes, NON_EMBEDDED_CJK_SEARCH_FIXTURE_QUERY } from '@tests/e2e/electron/helpers/fixtures';
import { createPdfjsNodeDocumentOptions } from '@tests/helpers/pdfjsNodeOracleOptions';
import {
    readPdfPageText,
    UnsupportedPdfPageTextError,
    type IPdfPageTextSource,
    type IPdfRawTextItem,
    type TPdfPageTextResult,
} from '@pdf-core/pdfPageText';

function createWhiteGrayPng(width: number, height: number): Buffer {
    const chunk = (type: string, data: Buffer) => {
        const header = Buffer.alloc(8);
        header.writeUInt32BE(data.length, 0);
        header.write(type, 4, 4, 'ascii');
        const crc = Buffer.alloc(4);
        crc.writeUInt32BE(zlibCrc32(Buffer.concat([header.subarray(4), data])) >>> 0, 0);
        return Buffer.concat([header, data, crc]);
    };
    const ihdr = Buffer.alloc(13);
    ihdr.writeUInt32BE(width, 0);
    ihdr.writeUInt32BE(height, 4);
    ihdr[8] = 8; // 8-bit grayscale
    const raw = Buffer.alloc((width + 1) * height, 0xff);
    for (let y = 0; y < height; y += 1) {
        raw[y * (width + 1)] = 0; // filter type None
    }
    return Buffer.concat([
        Buffer.from([137, 80, 78, 71, 13, 10, 26, 10]),
        chunk('IHDR', ihdr),
        chunk('IDAT', deflateSync(raw)),
        chunk('IEND', Buffer.alloc(0)),
    ]);
}

let tempDir: string | null = null;

async function ensureTempDir(): Promise<string> {
    tempDir ??= await mkdtemp(join(tmpdir(), 'evb-native-pdf-text-'));
    return tempDir;
}

afterEach(async () => {
    if (tempDir) {
        await rm(tempDir, { recursive: true, force: true });
        tempDir = null;
    }
});

afterAll(async () => {
    await shutdownDesktopEngine();
});

/**
 * Loads reference PDF.js lazily ONLY inside differential test helpers;
 * production search modules never import PDF.js or DOM stubs.
 */
async function loadReferencePdfjs() {
    if (typeof globalThis.DOMMatrix === 'undefined') {
        await import('@tests/helpers/pdfjsNodeOracleDomPolyfill');
    }
    const [pdfjs, pdfjsWorker] = await Promise.all([
        import('pdfjs-dist/legacy/build/pdf.mjs'),
        import('pdfjs-dist/legacy/build/pdf.worker.mjs'),
    ]);
    (globalThis as typeof globalThis & { pdfjsWorker?: unknown }).pdfjsWorker = pdfjsWorker;
    return pdfjs;
}

async function readReferencePdfjsPageTexts(
    pdfSource: string | Uint8Array,
    purpose: TExtractPdfPageTextPurpose | 'ocr-probe',
): Promise<Array<{ pageNumber: number; text: string }>> {
    const { getDocument } = await loadReferencePdfjs();
    const loadingTask = getDocument({
        ...(typeof pdfSource === 'string' ? { url: pdfSource } : { data: pdfSource }),
        ...createPdfjsNodeDocumentOptions(),
    });
    try {
        const doc = await loadingTask.promise;
        const pages: Array<{ pageNumber: number; text: string }> = [];
        for (let pageNumber = 1; pageNumber <= doc.numPages; pageNumber += 1) {
            const page = await doc.getPage(pageNumber);
            try {
                const result = await readPdfPageText(page as unknown as IPdfPageTextSource, { purpose });
                if (result.status !== 'available') {
                    throw new Error(`Reference PDF.js failed on page ${pageNumber}: ${result.message}`);
                }
                pages.push({ pageNumber, text: result.text });
            } finally {
                page.cleanup();
            }
        }
        return pages;
    } finally {
        await loadingTask.destroy();
    }
}

interface IPageTextItemGeometry {
    readonly str: string;
    readonly dir: string | undefined;
    readonly transform: readonly number[] | undefined;
    readonly width: number | undefined;
    readonly height: number | undefined;
}

interface IPageGeometrySnapshot {
    readonly width: number;
    readonly height: number;
    readonly transform: readonly number[];
    readonly items: readonly IPageTextItemGeometry[];
}

function normalizeGeometryItems(items: readonly unknown[]): IPageTextItemGeometry[] {
    const normalized: IPageTextItemGeometry[] = [];
    for (const raw of items) {
        if (typeof raw !== 'object' || raw === null || !('str' in raw) || typeof raw.str !== 'string' || raw.str.trim().length === 0) {
            continue;
        }
        const item = raw as IPdfRawTextItem;
        normalized.push({
            str: item.str,
            dir: item.dir,
            transform: item.transform,
            width: item.width,
            height: item.height,
        });
    }
    return normalized;
}

async function readNativePageGeometry(
    pdfPath: string,
    pageNumbers: readonly number[],
    increment: Uint8Array = new Uint8Array(0),
): Promise<Map<number, IPageGeometrySnapshot>> {
    const geometryByPage = new Map<number, IPageGeometrySnapshot>();
    for await (const page of readNativeTextPages(pdfPath, 'appended-boxes', pageNumbers, undefined, increment)) {
        const viewport = page.getViewport({ scale: 1 });
        const content = await page.getTextContent();
        geometryByPage.set(page.pageNumber, {
            width: viewport.width,
            height: viewport.height,
            transform: viewport.transform,
            items: normalizeGeometryItems(content.items),
        });
    }
    return geometryByPage;
}

async function readReferencePdfjsPageGeometry(
    pdfSource: string | Uint8Array,
    pageNumbers: readonly number[],
): Promise<Map<number, IPageGeometrySnapshot>> {
    const { getDocument } = await loadReferencePdfjs();
    const loadingTask = getDocument({
        ...(typeof pdfSource === 'string' ? { url: pdfSource } : { data: pdfSource }),
        ...createPdfjsNodeDocumentOptions(),
    });
    try {
        const doc = await loadingTask.promise;
        const geometryByPage = new Map<number, IPageGeometrySnapshot>();
        for (const pageNumber of pageNumbers) {
            const page = await doc.getPage(pageNumber);
            try {
                const viewport = page.getViewport({ scale: 1 });
                const content = await page.getTextContent();
                geometryByPage.set(pageNumber, {
                    width: viewport.width,
                    height: viewport.height,
                    transform: viewport.transform,
                    items: normalizeGeometryItems(content.items),
                });
            } finally {
                page.cleanup();
            }
        }
        return geometryByPage;
    } finally {
        await loadingTask.destroy();
    }
}

function expectGeometryClose(actual: IPageGeometrySnapshot | undefined, expected: IPageGeometrySnapshot | undefined, maxDelta = 0.5) {
    expect(actual).toBeDefined();
    expect(expected).toBeDefined();
    expect(Math.abs(actual!.width - expected!.width)).toBeLessThanOrEqual(maxDelta);
    expect(Math.abs(actual!.height - expected!.height)).toBeLessThanOrEqual(maxDelta);
    expect(actual!.transform).toHaveLength(6);
    expect(expected!.transform).toHaveLength(6);
    for (let i = 0; i < 6; i += 1) {
        expect(Math.abs(actual!.transform[i]! - expected!.transform[i]!)).toBeLessThanOrEqual(maxDelta);
    }
    expect(actual!.items.length).toBe(expected!.items.length);
    for (let i = 0; i < expected!.items.length; i += 1) {
        const actualItem = actual!.items[i]!;
        const expectedItem = expected!.items[i]!;
        expect(actualItem.str).toBe(expectedItem.str);
        expect(actualItem.dir).toBe(expectedItem.dir);
        expect(actualItem.transform).toHaveLength(6);
        expect(expectedItem.transform).toHaveLength(6);
        for (let j = 0; j < 6; j += 1) {
            expect(Math.abs(actualItem.transform![j]! - expectedItem.transform![j]!)).toBeLessThanOrEqual(maxDelta);
        }
        expect(Math.abs((actualItem.width ?? 0) - (expectedItem.width ?? 0))).toBeLessThanOrEqual(maxDelta);
        expect(Math.abs((actualItem.height ?? 0) - (expectedItem.height ?? 0))).toBeLessThanOrEqual(maxDelta);
    }
}

async function readNativeOcrProbeTexts(pdfPath: string, pageNumbers: readonly number[]): Promise<Array<[number, TPdfPageTextResult]>> {
    const entries: Array<[number, TPdfPageTextResult]> = [];
    for await (const page of readNativeTextPages(pdfPath, 'ocr-probe', pageNumbers)) {
        entries.push([page.pageNumber, await readPdfPageText(page, { purpose: 'ocr-probe' })]);
    }
    return entries;
}

async function selectOcrPages(pdfPath: string, pageNumbers: readonly number[], supersessionPolicy: OcrSupersessionPolicy = 'missing-only') {
    const { report } = await runDesktopEngine(
        {
            kind: 'ocr',
            options: {
                pages: {
                    kind: 'pages',
                    pages: pageNumbers.map((pageNumber) => ({ pageNumber, languages: ['eng'] })),
                },
                models: [],
                supersessionPolicy,
                ...(supersessionPolicy === 'replace-all' ? { replaceAllAcknowledged: true } : {}),
                selectOnly: true,
            },
        },
        [pdfPath],
    );
    return report;
}

function buildMinimalSyntheticPdf(content: string): { bytes: Buffer; contentObjectOffset: number; prevXrefOffset: number } {
    const objects = [
        '1 0 obj\n<< /Type /Catalog /Pages 2 0 R >>\nendobj\n',
        '2 0 obj\n<< /Type /Pages /Kids [3 0 R] /Count 1 /MediaBox [0 0 600 800] >>\nendobj\n',
        '3 0 obj\n<< /Type /Page /Parent 2 0 R /Resources << /Font << /F1 5 0 R >> >> /Contents 4 0 R >>\nendobj\n',
        `4 0 obj\n<< /Length ${content.length} >>\nstream\n${content}\nendstream\nendobj\n`,
        '5 0 obj\n<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>\nendobj\n',
    ];
    let pdf = '%PDF-1.5\n';
    const offsets = [0];
    for (const obj of objects) {
        offsets.push(pdf.length);
        pdf += obj;
    }
    const prevXrefOffset = pdf.length;
    pdf += `xref\n0 ${offsets.length}\n0000000000 65535 f \n`;
    for (let index = 1; index < offsets.length; index += 1) {
        pdf += `${String(offsets[index]).padStart(10, '0')} 00000 n \n`;
    }
    pdf += `trailer\n<< /Size ${offsets.length} /Root 1 0 R >>\nstartxref\n${prevXrefOffset}\n%%EOF\n`;
    return {
        bytes: Buffer.from(pdf, 'latin1'),
        contentObjectOffset: offsets[4]!,
        prevXrefOffset,
    };
}

function buildContentReplaceIncrement(baseLength: number, prevXrefOffset: number, replacementContent: string): Uint8Array {
    let tail = '\n';
    const obj4Offset = baseLength + tail.length;
    tail += `4 0 obj\n<< /Length ${replacementContent.length} >>\nstream\n${replacementContent}\nendstream\nendobj\n`;
    const xrefOffset = baseLength + tail.length;
    tail += `xref\n4 1\n${String(obj4Offset).padStart(10, '0')} 00000 n \n`;
    tail += `trailer\n<< /Size 6 /Root 1 0 R /Prev ${prevXrefOffset} >>\nstartxref\n${xrefOffset}\n%%EOF\n`;
    return Uint8Array.from(Buffer.from(tail, 'latin1'));
}

describe('Native desktop PDF reader', () => {
    it('reads Type 3 text from a page with custom glyphs in both search modes', async () => {
        const pdfPath = resolve('tests/fixtures/viewer/compound-paint.pdf');
        for (const purpose of ['catalog', 'visible-search'] as const) {
            const pages = await extractPdfDocumentText(pdfPath, {}, { purpose, pageNumbers: [5] });
            const reference = await readReferencePdfjsPageTexts(pdfPath, purpose);
            expect(pages).toEqual([reference[4]]);
            expect(pages[0]?.text).toContain('AAA');
        }
    });

    it('finds Chinese text in a non-embedded UniGB font without a ToUnicode map', async () => {
        const pdfPath = join(await ensureTempDir(), 'cjk-unigb.pdf');
        await writeFile(pdfPath, await buildNonEmbeddedCjkSearchFixtureBytes());
        for (const purpose of ['catalog', 'visible-search'] as const) {
            const pages = await extractPdfDocumentText(pdfPath, {}, { purpose });
            expect(pages).toEqual(await readReferencePdfjsPageTexts(pdfPath, purpose));
            expect(pages.map((page) => page.pageNumber)).toEqual([1, 2]);
            expect(pages[1]?.text.replace(/\s+/gu, '')).toContain(NON_EMBEDDED_CJK_SEARCH_FIXTURE_QUERY);
        }
    });

    it('matches reference PDF.js on public real fixtures including mixed native/invisible OCR, RTL, crop/media, and tagged structure', async () => {
        const fixtures = [
            'tests/fixtures/browser/search/foreign-rtl.pdf',
            'tests/fixtures/browser/search/zero-mark.pdf',
            'tests/fixtures/browser/rtl-ocr/saved-rtl-ocr.pdf',
            'tests/fixtures/optimize-searchable-ccitt.pdf',
            'tests/fixtures/pdf-text/s2-crop-boundary.pdf',
            'tests/fixtures/pdf-text/tagged-prose-table.pdf',
            'tests/fixtures/pdf-text/layout-bands.pdf',
            'tests/fixtures/pdf-text/two-col-six-pitches.pdf',
            'tests/fixtures/release/packaged-core-smoke.pdf',
        ];

        for (const relativePath of fixtures) {
            const pdfPath = resolve(relativePath);
            for (const purpose of ['catalog', 'visible-search'] as const) {
                const rustPages = await extractPdfDocumentText(pdfPath, {}, { purpose });
                const refPages = await readReferencePdfjsPageTexts(pdfPath, purpose);
                expect(rustPages, `${relativePath} (${purpose})`).toEqual(refPages);
            }
        }

        // Verify sparse page selection on multi-page searchable OCR fixture.
        const searchablePath = resolve('tests/fixtures/optimize-searchable-ccitt.pdf');
        const sparse = await extractPdfDocumentText(searchablePath, {}, { purpose: 'catalog', pageNumbers: [3, 1, 99] });
        expect(sparse.map((page) => page.pageNumber)).toEqual([1, 3]);

        // Verify crop/media distinction on s2-crop-boundary.pdf.
        const cropBoundaryPath = resolve('tests/fixtures/pdf-text/s2-crop-boundary.pdf');
        const cropCatalog = await extractPdfDocumentText(cropBoundaryPath, {}, { purpose: 'catalog' });
        const cropVisible = await extractPdfDocumentText(cropBoundaryPath, {}, { purpose: 'visible-search' });
        expect(cropCatalog[0]!.text).not.toBe(cropVisible[0]!.text);

        // Verify OCR probe text and viewport/item geometry parity on mixed/invisible OCR fixture.
        const rtlOcrPath = resolve('tests/fixtures/browser/rtl-ocr/saved-rtl-ocr.pdf');
        const rustProbe = await readNativeOcrProbeTexts(rtlOcrPath, [1, 2]);
        const refProbe = await readReferencePdfjsPageTexts(rtlOcrPath, 'ocr-probe');
        expect(rustProbe).toEqual(refProbe.map((p) => [p.pageNumber, { status: 'available', text: p.text }]));

        const rustGeometry = await readNativePageGeometry(rtlOcrPath, [1, 2]);
        const refGeometry = await readReferencePdfjsPageGeometry(rtlOcrPath, [1, 2]);
        expectGeometryClose(rustGeometry.get(1), refGeometry.get(1));
        expectGeometryClose(rustGeometry.get(2), refGeometry.get(2));
    });

    it('matches visible and appearance text independently across the catalog, search and OCR', async () => {
        const annotationFixtures = [
            'tests/fixtures/electron/generated-text.pdf',
            'tests/fixtures/electron/freetext-lifecycle-test.pdf',
            'tests/fixtures/electron/reader-highlight-replies.pdf',
        ];
        for (const relativePath of annotationFixtures) {
            const pdfPath = resolve(relativePath);
            const pages = await Array.fromAsync(readNativeTextPages(pdfPath, 'visible-search', [1]));
            expect(pages[0]?.hasAnnotations, relativePath).toBe(true);
            // Visible-search (`includeAnnotationText: false`) succeeds and matches reference PDF.js.
            const rustVisible = await extractPdfDocumentText(pdfPath, {}, { purpose: 'visible-search' });
            const refVisible = await readReferencePdfjsPageTexts(pdfPath, 'visible-search');
            expect(rustVisible, `${relativePath} visible-search`).toEqual(refVisible);

            const catalog = await extractPdfDocumentText(pdfPath, {}, { purpose: 'catalog' });
            expect(catalog, relativePath).toEqual(await readReferencePdfjsPageTexts(pdfPath, 'catalog'));
            const expected = await readReferencePdfjsPageTexts(pdfPath, 'ocr-probe');
            expect(await readNativeOcrProbeTexts(pdfPath, [1]), relativePath).toEqual([
                [1, { status: 'available', text: expected[0]!.text }],
            ]);
        }
    });

    it.each(['vertical', 'mixed-vertical'])('preserves %s writing in search, catalog and OCR', async (name) => {
        const pdfPath = resolve(`tests/fixtures/browser/search/${name}.pdf`);
        for (const purpose of ['visible-search', 'catalog'] as const) {
            const expected = await readReferencePdfjsPageTexts(pdfPath, purpose);
            expect(expected[0]?.text).toContain('本語');
            expect(await extractPdfDocumentText(pdfPath, {}, { purpose })).toEqual(expected);
        }
        const reference = await readReferencePdfjsPageTexts(pdfPath, 'ocr-probe');
        expect(await readNativeOcrProbeTexts(pdfPath, [1])).toEqual([[1, { status: 'available', text: reference[0]!.text }]]);
        const rustGeometry = await readNativePageGeometry(pdfPath, [1]);
        const refGeometry = await readReferencePdfjsPageGeometry(pdfPath, [1]);
        expectGeometryClose(rustGeometry.get(1), refGeometry.get(1));
    });

    it('keeps readable pages around unsupported text during native extraction', async () => {
        const dir = await ensureTempDir();
        const pdfPath = join(dir, 'partial.pdf');
        await writeFile(pdfPath, await buildPdfWithUnsupportedText());
        for (const purpose of ['visible-search', 'catalog'] as const) {
            expect(await extractPdfDocumentText(pdfPath, {}, { purpose })).toEqual(EXPECTED_VISIBLE_PDF_TEXT);
        }
    });

    it('reports unavailable text instead of a blank page on unsupported font data', async () => {
        const pdfPath = join(await ensureTempDir(), 'invalid-type3.pdf');
        const { bytes } = buildMinimalSyntheticPdf('BT /F1 12 Tf 72 720 Td (unreadable) Tj ET');
        await writeFile(pdfPath, bytes.toString('latin1').replace('/Subtype /Type1', '/Subtype /Type3'), 'latin1');
        for (const purpose of ['visible-search', 'catalog'] as const) {
            expect(await extractPdfDocumentText(pdfPath, {}, { purpose })).toEqual([{ pageNumber: 1, text: '', textUnavailable: true }]);
        }

        expect(await readNativeOcrProbeTexts(pdfPath, [1])).toEqual([
            [1, expect.objectContaining({ status: 'unavailable', reason: 'unsupported-text' })],
        ]);

        // Appended-boxes reader rejects the unsupported page instead of returning empty items.
        await expect(readNativePageGeometry(pdfPath, [1])).rejects.toBeInstanceOf(UnsupportedPdfPageTextError);

        // Rust OCR selection fails closed on unsupported text rather than overwriting it.
        const selected = await selectOcrPages(pdfPath, [1], 'missing-only');
        expect(selected.outcome).toBe('failed');
        expect(selected.diagnostics).toContainEqual(
            expect.objectContaining({
                pageNumber: 1,
                severity: 'warning',
                code: 'OCR_EXISTING_TEXT_SKIPPED',
            }),
        );
    });

    it('reads zero-copy appended PDF views and rotated/cropped page viewports matching reference PDF.js', async () => {
        const dir = await ensureTempDir();
        const baseContent = [
            'BT /F1 12 Tf 72 720 Td (VisibleHeader) Tj ET',
            'BT 3 Tr /F1 12 Tf 72 400 Td (OldHiddenOcrLayer) Tj 0 Tr ET',
        ].join('\n');
        const strippedContent = 'BT /F1 12 Tf 72 720 Td (VisibleHeader) Tj ET';
        const base = buildMinimalSyntheticPdf(baseContent);
        const basePath = join(dir, 'hybrid-base.pdf');
        await writeFile(basePath, base.bytes);
        const increment = buildContentReplaceIncrement(base.bytes.byteLength, base.prevXrefOffset, strippedContent);

        const baseGeometry = await readNativePageGeometry(basePath, [1]);
        const strippedGeometry = await readNativePageGeometry(basePath, [1], increment);
        const combinedBytes = Uint8Array.from(Buffer.concat([base.bytes, Buffer.from(increment)]));
        const refStrippedGeometry = await readReferencePdfjsPageGeometry(combinedBytes, [1]);

        expect(baseGeometry.get(1)?.items.map((item) => item.str)).toEqual(['VisibleHeader', 'OldHiddenOcrLayer']);
        expect(strippedGeometry.get(1)?.items.map((item) => item.str)).toEqual(['VisibleHeader']);
        expectGeometryClose(strippedGeometry.get(1), refStrippedGeometry.get(1));
        // Base file on disk remains unmodified.
        expect(await readFile(basePath)).toEqual(base.bytes);

        // Rotated pages (0, 90, 180, 270) and non-zero CropBox origin match reference PDF.js viewports and text items.
        const rotatedDoc = await PDFDocument.create();
        const font = await rotatedDoc.embedFont(StandardFonts.Helvetica);
        for (const angle of [0, 90, 180, 270] as const) {
            const page = rotatedDoc.addPage([400, 600]);
            page.setCropBox(40, 60, 300, 460);
            page.setRotation(degrees(angle));
            page.drawText(`Rot${angle}`, { x: 100, y: 250, size: 16, font });
        }
        const rotatedPath = join(dir, 'rotated-cropped.pdf');
        await writeFile(rotatedPath, await rotatedDoc.save());

        const rustRotated = await readNativePageGeometry(rotatedPath, [1, 2, 3, 4]);
        const refRotated = await readReferencePdfjsPageGeometry(rotatedPath, [1, 2, 3, 4]);
        for (const pageNumber of [1, 2, 3, 4]) {
            expectGeometryClose(rustRotated.get(pageNumber), refRotated.get(pageNumber));
        }
    });

    it('rejects malformed forms and honors stamp, widget, cropped authored, ActualText, hidden sentinel, and degenerate painted-text OCR selection in the Rust engine', async () => {
        const dir = await ensureTempDir();

        // Malformed Form XObject dictionary fails closed in both ocr-probe and OCR selection.
        const damagedPath = join(dir, 'damaged-form.pdf');
        await writeFile(
            damagedPath,
            buildSyntheticPdf({
                pageExtra: '/MediaBox [0 0 600 800]',
                resourcesExtra: '/XObject << /Fm 6 0 R >>',
                content: '/Fm Do',
                extraObjects: ['6 0 obj\n<< /Type /XObject /Subtype /Form >>\nendobj\n'],
            }),
        );
        expect(await readNativeOcrProbeTexts(damagedPath, [1])).toEqual([
            [1, expect.objectContaining({ status: 'unavailable', reason: 'unsupported-text' })],
        ]);
        const damagedSelect = await selectOcrPages(damagedPath, [1], 'missing-only');
        expect(damagedSelect.outcome).toBe('failed');
        expect(damagedSelect.diagnostics).toContainEqual(
            expect.objectContaining({
                pageNumber: 1,
                severity: 'warning',
                code: 'OCR_EXISTING_TEXT_SKIPPED',
            }),
        );

        // Printable Stamp and text-widget appearance text keep the page out of OCR under all 3 policies.
        const apStream = 'BT /F1 12 Tf 10 15 Td (Author note) Tj ET';
        const stampPath = join(dir, 'stamp.pdf');
        await writeFile(
            stampPath,
            buildSyntheticPdf({
                pageExtra: '/MediaBox [0 0 600 800] /Annots [6 0 R]',
                content: '',
                extraObjects: [
                    '6 0 obj\n<< /Type /Annot /Subtype /Stamp /F 4 /Rect [50 700 250 740] /AP << /N 7 0 R >> >>\nendobj\n',
                    `7 0 obj\n<< /Type /XObject /Subtype /Form /BBox [0 0 200 40] /Resources << /Font << /F1 5 0 R >> >> /Length ${apStream.length} >>\nstream\n${apStream}\nendstream\nendobj\n`,
                ],
            }),
        );
        expect(await readNativeOcrProbeTexts(stampPath, [1])).toEqual([[1, { status: 'available', text: 'Author note' }]]);
        for (const policy of ['missing-only', 'replace-evb', 'replace-all'] as const) {
            expect((await selectOcrPages(stampPath, [1], policy)).outcome, `stamp ${policy}`).toBe('no-pages-to-process');
        }

        const widgetPath = join(dir, 'widget.pdf');
        await writeFile(
            widgetPath,
            buildSyntheticPdf({
                pageExtra: '/MediaBox [0 0 600 800] /Annots [6 0 R]',
                content: '',
                extraObjects: [
                    '6 0 obj\n<< /Type /Annot /Subtype /Widget /FT /Tx /T (NoteField) /V (Author note) /F 4 /Rect [50 700 250 740] /AP << /N 7 0 R >> >>\nendobj\n',
                    `7 0 obj\n<< /Type /XObject /Subtype /Form /BBox [0 0 200 40] /Resources << /Font << /F1 5 0 R >> >> /Length ${apStream.length} >>\nstream\n${apStream}\nendstream\nendobj\n`,
                ],
            }),
        );
        expect(await readNativeOcrProbeTexts(widgetPath, [1])).toEqual([[1, { status: 'available', text: 'Author note' }]]);
        for (const policy of ['missing-only', 'replace-evb', 'replace-all'] as const) {
            expect((await selectOcrPages(widgetPath, [1], policy)).outcome, `widget ${policy}`).toBe('no-pages-to-process');
        }

        // /ActualText logical heading is read in ocr-probe and keeps the page out of OCR.
        const cleanPath = join(dir, 'clean-actualtext.pdf');
        await writeFile(
            cleanPath,
            buildSyntheticPdf({
                pageExtra: '/MediaBox [0 0 600 800]',
                content: 'BT /F1 12 Tf 72 700 Td /Span << /ActualText (Logical Heading) >> BDC (Raw) Tj EMC ET',
            }),
        );
        expect(await readNativeOcrProbeTexts(cleanPath, [1])).toEqual([[1, { status: 'available', text: 'Logical Heading' }]]);
        expect((await selectOcrPages(cleanPath, [1], 'missing-only')).outcome).toBe('no-pages-to-process');

        // Cropped-only authored text keeps the page out of OCR across all 3 policies.
        const croppedOnlyPath = join(dir, 'cropped-authored.pdf');
        await writeFile(
            croppedOnlyPath,
            buildSyntheticPdf({
                pagesExtra: '/MediaBox [0 0 600 800] /CropBox [100 100 500 700]',
                content: 'BT /F1 12 Tf 15 760 Td (HIDDEN NATIVE) Tj ET',
            }),
        );
        for (const policy of ['missing-only', 'replace-evb', 'replace-all'] as const) {
            expect((await selectOcrPages(croppedOnlyPath, [1], policy)).outcome, `cropped ${policy}`).toBe('no-pages-to-process');
        }

        // The legacy sentinel string, written literally on a hidden-only page, counts as readable text, not as a failed probe.
        const sentinelPath = join(dir, 'hidden-sentinel.pdf');
        await writeFile(
            sentinelPath,
            buildSyntheticPdf({
                pageExtra: '/MediaBox [0 0 600 800]',
                content: 'BT 3 Tr /F1 12 Tf 72 700 Td ([text-probe-unavailable]) Tj 0 Tr ET',
            }),
        );
        for (const policy of ['missing-only', 'replace-evb', 'replace-all'] as const) {
            const result = await selectOcrPages(sentinelPath, [1], policy);
            expect(result.outcome, `sentinel ${policy}`).toBe(policy === 'replace-all' ? 'selected' : 'no-pages-to-process');
            expect(result.errors, `sentinel ${policy}`).toEqual([]);
        }

        // Hybrid scan pages with collapsed zero-width/zero-height painted text matrices are skipped safely,
        // while a positive-area painted folio is accepted for deduplicated hybrid OCR.
        const degenerateDoc = await PDFDocument.create();
        const font = await degenerateDoc.embedFont(StandardFonts.Helvetica);
        const scanImage = await degenerateDoc.embedPng(createWhiteGrayPng(100, 100));
        for (const [a, b, c, d] of [
            [0, 1, 0, 1],
            [1, 0, 1, 0],
            [1, 0, 0, 1],
        ] as const) {
            const page = degenerateDoc.addPage([500, 600]);
            page.setCropBox(50, 80, 250, 420);
            page.drawImage(scanImage, { x: 0, y: 0, width: 500, height: 600 });
            const fontKey = page.node.newFontDictionary(font.name, font.ref);
            page.pushOperators(
                beginText(),
                setFontAndSize(fontKey, 25),
                setTextMatrix(a, b, c, d, 120, 200),
                showText(font.encodeText('Folio')),
                endText(),
            );
        }
        const degeneratePath = join(dir, 'degenerate-hybrid.pdf');
        await writeFile(degeneratePath, await degenerateDoc.save());

        const degenerateSelection = await selectOcrPages(degeneratePath, [1, 2, 3], 'missing-only');
        expect(degenerateSelection.outcome).toBe('selected');
        expect(degenerateSelection.diagnostics.map((d) => ({ pageNumber: d.pageNumber, code: d.code, severity: d.severity }))).toEqual([
            { pageNumber: 1, code: 'OCR_EXISTING_TEXT_SKIPPED', severity: 'warning' },
            { pageNumber: 2, code: 'OCR_EXISTING_TEXT_SKIPPED', severity: 'warning' },
        ]);
    });

    it('extracts catalog vs visible-search projections, sparse page lists, and enforces single-page maxPageBytes via shared readPdfPageText', async () => {
        const dir = await ensureTempDir();
        const croppedPath = join(dir, 'cropped-actualtext.pdf');
        await writeFile(
            croppedPath,
            buildSyntheticPdf({
                pagesExtra: '/MediaBox [0 0 600 800] /CropBox [100 100 500 700]',
                content: [
                    'BT /F1 12 Tf 15 760 Td (CROPPED_OUTSIDE) Tj ET',
                    'BT /F1 12 Tf 150 400 Td /Span << /ActualText (LOGICAL_SPAN) >> BDC (RAW_SPAN) Tj EMC ET',
                ].join('\n'),
            }),
        );

        const catalogPages = await extractPdfDocumentText(croppedPath, {}, { purpose: 'catalog' });
        expect(catalogPages).toHaveLength(1);
        expect(catalogPages[0]!.text).toContain('CROPPED_OUTSIDE');
        expect(catalogPages[0]!.text).toContain('LOGICAL_SPAN');
        expect(catalogPages[0]!.text).not.toContain('RAW_SPAN');

        const visiblePages = await extractPdfDocumentText(croppedPath);
        expect(visiblePages).toHaveLength(1);
        expect(visiblePages[0]!.text).not.toContain('CROPPED_OUTSIDE');
        expect(visiblePages[0]!.text).toContain('RAW_SPAN');

        expect(await extractPdfDocumentText(croppedPath, {}, { maxPageBytes: 4 })).toEqual([{ pageNumber: 1, text: '', overBudget: true }]);
        expect(await extractPdfDocumentText(croppedPath, {}, { pageNumbers: [1, 99] })).toEqual(visiblePages);
    });
});

function buildSyntheticPdf({
    pagesExtra = '',
    pageExtra = '',
    content = '',
    resourcesExtra = '',
    extraObjects = [],
}: {
    pagesExtra?: string;
    pageExtra?: string;
    content?: string;
    resourcesExtra?: string;
    extraObjects?: string[];
}) {
    const objects = [
        '1 0 obj\n<< /Type /Catalog /Pages 2 0 R >>\nendobj\n',
        `2 0 obj\n<< /Type /Pages /Kids [3 0 R] /Count 1 ${pagesExtra} >>\nendobj\n`,
        `3 0 obj\n<< /Type /Page /Parent 2 0 R ${pageExtra} /Resources << /Font << /F1 5 0 R >> ${resourcesExtra} >> /Contents 4 0 R >>\nendobj\n`,
        `4 0 obj\n<< /Length ${content.length} >>\nstream\n${content}\nendstream\nendobj\n`,
        '5 0 obj\n<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>\nendobj\n',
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
    return Buffer.from(pdf, 'latin1');
}
