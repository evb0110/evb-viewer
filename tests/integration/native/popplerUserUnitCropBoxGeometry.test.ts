import { existsSync } from 'node:fs';
import { mkdir, mkdtemp, readdir, readFile, rm, writeFile } from 'node:fs/promises';
import { basename, join } from 'node:path';
import { createCanvas, loadImage } from '@napi-rs/canvas';
import { decodePng } from '@scripts/lib/raster-io-codec.mjs';
import { PDFDocument, PDFName, PDFNumber, PDFString, rgb } from 'pdf-lib';
import * as pdfjsLib from 'pdfjs-dist/legacy/build/pdf.mjs';
import * as v from 'valibot';
import { afterAll, afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { encodeOcrStructuredPageLayer } from '@contracts/ocrStructuredPageLayer';
import { requireRequestId } from '@contracts/shared';
import { readJpegJfifDensity } from '@pdf-core/addJpegJfifDensity';
import { resolvePdfRasterDimensions } from '@pdf-core/popplerPageGeometry';
import { runDesktopEngine, shutdownDesktopEngine } from '@electron/engine';
import { extractPdfDocumentText } from '@electron/features/search/pdfTextExtraction';
import { getHostResourceProfileSnapshot, initializeHostResourceProfile } from '@electron/resources/hostResourceProfile';
import { configureMainJobBroker } from '@electron/resources/jobBroker';

const POPPLER_BINARIES = new Set(['pdftoppm', 'pdfinfo', 'pdftotext', 'pdfimages']);

const EXACT_PAGE_GEOMETRY_TABLE_SCHEMA = v.object({
    pageCount: v.number(),
    pages: v.array(
        v.object({
            pageNumber: v.number(),
            xPoints: v.number(),
            yPoints: v.number(),
            widthPoints: v.number(),
            heightPoints: v.number(),
            rotation: v.number(),
            userUnit: v.number(),
        }),
    ),
});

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

interface IRgbColor {
    r: number;
    g: number;
    b: number;
}

interface IMarkerSpec {
    x: number;
    y: number;
    width: number;
    height: number;
    color: IRgbColor;
}

interface ITestPageSpec {
    mediaBox: [number, number, number, number];
    cropBox?: [number, number, number, number];
    rotation?: number;
    realRotation?: '90.0' | '0.0';
    parentRotation?: number;
    userUnit?: number;
    markers?: IMarkerSpec[];
    annotation?: boolean;
    embeddedImage?: {
        widthPx: number;
        heightPx: number;
        x: number;
        y: number;
        width: number;
        height: number;
        color: string;
        noisy?: boolean;
    };
}

async function buildFixturePdf(outputPath: string, pages: readonly ITestPageSpec[]) {
    const pdf = await PDFDocument.create();
    for (const spec of pages) {
        const [mx0, my0, mx1, my1] = spec.mediaBox;
        const page = pdf.addPage([mx1 - mx0, my1 - my0]);
        page.setMediaBox(mx0, my0, mx1 - mx0, my1 - my0);
        if (spec.cropBox) {
            const [cx0, cy0, cx1, cy1] = spec.cropBox;
            page.setCropBox(cx0, cy0, cx1 - cx0, cy1 - cy0);
        }
        if (spec.parentRotation !== undefined) {
            pdf.catalog.Pages().set(PDFName.of('Rotate'), PDFNumber.of(spec.parentRotation));
        }
        if (spec.realRotation === '90.0') {
            // 4-byte placeholder replaced in-place with "90.0" to keep every xref offset exact.
            page.node.set(PDFName.of('Rotate'), PDFNumber.of(4500));
        } else if (spec.realRotation === '0.0') {
            // 3-byte placeholder replaced in-place with "0.0" to keep every xref offset exact.
            page.node.set(PDFName.of('Rotate'), PDFNumber.of(450));
        } else if (spec.rotation !== undefined && spec.rotation !== 0) {
            page.node.set(PDFName.of('Rotate'), PDFNumber.of(spec.rotation));
        }
        if (spec.userUnit !== undefined && spec.userUnit !== 1) {
            page.node.set(PDFName.of('UserUnit'), PDFNumber.of(spec.userUnit));
        }
        // Paint light background across the full MediaBox so markers stand out cleanly.
        page.drawRectangle({
            x: mx0,
            y: my0,
            width: mx1 - mx0,
            height: my1 - my0,
            color: rgb(0.96, 0.96, 0.96),
        });
        if (spec.embeddedImage) {
            const canvas = createCanvas(spec.embeddedImage.widthPx, spec.embeddedImage.heightPx);
            const ctx = canvas.getContext('2d');
            let embedded;
            if (spec.embeddedImage.noisy) {
                const img = ctx.createImageData(canvas.width, canvas.height);
                let seed = 0x12345678;
                for (let i = 0; i < img.data.length; i += 4) {
                    seed = (seed * 1664525 + 1013904223) >>> 0;
                    img.data[i] = 200 + (seed & 47);
                    img.data[i + 1] = 200 + ((seed >>> 8) & 47);
                    img.data[i + 2] = 200 + ((seed >>> 16) & 47);
                    img.data[i + 3] = 255;
                }
                ctx.putImageData(img, 0, 0);
                // Quality-100 JPEG is large on disk, so raster re-encode at Q60 strictly shrinks it.
                embedded = await pdf.embedJpg(canvas.toBuffer('image/jpeg', 100));
            } else {
                ctx.fillStyle = spec.embeddedImage.color;
                ctx.fillRect(0, 0, canvas.width, canvas.height);
                embedded = await pdf.embedPng(canvas.toBuffer('image/png'));
            }
            page.drawImage(embedded, {
                x: spec.embeddedImage.x,
                y: spec.embeddedImage.y,
                width: spec.embeddedImage.width,
                height: spec.embeddedImage.height,
            });
        }
        for (const marker of spec.markers ?? []) {
            page.drawRectangle({
                x: marker.x,
                y: marker.y,
                width: marker.width,
                height: marker.height,
                color: rgb(marker.color.r / 255, marker.color.g / 255, marker.color.b / 255),
            });
        }
        if (spec.annotation) {
            const annotRef = pdf.context.register(
                pdf.context.obj({
                    Type: PDFName.of('Annot'),
                    Subtype: PDFName.of('Text'),
                    Rect: [mx0 + 20, my0 + 20, mx0 + 44, my0 + 44],
                    Contents: PDFString.of('Preserved WS-14a note'),
                }),
            );
            page.node.set(PDFName.of('Annots'), pdf.context.obj([annotRef]));
        }
    }
    const hasRealRotation = pages.some((spec) => spec.realRotation !== undefined);
    const savedBytes = await pdf.save(hasRealRotation ? { useObjectStreams: false } : undefined);
    if (hasRealRotation) {
        const buffer = Buffer.from(savedBytes);
        const replacements: Array<[Buffer, Buffer]> = [
            [Buffer.from('/Rotate 4500', 'ascii'), Buffer.from('/Rotate 90.0', 'ascii')],
            [Buffer.from('/Rotate 450', 'ascii'), Buffer.from('/Rotate 0.0', 'ascii')],
        ];
        let count = 0;
        for (const [placeholder, replacement] of replacements) {
            let offset = buffer.indexOf(placeholder);
            while (offset !== -1) {
                replacement.copy(buffer, offset);
                count += 1;
                offset = buffer.indexOf(placeholder, offset + placeholder.length);
            }
        }
        expect(count).toBeGreaterThan(0);
        await writeFile(outputPath, buffer);
        return outputPath;
    }
    await writeFile(outputPath, savedBytes);
    return outputPath;
}

async function decodeImageRgba(imagePath: string) {
    const bytes = await readFile(imagePath);
    if (imagePath.endsWith('.png')) {
        const png = decodePng(bytes);
        return {
            width: png.width,
            height: png.height,
            samplePixel: (x: number, y: number): IRgbColor => {
                const px = Math.max(0, Math.min(png.width - 1, Math.floor(x)));
                const py = Math.max(0, Math.min(png.height - 1, Math.floor(y)));
                const offset = (py * png.width + px) * png.channels;
                return {
                    r: png.data[offset]!,
                    g: png.data[offset + 1]!,
                    b: png.data[offset + 2]!,
                };
            },
        };
    }
    const img = await loadImage(bytes);
    const canvas = createCanvas(img.width, img.height);
    const ctx = canvas.getContext('2d');
    ctx.drawImage(img, 0, 0);
    const data = ctx.getImageData(0, 0, img.width, img.height).data;
    return {
        width: img.width,
        height: img.height,
        samplePixel: (x: number, y: number): IRgbColor => {
            const px = Math.max(0, Math.min(img.width - 1, Math.floor(x)));
            const py = Math.max(0, Math.min(img.height - 1, Math.floor(y)));
            const offset = (py * img.width + px) * 4;
            return {
                r: data[offset]!,
                g: data[offset + 1]!,
                b: data[offset + 2]!,
            };
        },
    };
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

describe('Poppler UserUnit and canonical CropBox geometry (WS-14a)', () => {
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

    it('matches PDF.js OCR raster pixel grids on UserUnit, rotated, disjoint, and partial-crop pages and writes readable OCR text layers', async () => {
        const ocrPdf = await buildFixturePdf(join(tempDir, 'ocr-matrix.pdf'), [
            {
                mediaBox: [0, 0, 200, 200],
                userUnit: 2,
            },
            {
                mediaBox: [0, 0, 200, 300],
                rotation: 90,
                userUnit: 2,
            },
            {
                mediaBox: [0, 0, 200, 200],
                cropBox: [250, 250, 400, 400],
            },
            {
                mediaBox: [-100, -50, 200, 250],
                cropBox: [-64, -14, 164, 178],
                rotation: 90,
            },
        ]);

        const geometryTable = v.parse(
            EXACT_PAGE_GEOMETRY_TABLE_SCHEMA,
            (await runDesktopEngine({ kind: 'pdf-operation', options: { operation: 'readPageSizes' } }, [ocrPdf])).report.data,
        );
        expect(geometryTable.pageCount).toBe(4);
        const loadingTask = pdfjsLib.getDocument({ data: new Uint8Array(await readFile(ocrPdf)) });
        const pdfjsDoc = await loadingTask.promise;
        const dpi = 144;
        const renderedSizes: Array<{ width: number; height: number }> = [];

        try {
            for (const pageNumber of [1, 2, 3, 4]) {
                const pageGeometry = geometryTable.pages.find((entry) => entry.pageNumber === pageNumber);
                expect(pageGeometry).toBeDefined();
                const dims = resolvePdfRasterDimensions(pageGeometry!, dpi);

                const pdfjsPage = await pdfjsDoc.getPage(pageNumber);
                const viewport = pdfjsPage.getViewport({ scale: dpi / 72 });
                const pdfjsSize = {
                    width: Math.max(1, Math.ceil(viewport.width)),
                    height: Math.max(1, Math.ceil(viewport.height)),
                };

                const desktopSize = {
                    width: dims.widthPx,
                    height: dims.heightPx,
                };
                renderedSizes.push(desktopSize);
                expect(desktopSize).toEqual(pdfjsSize);
                pdfjsPage.cleanup();
            }
        } finally {
            await loadingTask.destroy();
        }

        // Write an OCR text layer onto page 1 (UserUnit=2, 800x800 physical raster at 144 DPI) and verify readback.
        const layerPath = join(tempDir, 'page-1.layer.json');
        await writeFile(
            layerPath,
            encodeOcrStructuredPageLayer({
                rasterWidthPx: renderedSizes[0]!.width,
                rasterHeightPx: renderedSizes[0]!.height,
                blocks: [
                    {
                        lines: [
                            {
                                bbox: [80, 80, 420, 140],
                                direction: 'ltr',
                                words: [
                                    { text: 'UserUnit', bbox: [80, 80, 240, 140], direction: 'ltr', spaceAfter: true },
                                    { text: 'Aligned', bbox: [260, 80, 420, 140], direction: 'ltr', spaceAfter: false },
                                ],
                            },
                        ],
                    },
                ],
            }),
        );
        const searchablePdfPath = join(tempDir, 'ws14a-ocr-write-merged.pdf');
        await runDesktopEngine(
            {
                kind: 'pdf-operation',
                options: {
                    operation: 'ocrTextLayer',
                    afterPage: 1,
                    payload: { pages: [{ pageNumber: 1, source: 0 }] },
                },
            },
            [ocrPdf, layerPath],
            { outputPath: searchablePdfPath },
        );
        const extracted = await extractPdfDocumentText(searchablePdfPath);
        expect(extracted[0]!.text.replace(/\s+/gu, ' ').trim()).toBe('UserUnit Aligned');
    });

    it('runs export, raster print, optimization, visible-page search, and OCR cleanly via evb-engine with zero product-side Poppler calls', async () => {
        // Build a cropped, Real-rotated PDF with visible & hidden text plus a noisy image so every sibling path runs for real.
        const fixturePdf = await buildFixturePdf(join(tempDir, 'no-pdfinfo-sibling-fixture.pdf'), [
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
