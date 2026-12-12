import { renameSync } from 'node:fs';
import { mkdtemp, readFile, rm, writeFile } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import { join, resolve } from 'node:path';
import { Worker } from 'node:worker_threads';
import { buildPdfWithUnsupportedText, EXPECTED_PARTIAL_PDF_TEXT, EXPECTED_VISIBLE_PDF_TEXT } from '@tests/helpers/pdfWithUnsupportedText';
import { PDFDocument, StandardFonts, degrees } from 'pdf-lib';
import { afterEach, describe, expect, it } from 'vitest';
import type { TPdfOcrNormalizedBox } from '@contracts/pdfOcrTextVisibility';
import {
    extractPdfAppendedPageTextBoxes,
    extractPdfPageTexts,
    extractPdfDocumentText,
    probePdfOcrPageBatchInWorker,
    type TExtractPdfPageTextPurpose,
} from '@electron/features/search/pdfTextExtraction';
import { buildNonEmbeddedCjkSearchFixtureBytes, NON_EMBEDDED_CJK_SEARCH_FIXTURE_QUERY } from '@tests/e2e/electron/helpers/fixtures';
import { createPdfjsNodeDocumentOptions } from '@tests/helpers/pdfjsNodeOracleOptions';
import {
    PDF_TEXT_WORKER_APPENDED_BOXES_RESULT_SCHEMA,
    PDF_TEXT_WORKER_EXTRACT_RESULT_SCHEMA,
    PDF_TEXT_WORKER_OCR_PROBE_RESULT_SCHEMA,
    readAuthorizedPdfTextAppendedBoxesBatch,
    readAuthorizedPdfTextExtractBatch,
    readAuthorizedPdfTextOcrProbeBatch,
} from '@electron/features/search/pdfTextWorkerProtocol';
import { openRustPdfViewerDocument, PDF_SOURCE_CHANGED_ERROR_MESSAGE } from '@electron/features/search/rustPdfViewerSource';
import { isWasmIntegrityError } from '@node-runtime/verifiedWasmLoader';
import { probePdfPageTextAndBoxes } from '@ocr-core/paintedTextBoxes';
import { readPdfPageText, type IPdfPageTextSource } from '@pdf-core/pdfPageText';
import * as v from 'valibot';

let tempDir: string | null = null;

