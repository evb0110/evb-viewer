import { randomUUID } from 'node:crypto';
import { existsSync } from 'node:fs';
import { mkdir, mkdtemp, readFile, rm, writeFile } from 'node:fs/promises';
import { join } from 'node:path';
import { createCanvas, loadImage } from '@napi-rs/canvas';
import { decodePng } from '@scripts/lib/raster-io-codec.mjs';
import { PDFDocument, PDFName, PDFNumber, PDFString, rgb } from 'pdf-lib';
import * as pdfjsLib from 'pdfjs-dist/legacy/build/pdf.mjs';
import { afterAll, afterEach, beforeAll, beforeEach, describe, expect, it, vi } from 'vitest';
import { installPageOpsQpdfTestLane } from '@tests/helpers/pageOpsQpdfTestLane';
import { installPdfImageCombineTestLane } from '@tests/helpers/pdfImageCombineTestLane';
import { installPdfTextTestLane } from '@tests/helpers/pdfTextTestLane';
import { encodeOcrStructuredPageLayer } from '@contracts/ocrStructuredPageLayer';
import { requirePageNumber } from '@contracts/pageNumbers';
import { requireRequestId } from '@contracts/shared';
import { encodePnm } from '@ocr-core/ppmRaster';
import {
    normalizePdfPageRotation,
    resolvePdfRasterDimensions,
} from '@pdf-core/popplerPageGeometry';
import { getBrowserOcrRasterSize } from '@app/platform/browser-api/browserOcrRaster';
import { resolveNativePageOpsPath } from '@electron/features/page-ops/public/nativePageOpsPath';
import { extractPdfDocumentText } from '@electron/features/search/pdfTextExtraction';
import { shutdownPdfPageOpsWorkers } from '@electron/native-tools/pdfPageOpsWorkerClient';
import { shutdownQpdfWasmWorkers } from '@electron/native-tools/qpdfWasmWorkerClient';
import type { IOpenPdfRasterJobOptions, IPdfRasterJob } from '@electron/pdf/pdfRasterHost';
import { getHostResourceProfileSnapshot, initializeHostResourceProfile } from '@electron/resources/hostResourceProfile';
import { configureMainJobBroker } from '@electron/resources/jobBroker';
import { cast } from '@tests/helpers/cast';

let uninstallPageOpsQpdfLane: (() => void) | null = null;
let uninstallPdfImageCombineLane: (() => void) | null = null;
let uninstallPdfTextLane: (() => void) | null = null;

beforeAll(() => {
    uninstallPageOpsQpdfLane = installPageOpsQpdfTestLane();
    uninstallPdfImageCombineLane = installPdfImageCombineTestLane();
    uninstallPdfTextLane = installPdfTextTestLane();
});

afterAll(async () => {
    await Promise.all([shutdownPdfPageOpsWorkers(), shutdownQpdfWasmWorkers()]);
    uninstallPdfTextLane?.();
    uninstallPdfTextLane = null;
    uninstallPdfImageCombineLane?.();
    uninstallPdfImageCombineLane = null;
    uninstallPageOpsQpdfLane?.();
    uninstallPageOpsQpdfLane = null;
});

const state = vi.hoisted(() => ({
    tempRoot: '',
    forbiddenProductPdftoppmPath: '/nonexistent/evb-product-pdftoppm-forbidden',
    forbiddenProductPdftotextPath: '/nonexistent/evb-product-pdftotext-forbidden',
    productPdftoppmCalls: 0,
}));

