import { mkdtemp, readFile, rm, writeFile } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import { join, resolve } from 'node:path';
import { buildPdfWithUnsupportedText, EXPECTED_VISIBLE_PDF_TEXT } from '@tests/helpers/pdfWithUnsupportedText';
import { PDFDocument, StandardFonts, degrees } from 'pdf-lib';
import { afterEach, describe, expect, it } from 'vitest';
import type { TPdfOcrNormalizedBox } from '@contracts/pdfOcrTextVisibility';
import { readNativeTextPages, extractPdfDocumentText, type TExtractPdfPageTextPurpose } from '@electron/features/search/pdfTextExtraction';
import { buildNonEmbeddedCjkSearchFixtureBytes, NON_EMBEDDED_CJK_SEARCH_FIXTURE_QUERY } from '@tests/e2e/electron/helpers/fixtures';
import { createPdfjsNodeDocumentOptions } from '@tests/helpers/pdfjsNodeOracleOptions';
import { extractPdfAppendedPageTextBoxes, probePdfOcrPageBatches } from '@electron/features/search/pdfPageTexts';
import { probePdfPageTextAndBoxes } from '@ocr-core/paintedTextBoxes';
import { readPdfPageText, type IPdfPageTextSource } from '@pdf-core/pdfPageText';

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