async function ensureTempDir(): Promise<string> {
    tempDir ??= await mkdtemp(join(tmpdir(), 'evb-rust-pdf-text-worker-'));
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

async function runRealPdfTextWorker(workerData: Record<string, unknown>) {
    const workerPath = resolve('electron/features/search/pdfTextWorker.ts');
    const progressMessages: Array<{ pageNumber: number; bytesWritten?: number }> = [];
    return new Promise<{
        progressMessages: Array<{ pageNumber: number; bytesWritten?: number }>;
        result: { type: 'result'; ok: boolean; data?: unknown; error?: string };
    }>((resolvePromise, rejectPromise) => {
        const worker = new Worker(workerPath, {
            workerData,
            execArgv: ['--import', 'tsx'],
        });
        let settled = false;
        worker.on('message', (message: unknown) => {
            if (typeof message === 'object' && message !== null && (message as { type?: unknown }).type === 'progress') {
                progressMessages.push(message as { pageNumber: number; bytesWritten?: number });
                return;
            }
            settled = true;
            void worker.terminate();
            resolvePromise({
                progressMessages,
                result: message as { type: 'result'; ok: boolean; data?: unknown; error?: string },
            });
        });
        worker.on('error', (error) => {
            if (!settled) {
                settled = true;
                rejectPromise(error);
            }
        });
        worker.on('exit', (code) => {
            if (!settled) {
                settled = true;
                rejectPromise(new Error(`pdfTextWorker exited with code ${code} without posting a result`));
            }
        });
    });
}

describe('Rust EPPO op54 desktop search worker integration', () => {
    it('removes PDF.js runtime, asset snapshot, and DOM stubs from desktop search worker production modules', async () => {
        const searchFiles = [
            'electron/features/search/rustPdfViewerSource.ts',
            'electron/features/search/pdfTextExtraction.ts',
            'electron/features/search/pdfPageTexts.ts',
            'electron/features/search/pdfTextWorker.ts',
        ];
        for (const relativePath of searchFiles) {
            const source = await readFile(resolve(relativePath), 'utf8');
            expect(source, `${relativePath} must not import pdfjs-dist`).not.toMatch(/from\s+['"]pdfjs-dist/u);
            expect(source, `${relativePath} must not import domPolyfill`).not.toContain('domPolyfill');
            expect(source, `${relativePath} must not import getBundledPdfjsSnapshot`).not.toContain('getBundledPdfjsSnapshot');
        }

        // Run real extraction, OCR probe, and box extraction with `globalThis.DOMMatrix === undefined`.
        const originalDomMatrix = Object.getOwnPropertyDescriptor(globalThis, 'DOMMatrix');
        delete (globalThis as { DOMMatrix?: unknown }).DOMMatrix;
        try {
            expect(typeof globalThis.DOMMatrix).toBe('undefined');
            const fixture = resolve('tests/fixtures/browser/search/foreign-rtl.pdf');
            const pages = await extractPdfDocumentText(fixture, {}, { purpose: 'catalog' });
            expect(pages.map((p) => p.pageNumber)).toEqual([1, 2]);
            const probe = await probePdfOcrPageBatchInWorker({
                pdfPath: fixture,
                firstPage: 1,
                lastPage: 2,
                maxOutputBytes: 1024 * 1024,
            });
            expect(probe.warnings).toEqual([]);
            expect(probe.entries).toHaveLength(2);
            const boxes = await extractPdfAppendedPageTextBoxes({
                pdfPath: fixture,
                increment: new Uint8Array(0),
                pageNumbers: [1, 2],
            });
            expect(boxes.get(1)?.length).toBeGreaterThan(0);
            expect(boxes.get(2)?.length).toBeGreaterThan(0);
        } finally {
            if (originalDomMatrix !== undefined) {
                Object.defineProperty(globalThis, 'DOMMatrix', originalDomMatrix);
            }
        }
    });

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
        const rustProbe = await probePdfOcrPageBatchInWorker({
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

    it('honors cancellation even when an untagged page can skip the structure query', async () => {
        const controller = new AbortController();
        const pdfPath = resolve('tests/fixtures/pdf-text/s2-crop-boundary.pdf');
        const doc = await openRustPdfViewerDocument({ pdfPath, signal: controller.signal });
        try {
            const page = await doc.getPage(1);
            expect(await page.getStructTree()).toBeNull();
            controller.abort();
            await expect(page.getStructTree()).rejects.toMatchObject({ name: 'AbortError' });
        } finally {
            await doc.destroy();
        }
    });

    it('reads the same text and structure through a text page as through a full page', async () => {
        for (const relativePath of ['tests/fixtures/pdf-text/tagged-prose-table.pdf', 'tests/fixtures/pdf-text/s2-crop-boundary.pdf']) {
            const doc = await openRustPdfViewerDocument({ pdfPath: resolve(relativePath) });
            try {
                for (let pageNumber = 1; pageNumber <= doc.numPages; pageNumber += 1) {
                    const page = await doc.getPage(pageNumber);
                    const textPage = await doc.getTextPage(pageNumber);
                    const options = { applyActualText: true, includeAnnotationText: true, textBox: 'media' as const };
                    expect(await textPage.getTextContent(options), relativePath).toEqual(await page.getTextContent(options));
                    expect(await textPage.getStructTree(), relativePath).toEqual(await page.getStructTree());
                }
            } finally {
                await doc.destroy();
            }
        }
    });

    it('matches visible and appearance text independently across the catalog, search and OCR', async () => {
        const annotationFixtures = [
            'tests/fixtures/electron/generated-text.pdf',
            'tests/fixtures/electron/freetext-lifecycle-test.pdf',
            'tests/fixtures/electron/reader-highlight-replies.pdf',
        ];
        for (const relativePath of annotationFixtures) {
            const pdfPath = resolve(relativePath);
            const doc = await openRustPdfViewerDocument({ pdfPath });
            try {
                const page = await doc.getPage(1);
                expect(page.hasAnnotations, `${relativePath} hasAnnotations`).toBe(true);
                page.cleanup();
            } finally {
                await doc.destroy();
            }

            // Visible-search (`includeAnnotationText: false`) succeeds and matches reference PDF.js.
            const rustVisible = await extractPdfDocumentText(pdfPath, {}, { purpose: 'visible-search' });
            const refVisible = await readReferencePdfjsPageTexts(pdfPath, 'visible-search');
            expect(rustVisible, `${relativePath} visible-search`).toEqual(refVisible);

            const catalog = await extractPdfDocumentText(pdfPath, {}, { purpose: 'catalog' });
            expect(catalog, relativePath).toEqual(await readReferencePdfjsPageTexts(pdfPath, 'catalog'));
            const expected = await readReferencePdfjsPageTexts(pdfPath, 'ocr-probe');
            const probe = await probePdfOcrPageBatchInWorker({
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
        const probe = await probePdfOcrPageBatchInWorker({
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

    it('keeps readable pages around unsupported text through worker framing and continuation', async () => {
        const dir = await ensureTempDir();
        const pdfPath = join(dir, 'partial.pdf');
        await writeFile(pdfPath, await buildPdfWithUnsupportedText());
        for (const purpose of ['visible-search', 'catalog'] as const) {
            const path = join(dir, purpose + '.bin');
            const { result, progressMessages } = await runRealPdfTextWorker({
                op: 'extract-pages',
                pdfPath,
                outputPath: path,
                firstPage: 1,
                lastPage: 5,
                purpose,
                maxPageBytes: 1024,
                maxBatchBytes: 4096,
                maxResultBytes: 65536,
            });
            expect(result.ok, result.error).toBe(true);
            const batch = await readAuthorizedPdfTextExtractBatch(
                path,
                65536,
                v.parse(PDF_TEXT_WORKER_EXTRACT_RESULT_SCHEMA, result.data),
                {
                    lastPageNumber: 0,
                    sliceFirstPage: 1,
                    sliceLastPage: 5,
                    sliceAllowedPages: null,
                    sliceExpectedCount: 5,
                },
            );
            expect(progressMessages.map((m) => m.pageNumber)).toEqual([1, 2, 3, 4, 5]);
            const expected = purpose === 'visible-search' ? EXPECTED_VISIBLE_PDF_TEXT : EXPECTED_PARTIAL_PDF_TEXT;
            expect(batch.pages).toEqual(expected);
            expect(await extractPdfDocumentText(pdfPath, {}, { purpose, maxBatchBytes: 20 })).toEqual(expected);
        }
    });

    it('reports unavailable text instead of a blank page on unsupported font data', async () => {
        const pdfPath = join(await ensureTempDir(), 'invalid-type3.pdf');
        const { bytes } = buildMinimalSyntheticPdf('BT /F1 12 Tf 72 720 Td (unreadable) Tj ET');
        await writeFile(pdfPath, bytes.toString('latin1').replace('/Subtype /Type1', '/Subtype /Type3'), 'latin1');
        for (const purpose of ['visible-search', 'catalog'] as const) {
            expect(await extractPdfDocumentText(pdfPath, {}, { purpose })).toEqual([{ pageNumber: 1, text: '', textUnavailable: true }]);
        }

        const probe = await probePdfOcrPageBatchInWorker({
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

    it('enforces abort signals, source file witnesses, and verified WASM SHA-256 integrity', async () => {
        const dir = await ensureTempDir();
        const fixture = resolve('tests/fixtures/browser/search/foreign-rtl.pdf');

        // 1) Pre-aborted signal rejects immediately.
        const preAborted = new AbortController();
        preAborted.abort(new DOMException('canceled', 'AbortError'));
        await expect(extractPdfPageTexts(fixture, {}, () => undefined, preAborted.signal)).rejects.toMatchObject({ name: 'AbortError' });
        await expect(
            probePdfOcrPageBatchInWorker({
                pdfPath: fixture,
                firstPage: 1,
                lastPage: 1,
                maxOutputBytes: 1024,
                signal: preAborted.signal,
            }),
        ).rejects.toMatchObject({ name: 'AbortError' });
        await expect(
            extractPdfAppendedPageTextBoxes({
                pdfPath: fixture,
                increment: new Uint8Array(0),
                pageNumbers: [1],
                signal: preAborted.signal,
            }),
        ).rejects.toMatchObject({ name: 'AbortError' });

        // 2) Wrong SHA-256 fails closed with WasmIntegrityError.
        const badSha = '0'.repeat(64);
        await expect(extractPdfPageTexts(fixture, {}, () => undefined, undefined, { pageOpsWasmSha256: badSha })).rejects.toSatisfy(
            isWasmIntegrityError,
        );
        await expect(
            probePdfOcrPageBatchInWorker({
                pdfPath: fixture,
                firstPage: 1,
                lastPage: 1,
                maxOutputBytes: 1024,
                pageOpsWasmSha256: badSha,
            }),
        ).rejects.toSatisfy(isWasmIntegrityError);
        await expect(
            extractPdfAppendedPageTextBoxes({
                pdfPath: fixture,
                increment: new Uint8Array(0),
                pageNumbers: [1],
                pageOpsWasmSha256: badSha,
            }),
        ).rejects.toSatisfy(isWasmIntegrityError);

        // 3) Mid-extraction file replacement on disk trips the source witness check.
        const copyPath = join(dir, 'witness-doc.pdf');
        const replacementPath = join(dir, 'witness-replacement.pdf');
        const fixtureBytes = await readFile(fixture);
        await writeFile(copyPath, fixtureBytes);
        await writeFile(replacementPath, Buffer.concat([fixtureBytes, Buffer.from('\n%changed\n')]));

        let sawPage1 = false;
        await expect(
            extractPdfPageTexts(
                copyPath,
                {},
                (page) => {
                    if (page.pageNumber === 1) {
                        sawPage1 = true;
                        renameSync(replacementPath, copyPath);
                    }
                },
                undefined,
                {
                    purpose: 'catalog',
                    readMemoryStats: () => ({
                        used_heap_size: 16 * 1024 * 1024,
                        heap_size_limit: 96 * 1024 * 1024,
                        external_memory: 8 * 1024 * 1024,
                    }),
                },
            ),
        ).rejects.toThrow(PDF_SOURCE_CHANGED_ERROR_MESSAGE);
        expect(sawPage1).toBe(true);
    });

    it('executes pdfTextWorker.ts directly in a Node Worker thread without pdfjsAssetRoot for all three operations', async () => {
        const dir = await ensureTempDir();
        const fixture = resolve('tests/fixtures/browser/search/foreign-rtl.pdf');

        // 1) op: 'extract-pages'
        const extractOut = join(dir, 'extract.bin');
        const extractRun = await runRealPdfTextWorker({
            op: 'extract-pages',
            pdfPath: fixture,
            outputPath: extractOut,
            maxResultBytes: 1024 * 1024,
            firstPage: 1,
            lastPage: 2,
            purpose: 'catalog',
            maxPageBytes: 64 * 1024,
            maxBatchBytes: 64 * 1024,
        });
        expect(extractRun.result.ok).toBe(true);
        expect(extractRun.progressMessages.map((m) => m.pageNumber)).toEqual([1, 2]);
        const extractMeta = v.parse(PDF_TEXT_WORKER_EXTRACT_RESULT_SCHEMA, extractRun.result.data);
        const extractedBatch = await readAuthorizedPdfTextExtractBatch(extractOut, 1024 * 1024, extractMeta, {
            lastPageNumber: 0,
            sliceFirstPage: 1,
            sliceLastPage: 2,
            sliceAllowedPages: null,
            sliceExpectedCount: 2,
        });
        expect(extractedBatch.pages).toEqual([
            { pageNumber: 1, text: 'السلام عليكم\nاللغة العربية جميلة' },
            { pageNumber: 2, text: 'הַקְדְשָה וְהַטְהֶרֶה' },
        ]);

        // 2) op: 'probe-ocr-batch'
        const probeOut = join(dir, 'probe.bin');
        const probeRun = await runRealPdfTextWorker({
            op: 'probe-ocr-batch',
            pdfPath: fixture,
            outputPath: probeOut,
            maxResultBytes: 1024 * 1024,
            firstPage: 1,
            lastPage: 2,
            maxOutputBytes: 64 * 1024,
        });
        expect(probeRun.result.ok).toBe(true);
        const probeMeta = v.parse(PDF_TEXT_WORKER_OCR_PROBE_RESULT_SCHEMA, probeRun.result.data);
        const probedBatch = await readAuthorizedPdfTextOcrProbeBatch(probeOut, 1024 * 1024, probeMeta, {
            firstPage: 1,
            lastPage: 2,
        });
        expect(probedBatch.warnings).toEqual([]);
        expect(probedBatch.entries).toEqual([
            [1, { status: 'available', text: 'السلام عليكم\nاللغة العربية جميلة' }],
            [2, { status: 'available', text: 'הַקְדְשָה וְהַטְהֶרֶה' }],
        ]);

        // 3) op: 'extract-appended-text-boxes' with real incrementPath
        const base = buildMinimalSyntheticPdf(
            'BT /F1 12 Tf 72 720 Td (VisibleHeader) Tj ET\nBT 3 Tr /F1 12 Tf 72 400 Td (HiddenLine) Tj 0 Tr ET',
        );
        const basePath = join(dir, 'worker-base.pdf');
        const incPath = join(dir, 'worker-inc.bin');
        const boxesOut = join(dir, 'boxes.bin');
        await writeFile(basePath, base.bytes);
        await writeFile(
            incPath,
            buildContentReplaceIncrement(base.bytes.byteLength, base.prevXrefOffset, 'BT /F1 12 Tf 72 720 Td (VisibleHeader) Tj ET'),
        );
        const boxesRun = await runRealPdfTextWorker({
            op: 'extract-appended-text-boxes',
            pdfPath: basePath,
            incrementPath: incPath,
            outputPath: boxesOut,
            maxResultBytes: 1024 * 1024,
            pageNumbers: [1],
        });
        expect(boxesRun.result.ok).toBe(true);
        const boxesMeta = v.parse(PDF_TEXT_WORKER_APPENDED_BOXES_RESULT_SCHEMA, boxesRun.result.data);
        const boxesBatch = await readAuthorizedPdfTextAppendedBoxesBatch(boxesOut, 1024 * 1024, boxesMeta, new Set([1]));
        expect(boxesBatch.get(1)?.length).toBe(1);
    });
});
