import { existsSync } from 'node:fs';
import { mkdir, mkdtemp, readdir, readFile, rm, writeFile } from 'node:fs/promises';
import { basename, join } from 'node:path';
import { PDFDocument } from 'pdf-lib';
import * as v from 'valibot';
import { afterAll, afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { encodeOcrStructuredPageLayer } from '@contracts/ocrStructuredPageLayer';
import { requireRequestId } from '@contracts/shared';
import { readJpegJfifDensity } from '@pdf-core/addJpegJfifDensity';
import { resolvePdfRasterDimensions } from '@pdf-core/popplerPageGeometry';
import { buildCroppedFixturePdf, decodeImageRgba, EXACT_PAGE_GEOMETRY_TABLE_SCHEMA } from '@tests/helpers/croppedPdfFixture';
import { runDesktopEngine, shutdownDesktopEngine } from '@electron/engine';
import { extractPdfDocumentText } from '@electron/features/search/pdfTextExtraction';
import { getHostResourceProfileSnapshot, initializeHostResourceProfile } from '@electron/resources/hostResourceProfile';
import { configureMainJobBroker } from '@electron/resources/jobBroker';

const POPPLER_BINARIES = new Set(['pdftoppm', 'pdfinfo', 'pdftotext', 'pdfimages']);

const state = vi.hoisted(() => ({
    tempRoot: '',
    productPopplerCalls: 0,
}));

vi.mock('@electron/utils/nativeChildProcess', async (importOriginal) => {
    const actual = await importOriginal<typeof import('@electron/utils/nativeChildProcess')>();
    return {
        ...actual,
        spawnNativeChildProcess: (...args: Parameters<typeof actual.spawnNativeChildProcess>) => {
            const binaryName = basename(args[0])
                .toLowerCase()
                .replace(/\.exe$/u, '');
            if (POPPLER_BINARIES.has(binaryName)) {
                state.productPopplerCalls += 1;
                throw new Error(`Unexpected product-side Poppler invocation: ${args[0]} ${args[1].join(' ')}`);
            }
            return actual.spawnNativeChildProcess(...args);
        },
    };
});

vi.mock('electron', () => ({
    app: {
        isPackaged: false,
        isReady: () => true,
        getPath: () => state.tempRoot,
    },
    BrowserWindow: class MockBrowserWindow {},
}));

vi.mock('@electron/utils/appTempDir', () => ({
    getAppTempDir: () => state.tempRoot,
}));

const { createRasterPrintHtmlPath } = await import('@electron/utils/printHandoff');
const { exportPdfPagesAsImages } = await import('@electron/features/image-export/main/export');
const { optimizePdfToFile } = await import('@electron/features/documents/main/pdfOptimization');

try {
    configureMainJobBroker(getHostResourceProfileSnapshot());
} catch {
    configureMainJobBroker(
        initializeHostResourceProfile({
            app: { getGPUFeatureStatus: () => ({}) } as never,
            performanceMode: 'auto',
        }),
    );
}

function parsePrintHtmlPages(html: string) {
    const pageRules = Array.from(html.matchAll(/@page page-(\d+)\s*\{\s*size:\s*([0-9.]+)pt\s+([0-9.]+)pt;/gu)).map((m) => ({
        pageNumber: Number.parseInt(m[1]!, 10),
        widthPts: Number.parseFloat(m[2]!),
        heightPts: Number.parseFloat(m[3]!),
    }));
    const imageFiles = Array.from(html.matchAll(/<img src="([^"]+)"/gu)).map((m) => m[1]!);
    return { pageRules, imageFiles };
}

describe('Electron page output without Poppler', () => {
    let tempDir = '';

    beforeEach(async () => {
        await mkdir(join(process.cwd(), '.devkit'), { recursive: true });
        tempDir = await mkdtemp(join(process.cwd(), '.devkit', 'ws14a-integration-'));
        state.tempRoot = tempDir;
        state.productPopplerCalls = 0;
    });

    afterEach(async () => {
        expect(state.productPopplerCalls).toBe(0);
        if (tempDir) {
            await rm(tempDir, { force: true, recursive: true });
            tempDir = '';
        }
    });

    afterAll(async () => {
        await shutdownDesktopEngine();
    });

    it('runs export, raster print, optimization, visible-page search, and OCR cleanly via evb-engine with zero product-side Poppler calls', async () => {
        // Build a cropped, Real-rotated PDF with visible & hidden text plus a noisy image so every sibling path runs for real.
        const fixturePdf = await buildCroppedFixturePdf(join(tempDir, 'no-pdfinfo-sibling-fixture.pdf'), [
            {
                mediaBox: [0, 0, 200, 100],
                cropBox: [20, 10, 180, 90],
                realRotation: '90.0',
                markers: [{ x: 20, y: 10, width: 35, height: 35, color: { r: 220, g: 20, b: 20 } }],
                embeddedImage: {
                    widthPx: 600,
                    heightPx: 300,
                    x: 20,
                    y: 10,
                    width: 160,
                    height: 80,
                    color: '#f0f0f0',
                    noisy: true,
                },
            },
        ]);

        // Also create a cropped text PDF for visible-page search verification.
        const searchDoc = await PDFDocument.create();
        const searchPage = searchDoc.addPage([400, 260]);
        searchPage.setCropBox(0, 0, 200, 260);
        searchPage.drawText('VISIBLE_WITHOUT_PDFINFO', { x: 10, y: 160, size: 10 });
        searchPage.drawText('HIDDEN_OUTSIDE_CROP', { x: 260, y: 160, size: 10 });
        const searchPdf = join(tempDir, 'no-pdfinfo-search.pdf');
        await writeFile(searchPdf, await searchDoc.save());

        // 1. Image export (runs on evb-engine image-export with zero product-side Poppler)
        const exported = await exportPdfPagesAsImages(fixturePdf, join(tempDir, 'no-pdfinfo-export.png'));
        expect(exported).toHaveLength(1);
        const exportedImg = await decodeImageRgba(exported[0]!);
        expect(exportedImg.height).toBeGreaterThan(exportedImg.width);
        const exportedTopLeft = exportedImg.samplePixel(exportedImg.width * 0.2, exportedImg.height * 0.1);
        expect(exportedTopLeft.r).toBeGreaterThan(170);
        expect(exportedTopLeft.g).toBeLessThan(80);
        expect(exportedTopLeft.b).toBeLessThan(80);

        // 2. Raster print handoff (runs on evb-engine image-export print mode at 180 DPI with zero product-side Poppler)
        const printJob = await createRasterPrintHtmlPath(fixturePdf, 'No Pdfinfo Print');
        expect(printJob).not.toBeNull();
        const { pageRules, imageFiles } = parsePrintHtmlPages(await readFile(printJob!.htmlPath, 'utf8'));
        expect(pageRules).toEqual([{ pageNumber: 1, widthPts: 80, heightPts: 160 }]);
        expect(imageFiles).toHaveLength(1);
        const printWorkEntries = (await readdir(printJob!.workDir)).sort();
        expect(printWorkEntries.filter((name) => name.endsWith('.bin') || name.endsWith('.ppm') || name.endsWith('.pgm'))).toHaveLength(0);
        const printJpegName = printWorkEntries.find((name) => name.endsWith('.jpg'));
        expect(printJpegName).toBeDefined();
        const printJpegPath = join(printJob!.workDir, printJpegName!);
        expect(readJpegJfifDensity(await readFile(printJpegPath))).toEqual({ xDpi: 180, yDpi: 180 });
        const printJpegImg = await decodeImageRgba(printJpegPath);
        expect({ width: printJpegImg.width, height: printJpegImg.height }).toEqual({ width: 200, height: 400 });
        const printTopLeft = printJpegImg.samplePixel(printJpegImg.width * 0.2, printJpegImg.height * 0.1);
        expect(printTopLeft.r).toBeGreaterThan(170);
        expect(printTopLeft.g).toBeLessThan(80);
        expect(printTopLeft.b).toBeLessThan(80);

        // 3. Raster PDF optimization (runs on evb-engine optimize with zero product-side Poppler)
        const optimizedPdf = join(tempDir, 'no-pdfinfo-optimized.pdf');
        const optResult = await optimizePdfToFile(
            fixturePdf,
            optimizedPdf,
            { preset: 'balancedScanned' },
            { requestId: requireRequestId('w05-no-pdfinfo-opt') },
        );
        expect(optResult.outcome).toBe('saved');
        expect(existsSync(optimizedPdf)).toBe(true);

        // 4. Visible-page search (full stream + page-scoped assistant read)
        const { readPdfPageTexts, streamPdfPageTexts } = await import('@electron/features/search/pdfPageTexts');
        const streamed: string[] = [];
        for await (const page of streamPdfPageTexts(searchPdf, { visiblePageOnly: true })) {
            streamed.push(page.text);
        }
        expect(streamed.join('\n')).toContain('VISIBLE_WITHOUT_PDFINFO');
        expect(streamed.join('\n')).not.toContain('HIDDEN_OUTSIDE_CROP');
        const scoped = await readPdfPageTexts(searchPdf, [1], undefined, { visiblePageOnly: true });
        expect(scoped[0]!.text).toContain('VISIBLE_WITHOUT_PDFINFO');
        expect(scoped[0]!.text).not.toContain('HIDDEN_OUTSIDE_CROP');

        // 5. OCR page geometry + searchable PDF text layer injection via evb-engine
        const searchGeometry = v.parse(
            EXACT_PAGE_GEOMETRY_TABLE_SCHEMA,
            (await runDesktopEngine({ kind: 'pdf-operation', options: { operation: 'readPageSizes' } }, [searchPdf])).report.data,
        );
        const ocrPageGeom = searchGeometry.pages.find((entry) => entry.pageNumber === 1);
        expect(ocrPageGeom).toBeDefined();
        const ocrDims = resolvePdfRasterDimensions(ocrPageGeom!, 150);
        expect(ocrDims.widthPx).toBeGreaterThan(0);
        expect(ocrDims.heightPx).toBeGreaterThan(0);
        const layerPath = join(tempDir, 'no-pdfinfo-ocr-layer.json');
        await writeFile(
            layerPath,
            encodeOcrStructuredPageLayer({
                rasterWidthPx: ocrDims.widthPx,
                rasterHeightPx: ocrDims.heightPx,
                blocks: [
                    {
                        lines: [
                            {
                                bbox: [20, 40, 200, 80],
                                direction: 'ltr',
                                words: [{ text: 'OCR_SURVIVED', bbox: [20, 40, 200, 80], direction: 'ltr', spaceAfter: false }],
                            },
                        ],
                    },
                ],
            }),
        );
        const ocrOutPdf = join(tempDir, 'w05-no-pdfinfo-ocr-write-merged.pdf');
        await runDesktopEngine(
            {
                kind: 'pdf-operation',
                options: {
                    operation: 'ocrTextLayer',
                    afterPage: 1,
                    payload: { pages: [{ pageNumber: 1, source: 0 }] },
                },
            },
            [searchPdf, layerPath],
            { outputPath: ocrOutPdf },
        );
        expect(existsSync(ocrOutPdf)).toBe(true);
        const ocrExtracted = await extractPdfDocumentText(ocrOutPdf);
        expect(ocrExtracted[0]!.text).toContain('OCR_SURVIVED');
        expect(state.productPopplerCalls).toBe(0);
    });
});