vi.mock('@electron/native-tools/runNativeToolCommand', async (importOriginal) => {
    const actual = await importOriginal<typeof import('@electron/native-tools/runNativeToolCommand')>();
    return {
        ...actual,
        runNativeToolCommand: (command: string, args: string[], options?: Parameters<typeof actual.runNativeToolCommand>[2]) => {
            if (command === state.forbiddenProductPdftoppmPath) {
                state.productPdftoppmCalls += 1;
                throw new Error(`Unexpected product-side pdftoppm invocation: ${command} ${args.join(' ')}`);
            }
            if (command === state.forbiddenProductPdftotextPath) {
                throw new Error(`Unexpected product-side pdftotext invocation: ${command} ${args.join(' ')}`);
            }
            return actual.runNativeToolCommand(command, args, options);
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

vi.mock('@electron/pdf/pdfRasterHost', async (importOriginal) => {
    const actual = await importOriginal<typeof import('@electron/pdf/pdfRasterHost')>();
    const openPdfRasterJob = async (options: IOpenPdfRasterJobOptions): Promise<IPdfRasterJob> => {
        options.signal?.throwIfAborted();
        const sourcePath = options.derivedView?.path ?? options.sourcePath;
        const jobDir = join(options.scratchRoot ?? state.tempRoot, `ws14a-raster-${randomUUID()}`);
        const stagedDir = join(jobDir, 'staged');
        await mkdir(stagedDir, { recursive: true });

        const data = new Uint8Array(await readFile(sourcePath));
        const loadingTask = pdfjsLib.getDocument({ data });
        const pdfDoc = await loadingTask.promise;
        let seq = 0;
        let pagesRendered = 0;
        let closed = false;

        return {
            jobId: `ws14a-raster-${randomUUID()}`,
            revisionId: options.revisionId ?? 'ws14a-rev-1',
            numPages: pdfDoc.numPages,
            rendererPid: process.pid,
            rendererStartTime: '0',
            engineIdentity: 'ws14a-in-process-pdfjs-raster',
            stagedDir,
            sourceWitness: options.expectedSourceWitness ?? { dev: '0', ino: '0', size: String(data.byteLength), mtimeNs: '0' },
            probePage: async (request) => {
                options.signal?.throwIfAborted();
                request.signal?.throwIfAborted();
                seq += 1;
                const page = await pdfDoc.getPage(request.page);
                try {
                    const view = page.view as [number, number, number, number];
                    const userUnit = typeof page.userUnit === 'number' && Number.isFinite(page.userUnit) && page.userUnit > 0 ? page.userUnit : 1;
                    const rotate = normalizePdfPageRotation(page.rotate);
                    return { seq, page: request.page, view, userUnit, rotate };
                } finally {
                    page.cleanup();
                }
            },
            renderPage: async (request) => {
                options.signal?.throwIfAborted();
                request.signal?.throwIfAborted();
                seq += 1;
                pagesRendered += 1;

                const dims = resolvePdfRasterDimensions(
                    {
                        widthPoints: request.box.widthPoints,
                        heightPoints: request.box.heightPoints,
                        rotation: request.rotation,
                        userUnit: request.userUnit,
                    },
                    request.dpi,
                );
                const maxPixels = options.limits?.maxPixels ?? 45_000_000;
                const maxDimensionPx = options.limits?.maxDimensionPx ?? 40_000;
                if (dims.widthPx * dims.heightPx > maxPixels || dims.widthPx > maxDimensionPx || dims.heightPx > maxDimensionPx) {
                    throw new actual.PdfRasterHostError(
                        'render',
                        'RASTER_TOO_LARGE',
                        `Requested page raster ${dims.widthPx}x${dims.heightPx} exceeds configured limits`,
                    );
                }

                const page = await pdfDoc.getPage(request.page);
                try {
                    const scale = (request.dpi / 72) * request.userUnit;
                    const viewport = page.getViewport({ scale, rotation: request.rotation });
                    const canvas = createCanvas(dims.widthPx, dims.heightPx);
                    const ctx = canvas.getContext('2d');
                    ctx.fillStyle = '#ffffff';
                    ctx.fillRect(0, 0, dims.widthPx, dims.heightPx);
                    await page.render({
                        canvas: null,
                        canvasContext: ctx as never,
                        viewport,
                        intent: request.intent === 'print' ? 'print' : 'display',
                        annotationMode: request.annotations === 'disable' ? 0 : 1,
                    }).promise;

                    const rx = request.region?.x ?? 0;
                    const ry = request.region?.y ?? 0;
                    const rw = request.region?.width ?? dims.widthPx;
                    const rh = request.region?.height ?? dims.heightPx;
                    const rgba = ctx.getImageData(rx, ry, rw, rh).data;
                    const channels = request.channels ?? 3;
                    const pixels = new Uint8Array(rw * rh * channels);
                    if (channels === 1) {
                        for (let i = 0, dst = 0; i < rgba.length; i += 4, dst += 1) {
                            pixels[dst] = Math.round(0.299 * rgba[i]! + 0.587 * rgba[i + 1]! + 0.114 * rgba[i + 2]!);
                        }
                    } else {
                        for (let i = 0, dst = 0; i < rgba.length; i += 4, dst += 3) {
                            pixels[dst] = rgba[i]!;
                            pixels[dst + 1] = rgba[i + 1]!;
                            pixels[dst + 2] = rgba[i + 2]!;
                        }
                    }

                    const pnm = encodePnm(rw, rh, channels, pixels);
                    const outputPath = join(stagedDir, `page-${request.page}-seq${seq}.${channels === 1 ? 'pgm' : 'ppm'}`);
                    await writeFile(outputPath, pnm);
                    return {
                        seq,
                        page: request.page,
                        outputPath,
                        width: rw,
                        height: rh,
                        channels,
                        format: channels === 1 ? 'P5' : 'P6',
                        bytes: pnm.byteLength,
                        headerBytes: pnm.byteLength - pixels.byteLength,
                        renderDurationMs: 1,
                        downloadDurationMs: 1,
                        verifyDurationMs: 1,
                        totalDurationMs: 3,
                        rendererWorkingSetKb: 1024,
                    };
                } finally {
                    page.cleanup();
                }
            },
            getMetrics: () => ({
                jobId: 'ws14a-raster',
                rendererPid: process.pid,
                rendererStartTime: '0',
                engineIdentity: 'ws14a-in-process-pdfjs-raster',
                rangeRequests: 1,
                aggregateReadBytes: data.byteLength,
                uniqueReadBytes: data.byteLength,
                pagesRendered,
                peakScratchReservedBytes: data.byteLength,
                peakRendererWorkingSetKb: 1024,
                openDurationMs: 1,
                closeDurationMs: 1,
                terminationProven: true,
            }),
            close: async (closeOptions) => {
                const scratchRemoved = !closeOptions?.keepStagedOutputs;
                if (!closed) {
                    closed = true;
                    await loadingTask.destroy().catch(() => undefined);
                    if (scratchRemoved) {
                        await rm(jobDir, { recursive: true, force: true }).catch(() => undefined);
                    }
                }
                return {
                    terminationProven: true,
                    scratchRemoved,
                    stagedDir,
                    closeDurationMs: 1,
                };
            },
            cleanupStagedOutputs: async () => {
                await rm(jobDir, { recursive: true, force: true }).catch(() => undefined);
            },
        };
    };

    return {
        ...actual,
        openPdfRasterJob,
    };
});

vi.mock('@electron/utils/appTempDir', () => ({
    getAppTempDir: () => state.tempRoot,
}));

vi.mock('@electron/image/tryCreatePdfWithNativeImageCombiner', async (importOriginal) => {
    const actual = await importOriginal<typeof import('@electron/image/tryCreatePdfWithNativeImageCombiner')>();
    return {
        ...actual,
        writePdfWithNativeImageCombineManifest: async (manifestPath: string, outputPath: string) => {
            const manifest = await readFile(manifestPath, 'utf8');
            const pdf = await PDFDocument.create();
            for (const line of manifest.trim().split('\n')) {
                const cols = line.split('\t');
                const widthPts = Number.parseFloat(cols[1]!);
                const heightPts = Number.parseFloat(cols[2]!);
                const ppmPath = cols.at(-1)!;
                const ppm = await readFile(ppmPath);
                const { width, height, dataOffset } = parsePpmImage(ppm);
                const canvas = createCanvas(width, height);
                const ctx = canvas.getContext('2d');
                const imageData = ctx.createImageData(width, height);
                for (let src = dataOffset, dst = 0; dst < imageData.data.length; src += 3, dst += 4) {
                    imageData.data[dst] = ppm[src]!;
                    imageData.data[dst + 1] = ppm[src + 1]!;
                    imageData.data[dst + 2] = ppm[src + 2]!;
                    imageData.data[dst + 3] = 255;
                }
                ctx.putImageData(imageData, 0, 0);
                const embedded = await pdf.embedJpg(canvas.toBuffer('image/jpeg', 60));
                const page = pdf.addPage([widthPts, heightPts]);
                page.drawImage(embedded, { x: 0, y: 0, width: widthPts, height: heightPts });
            }
            await writeFile(outputPath, await pdf.save());
            return true;
        },
    };
});

const { createRasterPrintHtmlPath } = await import('@electron/utils/printHandoff');
const { exportPdfPagesAsImages } = await import('@electron/features/image-export/main/export');
const { optimizePdfToFile } = await import('@electron/features/documents/main/pdfOptimization');
const { createOcrPageSizeSource } = await import('@electron/features/ocr/pipeline/pdfPageSizeProbe');
const { planOcrPageRaster } = await import('@electron/features/ocr/pipeline/popplerStage');
const { writeSearchablePdf } = await import('@electron/features/ocr/pipeline/writeSearchablePdf');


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

function parsePpmImage(bytes: Uint8Array) {
    let index = 0;
    const tokens: string[] = [];
    while (tokens.length < 4 && index < bytes.length) {
        while (index < bytes.length && (bytes[index] === 0x20 || bytes[index] === 0x0a || bytes[index] === 0x0d || bytes[index] === 0x09)) {
            index += 1;
        }
        if (bytes[index] === 0x23) {
            while (index < bytes.length && bytes[index] !== 0x0a) {
                index += 1;
            }
            continue;
        }
        const start = index;
        while (index < bytes.length && bytes[index] !== 0x20 && bytes[index] !== 0x0a && bytes[index] !== 0x0d && bytes[index] !== 0x09) {
            index += 1;
        }
        tokens.push(Buffer.from(bytes.subarray(start, index)).toString('ascii'));
    }
    expect(tokens[0]).toBe('P6');
    return {
        width: Number.parseInt(tokens[1]!, 10),
        height: Number.parseInt(tokens[2]!, 10),
        dataOffset: index + 1,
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
        state.productPdftoppmCalls = 0;
    });

    afterEach(async () => {
        expect(state.productPdftoppmCalls).toBe(0);
        if (tempDir) {
            await rm(tempDir, { force: true, recursive: true });
            tempDir = '';
        }
    });

    afterAll(() => {
        shutdownPdfPageOpsWorkers();
    });

    it('matches browser PDF.js OCR raster pixel grids on UserUnit, rotated, disjoint, and partial-crop pages and writes readable OCR text layers', async () => {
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

        const pageOpsBinary = resolveNativePageOpsPath()!;
        const sizeSource = createOcrPageSizeSource({
            pdfPageOpsBinary: pageOpsBinary,
            tempDir,
            signal: new AbortController().signal,
            log: () => undefined,
        });
        const loadingTask = pdfjsLib.getDocument({ data: new Uint8Array(await readFile(ocrPdf)) });
        const pdfjsDoc = await loadingTask.promise;
        const dpi = 144;
        const renderedSizes: Array<{ width: number; height: number }> = [];

        try {
            const probe = await sizeSource.read(ocrPdf, [1, 2, 3, 4]);
            expect(probe.status).toBe('available');
            for (const pageNumber of [1, 2, 3, 4]) {
                const pageSize = probe.pageSizes.get(pageNumber);
                expect(pageSize).toBeDefined();
                const rasterPlan = planOcrPageRaster(pageSize, dpi);

                const pdfjsPage = await pdfjsDoc.getPage(pageNumber);
                const browserSize = getBrowserOcrRasterSize(
                    cast<Parameters<typeof getBrowserOcrRasterSize>[0]>(pdfjsPage),
                    dpi,
                );

                expect(rasterPlan.hostPlan).toBeDefined();
                const desktopSize = {
                    width: rasterPlan.hostPlan!.widthPx,
                    height: rasterPlan.hostPlan!.heightPx,
                };
                renderedSizes.push(desktopSize);
                expect(desktopSize).toEqual(browserSize);
                pdfjsPage.cleanup();
            }
        } finally {
            await sizeSource.close();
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
        const searchablePdfPath = await writeSearchablePdf({
            pdfPageOpsBinary: pageOpsBinary,
            sourcePdfPath: ocrPdf,
            pages: (async function* () {
                yield { pageNumber: requirePageNumber(1), layerPath };
            })(),
            tempDir,
            sessionId: 'ws14a-ocr-write',
            signal: new AbortController().signal,
        });
        const extracted = await extractPdfDocumentText(searchablePdfPath);
        expect(extracted[0]!.text.replace(/\s+/gu, ' ').trim()).toBe('UserUnit Aligned');
    });

    it('runs export, raster print, optimization, visible-page search, and OCR cleanly when pdfinfo is physically absent (W05 Stage 4)', async () => {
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

        // 1. Image export (runs on P2-09 pdfRasterHost with zero product-side Poppler)
        const exported = await exportPdfPagesAsImages(fixturePdf, join(tempDir, 'no-pdfinfo-export.png'));
        expect(exported).toHaveLength(1);
        const exportedImg = await decodeImageRgba(exported[0]!);
        expect(exportedImg.height).toBeGreaterThan(exportedImg.width);

        // 2. Raster print handoff (runs on pdfRasterHost with zero product-side Poppler)
        const printJob = await createRasterPrintHtmlPath(fixturePdf, 'No Pdfinfo Print');
        expect(printJob).not.toBeNull();
        const { pageRules } = parsePrintHtmlPages(await readFile(printJob!.htmlPath, 'utf8'));
        expect(pageRules).toEqual([{ pageNumber: 1, widthPts: 80, heightPts: 160 }]);

        // 3. Raster PDF optimization (runs on pdfRasterHost with zero product-side Poppler)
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

        // 5. OCR page raster + searchable PDF text layer injection
        const pageOpsBinary = resolveNativePageOpsPath()!;
        const ocrSizeSource = createOcrPageSizeSource({
            pdfPageOpsBinary: pageOpsBinary,
            tempDir,
            log: () => undefined,
        });
        try {
            const probe = await ocrSizeSource.read(searchPdf, [1]);
            expect(probe.status).toBe('available');
            const ocrPageSize = probe.pageSizes.get(1);
            expect(ocrPageSize).toBeDefined();
            const ocrPlan = planOcrPageRaster(ocrPageSize, 150);
            expect(ocrPlan.hostPlan).toBeDefined();
            const ocrDims = {
                width: ocrPlan.hostPlan!.widthPx,
                height: ocrPlan.hostPlan!.heightPx,
            };
            expect(ocrDims.width).toBeGreaterThan(0);
            expect(ocrDims.height).toBeGreaterThan(0);
            const layerPath = join(tempDir, 'no-pdfinfo-ocr-layer.json');
            await writeFile(
                layerPath,
                encodeOcrStructuredPageLayer({
                    rasterWidthPx: ocrDims.width,
                    rasterHeightPx: ocrDims.height,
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
            const ocrOutPdf = await writeSearchablePdf({
                pdfPageOpsBinary: pageOpsBinary,
                sourcePdfPath: searchPdf,
                pages: (async function* () {
                    yield { pageNumber: requirePageNumber(1), layerPath };
                })(),
                tempDir,
                sessionId: 'w05-no-pdfinfo-ocr-write',
                signal: new AbortController().signal,
            });
            expect(existsSync(ocrOutPdf)).toBe(true);
        } finally {
            await ocrSizeSource.close();
        }
        expect(state.productPdftoppmCalls).toBe(0);
    });
});