async function readReferencePdfjsBoxes(pdfSource: string | Uint8Array, pageNumbers: readonly number[]) {
    const { getDocument } = await loadReferencePdfjs();
    const loadingTask = getDocument({
        ...(typeof pdfSource === 'string' ? { url: pdfSource } : { data: pdfSource }),
        ...createPdfjsNodeDocumentOptions(),
    });
    try {
        const doc = await loadingTask.promise;
        const boxesByPage = new Map<number, TPdfOcrNormalizedBox[]>();
        for (const pageNumber of pageNumbers) {
            const page = await doc.getPage(pageNumber);
            try {
                const probe = await probePdfPageTextAndBoxes(page, '');
                if (probe.boxes !== undefined) {
                    boxesByPage.set(pageNumber, probe.boxes);
                }
            } finally {
                page.cleanup();
            }
        }
        return boxesByPage;
    } finally {
        await loadingTask.destroy();
    }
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

function expectBoxesClose(
    actual: readonly TPdfOcrNormalizedBox[] | undefined,
    expected: readonly TPdfOcrNormalizedBox[] | undefined,
    maxDelta = 0.01,
) {
    expect(actual).toBeDefined();
    expect(expected).toBeDefined();
    expect(actual!.length).toBe(expected!.length);
    for (let i = 0; i < expected!.length; i += 1) {
        for (let coord = 0; coord < 4; coord += 1) {
            expect(Math.abs(actual![i]![coord]! - expected![i]![coord]!)).toBeLessThanOrEqual(maxDelta);
        }
    }
}

async function probeText({
    pdfPath,
    firstPage,
    lastPage,
    maxOutputBytes,
}: {
    pdfPath: string;
    firstPage: number;
    lastPage: number;
    maxOutputBytes: number;
}) {
    const warnings: string[] = [];
    const results = await probePdfOcrPageBatches({
        pdfPath,
        batches: [{ firstPage, lastPage }],
        maxOutputBytes,
        timeoutMs: 30_000,
        signal: new AbortController().signal,
        onWarning: (message) => warnings.push(message),
    });
    return { entries: [...results], warnings };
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

        // Verify OCR probe and painted-box geometry parity on mixed/invisible OCR fixture.
        const rtlOcrPath = resolve('tests/fixtures/browser/rtl-ocr/saved-rtl-ocr.pdf');
        const rustProbe = await probeText({
            pdfPath: rtlOcrPath,
            firstPage: 1,
            lastPage: 2,
            maxOutputBytes: 4 * 1024 * 1024,
        });
        const refProbe = await readReferencePdfjsPageTexts(rtlOcrPath, 'ocr-probe');
        expect(rustProbe.warnings).toEqual([]);
        expect(rustProbe.entries).toEqual(refProbe.map((p) => [p.pageNumber, { status: 'available', text: p.text }]));

        const rustBoxes = await extractPdfAppendedPageTextBoxes({
            pdfPath: rtlOcrPath,
            increment: new Uint8Array(0),
            pageNumbers: [1, 2],
        });
        const refBoxes = await readReferencePdfjsBoxes(rtlOcrPath, [1, 2]);
        expectBoxesClose(rustBoxes.get(1), refBoxes.get(1));
        expectBoxesClose(rustBoxes.get(2), refBoxes.get(2));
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
            const probe = await probeText({
                pdfPath,
                firstPage: 1,
                lastPage: 1,
                maxOutputBytes: 4 * 1024 * 1024,
            });
            expect(probe.entries, relativePath).toEqual([[1, { status: 'available', text: expected[0]!.text }]]);
            expect(probe.warnings).toEqual([]);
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
        const probe = await probeText({
            pdfPath,
            firstPage: 1,
            lastPage: 1,
            maxOutputBytes: 4 * 1024 * 1024,
        });
        expect(probe.entries).toEqual([[1, { status: 'available', text: reference[0]!.text }]]);
        expect(probe.warnings).toEqual([]);
        const boxes = await extractPdfAppendedPageTextBoxes({ pdfPath, increment: new Uint8Array(0), pageNumbers: [1] });
        expectBoxesClose(boxes.get(1), (await readReferencePdfjsBoxes(pdfPath, [1])).get(1));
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

        const probe = await probeText({
            pdfPath,
            firstPage: 1,
            lastPage: 1,
            maxOutputBytes: 4 * 1024 * 1024,
        });
        expect(probe.entries).toEqual([[1, expect.objectContaining({ status: 'unavailable', reason: 'unsupported-text' })]]);
        expect(probe.warnings).toHaveLength(1);

        // Painted-text box probe must omit the unsupported page rather than returning `[]`.
        const boxes = await extractPdfAppendedPageTextBoxes({
            pdfPath,
            increment: new Uint8Array(0),
            pageNumbers: [1],
        });
        expect(boxes.has(1)).toBe(false);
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

        const baseBoxes = await extractPdfAppendedPageTextBoxes({
            pdfPath: basePath,
            increment: new Uint8Array(0),
            pageNumbers: [1],
        });
        const strippedBoxes = await extractPdfAppendedPageTextBoxes({
            pdfPath: basePath,
            increment,
            pageNumbers: [1],
        });
        const combinedBytes = Uint8Array.from(Buffer.concat([base.bytes, Buffer.from(increment)]));
        const refStrippedBoxes = await readReferencePdfjsBoxes(combinedBytes, [1]);

        expect(baseBoxes.get(1)?.length).toBe(2);
        expect(strippedBoxes.get(1)?.length).toBe(1);
        expectBoxesClose(strippedBoxes.get(1), refStrippedBoxes.get(1));
        // Base file on disk remains unmodified.
        expect(await readFile(basePath)).toEqual(base.bytes);

        // Rotated pages (90, 180, 270) and non-zero CropBox origin match reference PDF.js boxes.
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

        const rustRotated = await extractPdfAppendedPageTextBoxes({
            pdfPath: rotatedPath,
            increment: new Uint8Array(0),
            pageNumbers: [1, 2, 3, 4],
        });
        const refRotated = await readReferencePdfjsBoxes(rotatedPath, [1, 2, 3, 4]);
        for (const pageNumber of [1, 2, 3, 4]) {
            expectBoxesClose(rustRotated.get(pageNumber), refRotated.get(pageNumber));
        }
    });

    it('rejects malformed forms and reads stamp text and ActualText through the Rust OCR probe', async () => {
        const dir = await ensureTempDir();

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
        const damaged = await probeText({
            pdfPath: damagedPath,
            firstPage: 1,
            lastPage: 1,
            maxOutputBytes: 64 * 1024 * 1024,
        });
        expect(damaged.entries).toEqual([[1, expect.objectContaining({ status: 'unavailable', reason: 'unsupported-text' })]]);
        expect(damaged.warnings).toHaveLength(1);

        // A page with text only in the stamp appearance is not blank.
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
        const stamp = await probeText({
            pdfPath: stampPath,
            firstPage: 1,
            lastPage: 1,
            maxOutputBytes: 64 * 1024 * 1024,
        });
        expect(stamp.entries).toEqual([[1, { status: 'available', text: 'Author note' }]]);
        expect(stamp.warnings).toEqual([]);

        const cleanPath = join(dir, 'clean-actualtext.pdf');
        await writeFile(
            cleanPath,
            buildSyntheticPdf({
                pageExtra: '/MediaBox [0 0 600 800]',
                content: 'BT /F1 12 Tf 72 700 Td /Span << /ActualText (Logical Heading) >> BDC (Raw) Tj EMC ET',
            }),
        );
        const clean = await probeText({
            pdfPath: cleanPath,
            firstPage: 1,
            lastPage: 1,
            maxOutputBytes: 64 * 1024 * 1024,
        });
        expect(clean.entries).toEqual([[1, { status: 'available', text: 'Logical Heading' }]]);
        expect(clean.warnings).toEqual([]);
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
