import {randomUUID} from 'node:crypto';
import {existsSync} from 'node:fs';
import {mkdir, mkdtemp, readFile, rm, writeFile} from 'node:fs/promises';
import {join} from 'node:path';
import {fileURLToPath} from 'node:url';
import {createCanvas, loadImage} from '@napi-rs/canvas';
import {decode as decodePng} from 'fast-png';
import {PDFDocument, PDFName, PDFNumber, PDFString, rgb} from 'pdf-lib';
import * as pdfjsLib from 'pdfjs-dist/legacy/build/pdf.mjs';
import * as utifModule from 'utif';
import {afterAll, afterEach, beforeEach, describe, expect, it, vi} from 'vitest';
import {encodeOcrStructuredPageLayer} from '@contracts/ocrStructuredPageLayer';
import {requirePageNumber} from '@contracts/pageNumbers';
import {requireRequestId} from '@contracts/shared';
import {encodePnm} from '@ocr-core/ppmRaster';
import {readJpegJfifDensity} from '@pdf-core/addJpegJfifDensity';
import {
    normalizePdfPageRotation,
    resolvePdfPhysicalPageSize,
    resolvePdfRasterDimensions,
    type TPdfPageQuarterRotation,
} from '@pdf-core/popplerPageGeometry';
import {readTiffResolutionDpi, type ITiffEncoderModule} from '@pdf-core/tiffEncoding';
import {getBrowserOcrRasterSize} from '@app/platform/browser-api/browserOcrRaster';
import {readBrowserTiffFrameDpi} from '@app/platform/browser-api/browserRasterImageMetadata';
import {readImageDpi} from '@electron/image/imageDpi';
import {resolveNativePageOpsPath} from '@electron/features/page-ops/public/nativePageOpsPath';
import {extractTextWithPdfjs} from '@electron/features/search/pdfjsPageTexts';
import {shutdownPdfPageOpsWorkers} from '@electron/native-tools/pdfPageOpsWorkerClient';
import {resolveDesktopQpdfPath} from '@electron/native-tools/qpdfWasmWorkerClient';
import {runNativeToolCommand} from '@electron/native-tools/runNativeToolCommand';
import type {IOpenPdfRasterJobOptions, IPdfRasterJob} from '@electron/pdf/pdfRasterHost';
import {getHostResourceProfileSnapshot, initializeHostResourceProfile} from '@electron/resources/hostResourceProfile';
import {configureMainJobBroker} from '@electron/resources/jobBroker';
import {createScanCleanupRenderers} from '@evb/scan-cleanup/adapters/createScanCleanupRenderers';
import {readPdfPageSizeChunks} from '@evb/scan-cleanup/core/pdfPageSizes';
import {
    prepareScanCleanupPopplerRotationPdf,
    resolveScanCleanupPopplerPageRender,
} from '@evb/scan-cleanup/core/policy/scanCleanupPopplerRenderPlan';
import {toCropBoxPageSize} from '@evb/scan-cleanup/core/policy/scanCleanupRasterPolicy';
import {cast} from '@tests/helpers/cast';
import {resolveExternalPdfOracle} from '@tests/helpers/externalPdfOracle';

const state = vi.hoisted(() => ({
    tempRoot: '',
    forbiddenProductPdftoppmPath: '/nonexistent/evb-product-pdftoppm-forbidden',
    forbiddenProductPdftotextPath: '/nonexistent/evb-product-pdftotext-forbidden',
    productPdftoppmCalls: 0,
}));

interface IExternalPopplerToolPaths {
    pdftoppm: string;
    pdftotext: string;
    pdfimages?: string;
}

function resolveExternalPopplerToolPaths(): IExternalPopplerToolPaths {
    return {
        pdftoppm: resolveExternalPdfOracle('pdftoppm'),
        pdftotext: resolveExternalPdfOracle('pdftotext'),
        pdfimages: resolveExternalPdfOracle('pdfimages'),
    };
}

function normalizePopplerPdfInfoRotation(rawRotation: number): TPdfPageQuarterRotation {
    if (!Number.isFinite(rawRotation)) {
        return 0;
    }
    const mod = ((Math.trunc(rawRotation) % 360) + 360) % 360;
    return mod === 90 || mod === 180 || mod === 270 ? mod : 0;
}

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
        await mkdir(stagedDir, {recursive: true});

        const data = new Uint8Array(await readFile(sourcePath));
        const loadingTask = pdfjsLib.getDocument({data});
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
            sourceWitness: options.expectedSourceWitness ?? {dev: '0', ino: '0', size: String(data.byteLength), mtimeNs: '0'},
            probePage: async (request) => {
                options.signal?.throwIfAborted();
                request.signal?.throwIfAborted();
                seq += 1;
                const page = await pdfDoc.getPage(request.page);
                try {
                    const view = page.view as [number, number, number, number];
                    const userUnit = typeof page.userUnit === 'number' && Number.isFinite(page.userUnit) && page.userUnit > 0 ? page.userUnit : 1;
                    const rotate = normalizePdfPageRotation(page.rotate);
                    return {seq, page: request.page, view, userUnit, rotate};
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
                    const viewport = page.getViewport({scale, rotation: request.rotation});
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
                        await rm(jobDir, {recursive: true, force: true}).catch(() => undefined);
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
                await rm(jobDir, {recursive: true, force: true}).catch(() => undefined);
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
                const {width, height, dataOffset} = parsePpmImage(ppm);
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
                page.drawImage(embedded, {x: 0, y: 0, width: widthPts, height: heightPts});
            }
            await writeFile(outputPath, await pdf.save());
            return true;
        },
    };
});

const {createRasterPrintHtmlPath} = await import('@electron/utils/printHandoff');
const {exportPdfAsMultiPageTiff, exportPdfPagesAsImages} = await import('@electron/features/image-export/main/export');
const {optimizePdfToFile} = await import('@electron/features/documents/main/pdfOptimization');
const {createOcrPageSizeSource} = await import('@electron/features/ocr/pipeline/pdfPageSizeProbe');
const {planOcrPageRaster} = await import('@electron/features/ocr/pipeline/popplerStage');
const {writeSearchablePdf} = await import('@electron/features/ocr/pipeline/writeSearchablePdf');

const UTIF = utifModule as typeof utifModule & ITiffEncoderModule;

try {
    configureMainJobBroker(getHostResourceProfileSnapshot());
} catch {
    configureMainJobBroker(
        initializeHostResourceProfile({
            app: {getGPUFeatureStatus: () => ({})} as never,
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
    const savedBytes = await pdf.save(hasRealRotation ? {useObjectStreams: false} : undefined);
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

/** External Poppler `pdfinfo` oracle path (resolved strictly from EVB_PDFINFO_PATH or PATH). */
function resolveTestOraclePdfinfoBinary(): string {
    return resolveExternalPdfOracle('pdfinfo');
}

const PDFINFO_PAGE_ROTATION_RE = /^Page(?:\s+(\d+))?\s+rot:\s+(-?\d+)\s*$/u;

/** Test-only oracle stdout parser for dev-staged Poppler `pdfinfo -f <first> -l <last>`. */
function parsePopplerPdfInfoRotations(stdout: string): Map<number, TPdfPageQuarterRotation> {
    const rotations = new Map<number, TPdfPageQuarterRotation>();
    for (const rawLine of stdout.split(/\r?\n/u)) {
        const match = PDFINFO_PAGE_ROTATION_RE.exec(rawLine.trim());
        if (!match) {
            continue;
        }
        const pageNumber = match[1] === undefined ? 1 : Number.parseInt(match[1], 10);
        const rawRotation = Number.parseInt(match[2] ?? '', 10);
        if (Number.isSafeInteger(pageNumber) && pageNumber >= 1 && Number.isFinite(rawRotation)) {
            rotations.set(pageNumber, normalizePopplerPdfInfoRotation(rawRotation));
        }
    }
    return rotations;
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

function parsePpmDimensions(bytes: Uint8Array) {
    const {width, height} = parsePpmImage(bytes);
    return {width, height};
}

function expectDominantColor(sample: IRgbColor, target: 'red' | 'blue' | 'green' | 'light') {
    if (target === 'red') {
        expect(sample.r).toBeGreaterThan(180);
        expect(sample.g).toBeLessThan(80);
        expect(sample.b).toBeLessThan(80);
    } else if (target === 'blue') {
        expect(sample.b).toBeGreaterThan(180);
        expect(sample.r).toBeLessThan(80);
        expect(sample.g).toBeLessThan(80);
    } else if (target === 'green') {
        expect(sample.g).toBeGreaterThan(160);
        expect(sample.r).toBeLessThan(80);
        expect(sample.b).toBeLessThan(80);
    } else {
        expect(sample.r).toBeGreaterThan(200);
        expect(sample.g).toBeGreaterThan(200);
        expect(sample.b).toBeGreaterThan(200);
    }
}

function parsePrintHtmlPages(html: string) {
    const pageRules = Array.from(html.matchAll(/@page page-(\d+)\s*\{\s*size:\s*([0-9.]+)pt\s+([0-9.]+)pt;/gu)).map((m) => ({
        pageNumber: Number.parseInt(m[1]!, 10),
        widthPts: Number.parseFloat(m[2]!),
        heightPts: Number.parseFloat(m[3]!),
    }));
    const imageFiles = Array.from(html.matchAll(/<img src="([^"]+)"/gu)).map((m) => m[1]!);
    return {pageRules, imageFiles};
}

async function readAllPageSizes(pdfPath: string, tempDir: string) {
    const pageOps = resolveNativePageOpsPath()!;
    const pages = [];
    for await (const chunk of readPdfPageSizeChunks(pdfPath, {
        pdfPageOpsBinary: pageOps,
        tempDir,
        nativeMetadataOnly: true,
        log: () => undefined,
        runCommand: runNativeToolCommand,
    })) {
        pages.push(...chunk.pages);
    }
    return pages;
}

describe('Poppler UserUnit and canonical CropBox geometry (WS-14a)', () => {
    let tempDir = '';

    beforeEach(async () => {
        await mkdir(join(process.cwd(), '.devkit'), {recursive: true});
        tempDir = await mkdtemp(join(process.cwd(), '.devkit', 'ws14a-integration-'));
        state.tempRoot = tempDir;
        state.productPdftoppmCalls = 0;
    });

    afterEach(async () => {
        expect(state.productPdftoppmCalls).toBe(0);
        if (tempDir) {
            await rm(tempDir, {force: true, recursive: true});
            tempDir = '';
        }
    });

    afterAll(() => {
        shutdownPdfPageOpsWorkers();
    });

    it('prints UserUnit, rotated UserUnit, disjoint CropBox, rotated negative-origin CropBox, fractional CropBox, and mixed-UserUnit pages accurately', async () => {
        // Page 1: UserUnit=2, 200x200 raw => 400x400 physical pts => 800x800 px at 144 DPI.
        // Page 2: UserUnit=2, Rotate=90, 200x300 raw => 600x400 physical pts => 1200x800 px at 144 DPI.
        // Page 3: Disjoint CropBox [250,250,400,400] on MediaBox [0,0,200,200] => full MediaBox 200x200 pts => 400x400 px, red marker visible.
        // Page 4: Negative MediaBox [-100,-50,200,250] (300x300), CropBox [-64,-14,164,178] (228x192), Rotate=90 => 192x228 pts => 384x456 px.
        //   Red marker near raw (x=-64..-24, y=-14..26) = bottom-left of raw CropBox => at Rotate=90 lands in TOP-LEFT of rendered view!
        // Page 5: Same negative MediaBox & CropBox with Rotate=270 => 192x228 pts => 384x456 px.
        //   Same raw bottom-left red marker => at Rotate=270 lands in BOTTOM-RIGHT of rendered view!
        // Page 6: Fractional CropBox [20.5, 30.5, 140.5, 170.5] (120x140) on MediaBox [0,0,200,200] => 240x280 px at 144 DPI (staged via save-mutations).
        // Page 7: UserUnit=1 following UserUnit=2/fractional pages (verifies mixed-UserUnit batch splitting and page ordering).
        const pdfPath = await buildFixturePdf(join(tempDir, 'print-matrix.pdf'), [
            {
                mediaBox: [0, 0, 200, 200],
                userUnit: 2,
                markers: [{x: 10, y: 150, width: 40, height: 40, color: {r: 220, g: 20, b: 20}}],
            },
            {
                mediaBox: [0, 0, 200, 300],
                rotation: 90,
                userUnit: 2,
                markers: [{x: 10, y: 10, width: 40, height: 40, color: {r: 20, g: 20, b: 220}}],
            },
            {
                mediaBox: [0, 0, 200, 200],
                cropBox: [250, 250, 400, 400],
                markers: [{x: 60, y: 60, width: 80, height: 80, color: {r: 220, g: 20, b: 20}}],
            },
            {
                mediaBox: [-100, -50, 200, 250],
                cropBox: [-64, -14, 164, 178],
                rotation: 90,
                markers: [{x: -64, y: -14, width: 44, height: 44, color: {r: 220, g: 20, b: 20}}],
            },
            {
                mediaBox: [-100, -50, 200, 250],
                cropBox: [-64, -14, 164, 178],
                rotation: 270,
                markers: [{x: -64, y: -14, width: 44, height: 44, color: {r: 220, g: 20, b: 20}}],
            },
            {
                mediaBox: [0, 0, 200, 200],
                cropBox: [20.5, 30.5, 140.5, 170.5],
                markers: [{x: 20.5, y: 130.5, width: 40, height: 40, color: {r: 20, g: 190, b: 20}}],
            },
            {
                mediaBox: [0, 0, 150, 200],
                userUnit: 1,
                markers: [{x: 50, y: 75, width: 50, height: 50, color: {r: 20, g: 20, b: 220}}],
            },
        ]);

        const printJob = await createRasterPrintHtmlPath(pdfPath, 'WS-14a Matrix');
        expect(printJob).not.toBeNull();
        const htmlPath = printJob!.htmlPath;
        const html = await readFile(htmlPath, 'utf8');
        const {pageRules, imageFiles} = parsePrintHtmlPages(html);

        expect(pageRules).toEqual([
            {pageNumber: 1, widthPts: 400, heightPts: 400},
            {pageNumber: 2, widthPts: 600, heightPts: 400},
            {pageNumber: 3, widthPts: 200, heightPts: 200},
            {pageNumber: 4, widthPts: 192, heightPts: 228},
            {pageNumber: 5, widthPts: 192, heightPts: 228},
            {pageNumber: 6, widthPts: 120, heightPts: 140},
            {pageNumber: 7, widthPts: 150, heightPts: 200},
        ]);
        expect(imageFiles).toHaveLength(7);

        const images = await Promise.all(
            imageFiles.map((file) => decodeImageRgba(file.startsWith('file:') ? fileURLToPath(file) : file)),
        );

        // Print raster DPI is 180 DPI (2.5 px per physical point).
        expect(images.map(({width, height}) => [width, height])).toEqual([
            [1000, 1000],
            [1500, 1000],
            [500, 500],
            [480, 570],
            [480, 570],
            [300, 350],
            [375, 500],
        ]);

        // Page 1: top-left red marker on UserUnit=2.
        expectDominantColor(images[0]!.samplePixel(125, 125), 'red');
        expectDominantColor(images[0]!.samplePixel(875, 875), 'light');

        // Page 2: Rotate=90 UserUnit=2 -> raw bottom-left blue marker is in top-left of rotated view.
        expectDominantColor(images[1]!.samplePixel(125, 125), 'blue');
        expectDominantColor(images[1]!.samplePixel(1375, 875), 'light');

        // Page 3: disjoint CropBox fell back to MediaBox -> center red marker is visible (not blank/1x1).
        expectDominantColor(images[2]!.samplePixel(250, 250), 'red');

        // Page 4: Rotate=90 negative MediaBox + partial CropBox -> raw bottom-left red marker lands in top-left.
        expectDominantColor(images[3]!.samplePixel(50, 50), 'red');
        expectDominantColor(images[3]!.samplePixel(425, 515), 'light');

        // Page 5: Rotate=270 negative MediaBox + partial CropBox -> raw bottom-left red marker lands in bottom-right.
        expectDominantColor(images[4]!.samplePixel(425, 515), 'red');
        expectDominantColor(images[4]!.samplePixel(50, 50), 'light');

        // Page 6: fractional CropBox -> green marker in top-left of cropped 300x350 image.
        expectDominantColor(images[5]!.samplePixel(50, 50), 'green');
        expectDominantColor(images[5]!.samplePixel(250, 300), 'light');

        // Page 7: trailing UserUnit=1 page -> center blue marker.
        expectDominantColor(images[6]!.samplePixel(188, 250), 'blue');
    });

    it('enforces the physical raster pixel cap on oversized UserUnit pages during print handoff', async () => {
        // 1000x1000 raw pts with UserUnit=10 => 10000x10000 physical pts => 20000x20000 = 400M px > 320M print cap.
        const giantPdf = await buildFixturePdf(join(tempDir, 'giant-userunit-print.pdf'), [
            {
                mediaBox: [0, 0, 1000, 1000],
                userUnit: 10,
            },
        ]);
        const htmlPath = await createRasterPrintHtmlPath(giantPdf, 'Giant Print');
        expect(htmlPath).toBeNull();
    });

    it('exports UserUnit=2 across PNG, JPEG, single-page TIFF, and multi-page TIFF with physical dimensions and physical DPI tags', async () => {
        // 200x200 raw pts with UserUnit=2 => 400x400 physical pts.
        // Embedded 600x600 image covers 200x200 raw => raw 216 DPI, physical 108 DPI (above MIN_EXPORT_DPI=72).
        // Exporting at physical 108 DPI yields 600x600 px (not 1200x1200 px!) with embedded DPI=108 (not 216!).
        const scannedUserUnitPdf = await buildFixturePdf(join(tempDir, 'image-userunit.pdf'), [
            {
                mediaBox: [0, 0, 200, 200],
                userUnit: 2,
                embeddedImage: {
                    widthPx: 600,
                    heightPx: 600,
                    x: 0,
                    y: 0,
                    width: 200,
                    height: 200,
                    color: '#2060c0',
                },
            },
        ]);

        const pngOut = join(tempDir, 'out.png');
        const jpegOut = join(tempDir, 'out.jpg');
        const tiffOut = join(tempDir, 'out.tiff');
        const multiTiffOut = join(tempDir, 'multi.tiff');

        expect(await exportPdfPagesAsImages(scannedUserUnitPdf, pngOut)).toEqual([pngOut]);
        expect(await exportPdfPagesAsImages(scannedUserUnitPdf, jpegOut)).toEqual([jpegOut]);
        expect(await exportPdfPagesAsImages(scannedUserUnitPdf, tiffOut)).toEqual([tiffOut]);
        expect(await exportPdfAsMultiPageTiff(scannedUserUnitPdf, multiTiffOut)).toEqual([multiTiffOut]);

        const pngBytes = await readFile(pngOut);
        const pngDecoded = decodePng(pngBytes);
        expect([pngDecoded.width, pngDecoded.height]).toEqual([600, 600]);
        expect(readImageDpi(pngBytes, '.png')).toBe(108);

        const jpegBytes = await readFile(jpegOut);
        const jpegDecoded = await decodeImageRgba(jpegOut);
        expect([jpegDecoded.width, jpegDecoded.height]).toEqual([600, 600]);
        expect(readJpegJfifDensity(jpegBytes)).toEqual({xDpi: 108, yDpi: 108});
        expect(readImageDpi(jpegBytes, '.jpg')).toBe(108);

        const tiffBytes = await readFile(tiffOut);
        const tiffIfds = UTIF.decode(tiffBytes);
        expect(tiffIfds).toHaveLength(1);
        UTIF.decodeImage(tiffBytes, tiffIfds[0]!);
        expect([tiffIfds[0]!.width, tiffIfds[0]!.height]).toEqual([600, 600]);
        expect(readTiffResolutionDpi(tiffBytes)).toEqual({xDpi: 108, yDpi: 108});
        expect(readBrowserTiffFrameDpi(tiffIfds[0]!)).toBe(108);

        const multiTiffBytes = await readFile(multiTiffOut);
        const multiIfds = UTIF.decode(multiTiffBytes);
        expect(multiIfds).toHaveLength(1);
        UTIF.decodeImage(multiTiffBytes, multiIfds[0]!);
        expect([multiIfds[0]!.width, multiIfds[0]!.height]).toEqual([600, 600]);
        expect(readTiffResolutionDpi(multiTiffBytes)).toEqual({xDpi: 108, yDpi: 108});
        expect(readBrowserTiffFrameDpi(multiIfds[0]!)).toBe(108);
    });

    it('exports disjoint CropBox, rotated negative-origin CropBox, fractional CropBox, and mixed-UserUnit pages in exact order', async () => {
        const mixedPdf = await buildFixturePdf(join(tempDir, 'export-mixed.pdf'), [
            {
                mediaBox: [0, 0, 72, 72],
                userUnit: 1,
                markers: [{x: 10, y: 10, width: 52, height: 52, color: {r: 220, g: 20, b: 20}}],
            },
            {
                mediaBox: [0, 0, 72, 72],
                userUnit: 2,
                markers: [{x: 10, y: 10, width: 52, height: 52, color: {r: 20, g: 20, b: 220}}],
            },
            {
                mediaBox: [0, 0, 72, 72],
                cropBox: [150, 150, 220, 220],
                markers: [{x: 10, y: 10, width: 52, height: 52, color: {r: 20, g: 190, b: 20}}],
            },
            {
                mediaBox: [-36, -36, 72, 72],
                cropBox: [-18, -18, 54, 54],
                rotation: 90,
                markers: [{x: -18, y: -18, width: 28, height: 28, color: {r: 220, g: 20, b: 20}}],
            },
            {
                mediaBox: [0, 0, 100, 100],
                cropBox: [10.5, 10.5, 82.5, 82.5],
                markers: [{x: 10.5, y: 52.5, width: 30, height: 30, color: {r: 20, g: 20, b: 220}}],
            },
        ]);

        const outputs = await exportPdfPagesAsImages(mixedPdf, join(tempDir, 'mixed.png'));
        expect(outputs).toHaveLength(5);

        const decoded = await Promise.all(outputs.map((path) => decodeImageRgba(path)));
        // Default vector export DPI is 300 DPI: 72pt => 300px, UserUnit=2 72pt => 600px.
        expect(decoded.map(({width, height}) => [width, height])).toEqual([
            [300, 300],
            [600, 600],
            [300, 300],
            [300, 300],
            [300, 300],
        ]);
        expectDominantColor(decoded[0]!.samplePixel(150, 150), 'red');
        expectDominantColor(decoded[1]!.samplePixel(300, 300), 'blue');
        expectDominantColor(decoded[2]!.samplePixel(150, 150), 'green');
        // Rotate=90 negative MediaBox crop: raw bottom-left red marker lands in top-left.
        expectDominantColor(decoded[3]!.samplePixel(40, 40), 'red');
        expectDominantColor(decoded[3]!.samplePixel(260, 260), 'light');
        // Fractional crop: blue marker in top-left.
        expectDominantColor(decoded[4]!.samplePixel(40, 40), 'blue');
        expectDominantColor(decoded[4]!.samplePixel(260, 260), 'light');
    });

    it('raster-optimizes UserUnit, disjoint CropBox, and rotated negative-origin CropBox pages while preserving physical dimensions, markers, and live annotations', async () => {
        // Include a high-resolution embedded image so raster optimization strictly reduces file size and publishes outputPdf.
        const inputPdf = await buildFixturePdf(join(tempDir, 'optimize-input.pdf'), [
            {
                mediaBox: [0, 0, 200, 200],
                userUnit: 2,
                annotation: true,
                embeddedImage: {
                    widthPx: 1200,
                    heightPx: 1200,
                    x: 0,
                    y: 0,
                    width: 200,
                    height: 200,
                    color: '#f4f4f4',
                    noisy: true,
                },
                markers: [{x: 10, y: 140, width: 50, height: 50, color: {r: 220, g: 20, b: 20}}],
            },
            {
                mediaBox: [-100, -50, 200, 250],
                cropBox: [-64, -14, 164, 178],
                rotation: 90,
                markers: [{x: -64, y: -14, width: 44, height: 44, color: {r: 20, g: 20, b: 220}}],
            },
            {
                mediaBox: [0, 0, 200, 200],
                cropBox: [250, 250, 400, 400],
                markers: [{x: 60, y: 60, width: 80, height: 80, color: {r: 20, g: 190, b: 20}}],
            },
        ]);
        const outputPdf = join(tempDir, 'optimize-output.pdf');

        const result = await optimizePdfToFile(
            inputPdf,
            outputPdf,
            {preset: 'balancedScanned'},
            {requestId: requireRequestId('ws14a-opt')},
        );
        expect(result.outcome).toBe('saved');
        expect(existsSync(outputPdf)).toBe(true);
        expect(result.optimizedBytes).toBeGreaterThan(0);

        const optimizedSizes = await readAllPageSizes(outputPdf, tempDir);
        expect(optimizedSizes).toHaveLength(3);
        expect(optimizedSizes[0]!.userUnit).toBe(2);
        expect(optimizedSizes[1]!.rotation).toBe(90);
        expect(
            optimizedSizes.map((page) => {
                const physical = resolvePdfPhysicalPageSize(page);
                return [Math.round(physical.widthPts), Math.round(physical.heightPts)];
            }),
        ).toEqual([
            [400, 400],
            [192, 228],
            [200, 200],
        ]);

        // Re-export the optimized PDF to PNG and verify asymmetric marker pixels match the source views.
        const reRendered = await exportPdfPagesAsImages(outputPdf, join(tempDir, 'opt-check.png'));
        expect(reRendered).toHaveLength(3);
        const optImages = await Promise.all(reRendered.map((path) => decodeImageRgba(path)));
        expectDominantColor(optImages[0]!.samplePixel(optImages[0]!.width * 0.15, optImages[0]!.height * 0.15), 'red');
        expectDominantColor(optImages[1]!.samplePixel(optImages[1]!.width * 0.12, optImages[1]!.height * 0.12), 'blue');
        expectDominantColor(optImages[2]!.samplePixel(optImages[2]!.width * 0.5, optImages[2]!.height * 0.5), 'green');

        // Verify live annotation on page 1 survived raster optimization.
        const loadingTask = pdfjsLib.getDocument({data: new Uint8Array(await readFile(outputPdf))});
        const pdfDoc = await loadingTask.promise;
        try {
            const page1 = await pdfDoc.getPage(1);
            const annots = await page1.getAnnotations();
            expect(annots.some((annot) => String(annot.contentsObj?.str ?? '').includes('Preserved WS-14a note'))).toBe(true);
        } finally {
            await loadingTask.destroy();
        }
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
        const loadingTask = pdfjsLib.getDocument({data: new Uint8Array(await readFile(ocrPdf))});
        const pdfjsDoc = await loadingTask.promise;
        const dpi = 144;
        const renderedSizes: Array<{width: number; height: number}> = [];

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
                                    {text: 'UserUnit', bbox: [80, 80, 240, 140], direction: 'ltr', spaceAfter: true},
                                    {text: 'Aligned', bbox: [260, 80, 420, 140], direction: 'ltr', spaceAfter: false},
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
                yield {pageNumber: requirePageNumber(1), layerPath};
            })(),
            tempDir,
            sessionId: 'ws14a-ocr-write',
            signal: new AbortController().signal,
        });
        const extracted = await extractTextWithPdfjs(searchablePdfPath);
        expect(extracted[0]!.text.replace(/\s+/gu, ' ').trim()).toBe('UserUnit Aligned');
    });

    it('canonicalizes Real /Rotate 90.0 for Poppler across image export, raster print, and PDF optimization (B-TS2)', async () => {
        // Page 1: MediaBox [0, 0, 200, 100] with PDF Real /Rotate 90.0 => portrait 100x200 physical pts.
        //   Raw bottom-left red marker (x=0..40, y=0..40) lands in TOP-LEFT of upright rotated view.
        //   Noisy high-res embedded image guarantees raster optimization strictly reduces size and publishes output.
        // Page 2: MediaBox [0, 0, 200, 100], CropBox [20, 10, 160, 90] (140x80 raw) with Real /Rotate 90.0 => portrait 80x140 physical pts.
        //   Raw bottom-left blue marker inside CropBox (x=20..56, y=10..46) lands in TOP-LEFT of upright rotated cropped view.
        // Page 3: Unrotated MediaBox [0, 0, 300, 120] => landscape 300x120 physical pts.
        const rotateRealPdf = await buildFixturePdf(join(tempDir, 'rotate-real.pdf'), [
            {
                mediaBox: [0, 0, 200, 100],
                realRotation: '90.0',
                embeddedImage: {
                    widthPx: 800,
                    heightPx: 400,
                    x: 0,
                    y: 0,
                    width: 200,
                    height: 100,
                    color: '#f4f4f4',
                    noisy: true,
                },
                markers: [{x: 0, y: 0, width: 45, height: 45, color: {r: 220, g: 20, b: 20}}],
            },
            {
                mediaBox: [0, 0, 200, 100],
                cropBox: [20, 10, 160, 90],
                realRotation: '90.0',
                markers: [{x: 20, y: 10, width: 36, height: 36, color: {r: 20, g: 20, b: 220}}],
            },
            {
                mediaBox: [0, 0, 300, 120],
                markers: [{x: 110, y: 20, width: 80, height: 80, color: {r: 20, g: 190, b: 20}}],
            },
        ]);

        // Confirm the fixture genuinely triggers Poppler's Real /Rotate bug (pdfinfo oracle reports 0 while native reports 90,
        // and page-ops Wasm predicts popplerRotation = 0 statically without invoking pdfinfo).
        const nativeSizes = await readAllPageSizes(rotateRealPdf, tempDir);
        expect(nativeSizes.map((page) => page.rotation)).toEqual([90, 90, 0]);
        expect(nativeSizes.map((page) => page.popplerRotation)).toEqual([0, 0, 0]);
        const {stdout: pdfinfoOut} = await runNativeToolCommand(resolveTestOraclePdfinfoBinary(), ['-f', '1', '-l', '3', rotateRealPdf]);
        expect(parsePopplerPdfInfoRotations(pdfinfoOut)).toEqual(
            new Map([
                [1, 0],
                [2, 0],
                [3, 0],
            ]),
        );

        // 1. Image export: portrait dimensions and upright rotated marker placement (including cropped page 2).
        const exported = await exportPdfPagesAsImages(rotateRealPdf, join(tempDir, 'rotate-real-export.png'));
        expect(exported).toHaveLength(3);
        const exportedImages = await Promise.all(exported.map((path) => decodeImageRgba(path)));
        // Page 1: portrait 100:200 (height = 2 * width), Page 2: portrait 80:140, Page 3: landscape 300:120.
        expect(exportedImages[0]!.height).toBe(exportedImages[0]!.width * 2);
        expect(Math.round((exportedImages[1]!.height / exportedImages[1]!.width) * 100)).toBe(Math.round((140 / 80) * 100));
        expect(exportedImages[2]!.width).toBeGreaterThan(exportedImages[2]!.height);
        expectDominantColor(exportedImages[0]!.samplePixel(exportedImages[0]!.width * 0.2, exportedImages[0]!.height * 0.1), 'red');
        expectDominantColor(exportedImages[0]!.samplePixel(exportedImages[0]!.width * 0.8, exportedImages[0]!.height * 0.85), 'light');
        expectDominantColor(exportedImages[1]!.samplePixel(exportedImages[1]!.width * 0.2, exportedImages[1]!.height * 0.12), 'blue');
        expectDominantColor(exportedImages[1]!.samplePixel(exportedImages[1]!.width * 0.8, exportedImages[1]!.height * 0.85), 'light');
        expectDominantColor(exportedImages[2]!.samplePixel(exportedImages[2]!.width * 0.5, exportedImages[2]!.height * 0.5), 'green');

        // 2. Raster print handoff: portrait @page rules and upright portrait rendered JPEGs (at 180 DPI = 2.5 px/pt).
        const printJob = await createRasterPrintHtmlPath(rotateRealPdf, 'Rotate Real');
        expect(printJob).not.toBeNull();
        const {pageRules, imageFiles} = parsePrintHtmlPages(await readFile(printJob!.htmlPath, 'utf8'));
        expect(pageRules).toEqual([
            {pageNumber: 1, widthPts: 100, heightPts: 200},
            {pageNumber: 2, widthPts: 80, heightPts: 140},
            {pageNumber: 3, widthPts: 300, heightPts: 120},
        ]);
        const printImages = await Promise.all(
            imageFiles.map((file) => decodeImageRgba(file.startsWith('file:') ? fileURLToPath(file) : file)),
        );
        expect(printImages.map(({width, height}) => [width, height])).toEqual([
            [250, 500],
            [200, 350],
            [750, 300],
        ]);
        expectDominantColor(printImages[0]!.samplePixel(50, 50), 'red');
        expectDominantColor(printImages[1]!.samplePixel(40, 40), 'blue');

        // 3. PDF optimization: produces upright portrait output matching native geometry and PDF.js.
        const optimizedPdf = join(tempDir, 'rotate-real-optimized.pdf');
        const optimizeResult = await optimizePdfToFile(
            rotateRealPdf,
            optimizedPdf,
            {preset: 'balancedScanned'},
            {requestId: requireRequestId('bts2-opt')},
        );
        expect(optimizeResult.outcome).toBe('saved');
        expect(existsSync(optimizedPdf)).toBe(true);

        const optimizedSizes = await readAllPageSizes(optimizedPdf, tempDir);
        expect(
            optimizedSizes.map((page) => {
                const physical = resolvePdfPhysicalPageSize(page);
                return [Math.round(physical.widthPts), Math.round(physical.heightPts)];
            }),
        ).toEqual([
            [100, 200],
            [80, 140],
            [300, 120],
        ]);

        const reRendered = await exportPdfPagesAsImages(optimizedPdf, join(tempDir, 'rotate-real-opt-check.png'));
        const optImages = await Promise.all(reRendered.map((path) => decodeImageRgba(path)));
        expect(optImages[0]!.height / optImages[0]!.width).toBeCloseTo(2, 1);
        expect(optImages[1]!.height / optImages[1]!.width).toBeCloseTo(140 / 80, 1);
        expect(optImages[0]!.height).toBeGreaterThan(optImages[0]!.width);
        expect(optImages[1]!.height).toBeGreaterThan(optImages[1]!.width);
        expectDominantColor(optImages[0]!.samplePixel(optImages[0]!.width * 0.2, optImages[0]!.height * 0.1), 'red');
        expectDominantColor(optImages[0]!.samplePixel(optImages[0]!.width * 0.8, optImages[0]!.height * 0.85), 'light');
        expectDominantColor(optImages[1]!.samplePixel(optImages[1]!.width * 0.2, optImages[1]!.height * 0.12), 'blue');
    });

    it('rasterizes canonical CropBox ∩ MediaBox slice (160x330) in desktop Scan Cleanup renderers on rotated-intersection.pdf (S-TS2)', async () => {
        // Exact rotated-intersection.pdf geometry:
        // MediaBox [-30, -20, 170, 80], CropBox [-60, 0, 135, 140], Rotate -90 (270), UserUnit 2.
        // Canonical CropBox ∩ MediaBox = [-30, 0, 135, 80] => 165x80 raw => rotated UserUnit=2 => 160x330 physical pts.
        // At 72 physical DPI (144 effective Poppler DPI): canonical slice is 160x330 px (not raw CropBox 200x330 px).
        const rotatedIntersectionPdf = await buildFixturePdf(join(tempDir, 'rotated-intersection.pdf'), [
            {
                mediaBox: [-30, -20, 170, 80],
                cropBox: [-60, 0, 135, 140],
                rotation: -90,
                userUnit: 2,
                markers: [
                    // Blue stripe lies in y=[-20..0], which is outside CropBox and must be excluded.
                    {x: -30, y: -20, width: 165, height: 20, color: {r: 20, g: 20, b: 220}},
                    // Red rectangle lies inside CropBox ∩ MediaBox [-30, 0, 135, 80].
                    {x: 30, y: 20, width: 80, height: 40, color: {r: 220, g: 20, b: 20}},
                ],
            },
        ]);

        const pages = await readAllPageSizes(rotatedIntersectionPdf, tempDir);
        expect(pages).toHaveLength(1);
        const cropView = toCropBoxPageSize(pages[0]!);
        const popplerRender = resolveScanCleanupPopplerPageRender(cropView, 72);
        expect(popplerRender).toEqual({
            popplerDpi: 144,
            renderBox: 'mediabox',
            crop: {x: 0, y: 70, width: 160, height: 330},
        });

        const toolPaths = resolveExternalPopplerToolPaths();
        const limits = {
            expectedWidthPx: 160,
            expectedHeightPx: 330,
            maxDimensionPx: 10_000,
            maxPixels: 10_000_000,
        };

        // 1. Single-page renderer (used by scan cleanup conversion and single-page detection).
        const singlePpmPath = join(tempDir, 'scan-cleanup-single.ppm');
        const {renderPagePpm} = createScanCleanupRenderers(runNativeToolCommand);
        await renderPagePpm(
            {pdftoppmBinary: toolPaths.pdftoppm},
            () => undefined,
            1,
            rotatedIntersectionPdf,
            singlePpmPath,
            popplerRender.popplerDpi,
            undefined,
            new AbortController().signal,
            popplerRender.crop,
            limits,
            popplerRender.renderBox,
            'exclude',
        );
        expect(parsePpmDimensions(await readFile(singlePpmPath))).toEqual({width: 160, height: 330});
    });

    it('canonicalizes Real /Rotate 0.0 overriding inherited /Rotate 90 across export, raster print, and optimization (Blocker 2)', async () => {
        // Parent /Pages has /Rotate 90, leaf page overrides with PDF Real /Rotate 0.0.
        // Landscape 200x100 MediaBox with red marker in raw top-left (x=10..50, y=60..90).
        // Native geometry reports rotation 0 (landscape 200x100); Poppler pdfinfo reports 90 (portrait).
        const realZeroPdf = await buildFixturePdf(join(tempDir, 'real-rotate-zero-override.pdf'), [
            {
                mediaBox: [0, 0, 200, 100],
                parentRotation: 90,
                realRotation: '0.0',
                markers: [{x: 10, y: 60, width: 40, height: 30, color: {r: 220, g: 20, b: 20}}],
                embeddedImage: {
                    widthPx: 300,
                    heightPx: 150,
                    x: 80,
                    y: 10,
                    width: 100,
                    height: 80,
                    color: '#cccccc',
                    noisy: true,
                },
            },
        ]);

        // Confirm fixture triggers Poppler's Real /Rotate 0.0 bug (native=0, popplerRotation=90, pdfinfo oracle=90).
        const nativeSizes = await readAllPageSizes(realZeroPdf, tempDir);
        expect(nativeSizes.map((page) => page.rotation)).toEqual([0]);
        expect(nativeSizes.map((page) => page.popplerRotation)).toEqual([90]);
        const {stdout: pdfinfoOut} = await runNativeToolCommand(resolveTestOraclePdfinfoBinary(), ['-f', '1', '-l', '1', realZeroPdf]);
        expect(parsePopplerPdfInfoRotations(pdfinfoOut)).toEqual(new Map([[1, 90]]));

        // 1. Image export renders upright landscape 200:100 with red marker in top-left.
        const exported = await exportPdfPagesAsImages(realZeroPdf, join(tempDir, 'real-zero-export.png'));
        expect(exported).toHaveLength(1);
        const exportedImg = await decodeImageRgba(exported[0]!);
        expect(exportedImg.width).toBe(exportedImg.height * 2);
        expectDominantColor(exportedImg.samplePixel(exportedImg.width * 0.15, exportedImg.height * 0.25), 'red');

        // 2. Raster print handoff renders landscape 200x100 pts (500x250 px at 180 DPI).
        const printJob = await createRasterPrintHtmlPath(realZeroPdf, 'Real Zero Override');
        expect(printJob).not.toBeNull();
        const {pageRules, imageFiles} = parsePrintHtmlPages(await readFile(printJob!.htmlPath, 'utf8'));
        expect(pageRules).toEqual([{pageNumber: 1, widthPts: 200, heightPts: 100}]);
        const printImg = await decodeImageRgba(imageFiles[0]!.startsWith('file:') ? fileURLToPath(imageFiles[0]!) : imageFiles[0]!);
        expect([printImg.width, printImg.height]).toEqual([500, 250]);
        expectDominantColor(printImg.samplePixel(75, 62), 'red');

        // 3. PDF optimization produces landscape 200x100 output matching native geometry.
        const optimizedPdf = join(tempDir, 'real-zero-optimized.pdf');
        const optimizeResult = await optimizePdfToFile(
            realZeroPdf,
            optimizedPdf,
            {preset: 'balancedScanned'},
            {requestId: requireRequestId('r2-blocker2-opt')},
        );
        expect(optimizeResult.outcome).toBe('saved');
        const optExported = await exportPdfPagesAsImages(optimizedPdf, join(tempDir, 'real-zero-opt-check.png'));
        const optImg = await decodeImageRgba(optExported[0]!);
        expect(optImg.width).toBeGreaterThan(optImg.height);
        expect(optImg.width / optImg.height).toBeCloseTo(2, 1);
        expectDominantColor(optImg.samplePixel(optImg.width * 0.15, optImg.height * 0.25), 'red');
    });

    it('canonicalizes Real /Rotate 90.0 in Scan Cleanup so 170x80 CropBox renders exact 80x170 with artwork preserved (Should 1)', async () => {
        // MediaBox [0,0,200,100], CropBox [10,10,180,90] (170x80 raw), Real /Rotate 90.0 -> 80x170 upright!
        // Red marker inside CropBox at x=120..170, y=20..80 (would be completely cut off if Poppler rendered at 0° as 80x80).
        const realRotCropPdf = await buildFixturePdf(join(tempDir, 'scan-cleanup-real-rot-90.pdf'), [
            {
                mediaBox: [0, 0, 200, 100],
                cropBox: [10, 10, 180, 90],
                realRotation: '90.0',
                markers: [{x: 120, y: 20, width: 50, height: 60, color: {r: 220, g: 20, b: 20}}],
            },
        ]);

        const pages = await readAllPageSizes(realRotCropPdf, tempDir);
        expect(pages).toHaveLength(1);
        expect(pages[0]!.rotation).toBe(90);
        expect(pages[0]!.popplerRotation).toBe(0);

        const toolPaths = resolveExternalPopplerToolPaths();
        const canonicalPdf = await prepareScanCleanupPopplerRotationPdf({
            sourcePdfPath: realRotCropPdf,
            scratchDir: tempDir,
            pages: pages.map((page) => ({
                pageNumber: page.pageNumber,
                rotation: page.rotation,
                popplerRotation: page.popplerRotation,
            })),
            qpdfBinary: resolveDesktopQpdfPath(),
            runCommand: runNativeToolCommand,
            signal: new AbortController().signal,
            log: () => undefined,
        });
        expect(canonicalPdf).not.toBe(realRotCropPdf);

        const cropView = toCropBoxPageSize(pages[0]!);
        const popplerRender = resolveScanCleanupPopplerPageRender(cropView, 72);
        expect(popplerRender).toEqual({
            popplerDpi: 72,
            renderBox: 'mediabox',
            crop: {x: 10, y: 10, width: 80, height: 170},
        });

        const outPpm = join(tempDir, 'scan-cleanup-real-rot-90.ppm');
        const {renderPagePpm} = createScanCleanupRenderers(runNativeToolCommand);
        await renderPagePpm(
            {pdftoppmBinary: toolPaths.pdftoppm},
            () => undefined,
            1,
            canonicalPdf,
            outPpm,
            popplerRender.popplerDpi,
            undefined,
            new AbortController().signal,
            popplerRender.crop,
            {expectedWidthPx: 80, expectedHeightPx: 170, maxDimensionPx: 10_000, maxPixels: 10_000_000},
            popplerRender.renderBox,
            'exclude',
        );
        const ppm = parsePpmImage(await readFile(outPpm));
        expect({width: ppm.width, height: ppm.height}).toEqual({width: 80, height: 170});
        // Red marker at raw x=120..170, y=20..80 rotates 90° CW into CropBox-local x=10..70, y=110..160.
        const rawBytes = await readFile(outPpm);
        const offset = ppm.dataOffset + (135 * ppm.width + 40) * 3;
        expectDominantColor({r: rawBytes[offset]!, g: rawBytes[offset + 1]!, b: rawBytes[offset + 2]!}, 'red');
    });

    it('excludes artwork outside a fractional CropBox at x=10.75 pt in Scan Cleanup render plan with real pdftoppm (Should 2)', async () => {
        // Page 1: Fractional left CropBox [10.75, 0, 200, 300] (touching top/right/bottom of MediaBox [0,0,200,300]).
        // Page 2: Strictly-inside fractional CropBox [10.75, 10.25, 189.25, 289.75] inside MediaBox [0,0,200,300].
        // Both have a black stripe at x=0..10.5 pt strictly outside the CropBox, and green artwork inside.
        const fractionalPdf = await buildFixturePdf(join(tempDir, 'scan-cleanup-fractional-crop.pdf'), [
            {
                mediaBox: [0, 0, 200, 300],
                cropBox: [10.75, 0, 200, 300],
                markers: [
                    {x: 0, y: 0, width: 10.5, height: 300, color: {r: 0, g: 0, b: 0}},
                    {x: 40, y: 40, width: 100, height: 100, color: {r: 20, g: 190, b: 20}},
                ],
            },
            {
                mediaBox: [0, 0, 200, 300],
                cropBox: [10.75, 10.25, 189.25, 289.75],
                markers: [
                    {x: 0, y: 0, width: 10.5, height: 300, color: {r: 0, g: 0, b: 0}},
                    {x: 40, y: 40, width: 100, height: 100, color: {r: 20, g: 190, b: 20}},
                ],
            },
        ]);

        const pages = await readAllPageSizes(fractionalPdf, tempDir);
        expect(pages).toHaveLength(2);
        const toolPaths = resolveExternalPopplerToolPaths();
        const {renderPagePpm} = createScanCleanupRenderers(runNativeToolCommand);

        // Strictly-inside fractional CropBox uses Poppler's native -cropbox with no MediaBox slice.
        const strictPlan = resolveScanCleanupPopplerPageRender(toCropBoxPageSize(pages[1]!), 72);
        expect(strictPlan).toEqual({popplerDpi: 72, renderBox: 'cropbox'});

        // Both pages must produce ZERO dark/black pixels on the left border (col 0..2).
        for (const page of pages) {
            const plan = resolveScanCleanupPopplerPageRender(toCropBoxPageSize(page), 72);
            const outPpm = join(tempDir, `fractional-p${page.pageNumber}.ppm`);
            await renderPagePpm(
                {pdftoppmBinary: toolPaths.pdftoppm},
                () => undefined,
                page.pageNumber,
                fractionalPdf,
                outPpm,
                plan.popplerDpi,
                undefined,
                new AbortController().signal,
                plan.crop,
                {expectedWidthPx: 200, expectedHeightPx: 300, maxDimensionPx: 10_000, maxPixels: 10_000_000},
                plan.renderBox,
                'exclude',
            );
            const bytes = await readFile(outPpm);
            const ppm = parsePpmImage(bytes);
            let darkLeftBorderPixels = 0;
            for (let y = 0; y < ppm.height; y += 1) {
                const offset = ppm.dataOffset + (y * ppm.width + 0) * 3;
                if (bytes[offset]! < 128 && bytes[offset + 1]! < 128 && bytes[offset + 2]! < 128) {
                    darkLeftBorderPixels += 1;
                }
            }
            expect(darkLeftBorderPixels).toBe(0);
        }
    });

    it('matches bundled Poppler pdftoppm pixels across all nine W05 rotation cases without invoking pdfinfo', async () => {
        // Construct the exact nine-page fixture from W05 ledger:
        // 200x100 MediaBox, inset 170x80 CropBox [15, 10, 185, 90], asymmetric red (bottom-left) & blue (top-right) marks.
        const contentStream =
            '0.95 0.95 0.95 rg 0 0 200 100 re f 0.9 0.1 0.1 rg 20 15 35 25 re f 0.1 0.1 0.9 rg 135 60 35 20 re f';
        const buildNinePagePdf = (materializeCanonical: boolean) => {
            const objs: Array<string | null> = [null, null]; // 1=Catalog, 2=Root Pages
            const addObj = (body: string | null) => {
                objs.push(body);
                return objs.length;
            };
            const contentId = addObj(`<< /Length ${Buffer.byteLength(contentStream)} >>\nstream\n${contentStream}\nendstream`);
            const indirectReal270Id = addObj('270.0');
            const indirectInt270Id = addObj('270');

            // 9 cases: [label, gpRot, pRot, leafRot, expectedEvb, expectedPoppler]
            const specs: Array<[string, string | null, string | null, string | null, 0 | 90 | 180 | 270, 0 | 90 | 180 | 270]> = [
                ['direct Real 90', null, null, '90.0', 90, 0],
                ['direct Real 0 over inherited int 90', null, '90', '0.0', 0, 90],
                ['inherited Real -90 below int 90', '90', '-90.0', null, 270, 90],
                ['indirect Real 270', null, null, `${indirectReal270Id} 0 R`, 270, 0],
                ['Real 45 over inherited int 90', null, '90', '45.0', 0, 90],
                ['control inherited int 90', null, '90', null, 90, 90],
                ['control indirect int 270', null, null, `${indirectInt270Id} 0 R`, 270, 270],
                ['control int 0 over parent int 90', null, '90', '0', 0, 0],
                ['control Real 0 alone', null, null, '0.0', 0, 0],
            ];

            const topKids: string[] = [];
            for (const [, gpRot, pRot, leafRot, expectedEvb] of specs) {
                const gpId = addObj(null);
                const pId = addObj(null);
                const effectiveLeafRot = materializeCanonical ? String(expectedEvb) : leafRot;
                const pageDict = [
                    '<< /Type /Page',
                    `/Parent ${pId} 0 R`,
                    '/MediaBox [0 0 200 100]',
                    '/CropBox [15 10 185 90]',
                    `/Contents ${contentId} 0 R`,
                    '/Resources << >>',
                    ...(effectiveLeafRot !== null ? [`/Rotate ${effectiveLeafRot}`] : []),
                    '>>',
                ].join(' ');
                const pageId = addObj(pageDict);
                objs[pId - 1] = [
                    '<< /Type /Pages',
                    `/Parent ${gpId} 0 R`,
                    `/Kids [${pageId} 0 R]`,
                    '/Count 1',
                    ...(!materializeCanonical && pRot !== null ? [`/Rotate ${pRot}`] : []),
                    '>>',
                ].join(' ');
                objs[gpId - 1] = [
                    '<< /Type /Pages',
                    '/Parent 2 0 R',
                    `/Kids [${pId} 0 R]`,
                    '/Count 1',
                    ...(!materializeCanonical && gpRot !== null ? [`/Rotate ${gpRot}`] : []),
                    '>>',
                ].join(' ');
                topKids.push(`${gpId} 0 R`);
            }
            objs[0] = '<< /Type /Catalog /Pages 2 0 R >>';
            objs[1] = `<< /Type /Pages /Kids [${topKids.join(' ')}] /Count ${specs.length} >>`;

            const chunks: Buffer[] = [Buffer.from('%PDF-1.7\n', 'ascii')];
            let offset = chunks[0]!.length;
            const offsets: number[] = [0];
            for (let i = 0; i < objs.length; i += 1) {
                offsets.push(offset);
                const entry = Buffer.from(`${i + 1} 0 obj\n${objs[i]!}\nendobj\n`, 'ascii');
                chunks.push(entry);
                offset += entry.length;
            }
            const xrefOffset = offset;
            chunks.push(Buffer.from(`xref\n0 ${objs.length + 1}\n0000000000 65535 f \n`, 'ascii'));
            for (const objOffset of offsets.slice(1)) {
                chunks.push(Buffer.from(`${String(objOffset).padStart(10, '0')} 00000 n \n`, 'ascii'));
            }
            chunks.push(Buffer.from(`trailer\n<< /Size ${objs.length + 1} /Root 1 0 R >>\nstartxref\n${xrefOffset}\n%%EOF\n`, 'ascii'));
            return {bytes: Buffer.concat(chunks), specs};
        };

        const rawFixture = buildNinePagePdf(false);
        const canonicalControl = buildNinePagePdf(true);
        const rawPdfPath = join(tempDir, 'w05-nine-cases-raw.pdf');
        const canonicalControlPdfPath = join(tempDir, 'w05-nine-cases-canonical-control.pdf');
        await writeFile(rawPdfPath, rawFixture.bytes);
        await writeFile(canonicalControlPdfPath, canonicalControl.bytes);

        const pages = await readAllPageSizes(rawPdfPath, tempDir);
        expect(pages).toHaveLength(9);
        expect(pages.map((p) => p.rotation)).toEqual(rawFixture.specs.map((s) => s[4]));
        expect(pages.map((p) => p.popplerRotation)).toEqual(rawFixture.specs.map((s) => s[5]));

        // Independent oracle check against dev-staged pdfinfo confirms all 9 predictions match Poppler 26.02.0.
        const {stdout: oracleOut} = await runNativeToolCommand(resolveTestOraclePdfinfoBinary(), ['-f', '1', '-l', '9', rawPdfPath]);
        const oracleMap = parsePopplerPdfInfoRotations(oracleOut);
        for (const page of pages) {
            expect(oracleMap.get(page.pageNumber)).toBe(page.popplerRotation);
        }

        // Selective qpdf staging driven purely by page-ops popplerRotation (zero pdfinfo calls):
        // only the 5 disagreeing pages are rewritten; the 4 agreeing controls stay untouched.
        const stagedPdfPath = await prepareScanCleanupPopplerRotationPdf({
            sourcePdfPath: rawPdfPath,
            scratchDir: tempDir,
            pages: pages.map((p) => ({pageNumber: p.pageNumber, rotation: p.rotation, popplerRotation: p.popplerRotation})),
            qpdfBinary: resolveDesktopQpdfPath(),
            runCommand: runNativeToolCommand,
            signal: new AbortController().signal,
            log: () => undefined,
        });
        expect(stagedPdfPath).not.toBe(rawPdfPath);

        // Agreeing-only subset must NOT stage a qpdf copy at all (reuses source path directly).
        const controlOnlyPath = await prepareScanCleanupPopplerRotationPdf({
            sourcePdfPath: rawPdfPath,
            scratchDir: tempDir,
            pages: pages.slice(5).map((p) => ({pageNumber: p.pageNumber, rotation: p.rotation, popplerRotation: p.popplerRotation})),
            qpdfBinary: resolveDesktopQpdfPath(),
            runCommand: runNativeToolCommand,
            signal: new AbortController().signal,
            log: () => undefined,
        });
        expect(controlOnlyPath).toBe(rawPdfPath);

        // Compare byte-identical pdftoppm PPM outputs across all 9 pages against explicit canonical integer control.
        const toolPaths = resolveExternalPopplerToolPaths();
        for (let pageNumber = 1; pageNumber <= 9; pageNumber += 1) {
            const stagedPrefix = join(tempDir, `nine-staged-p${pageNumber}`);
            const controlPrefix = join(tempDir, `nine-control-p${pageNumber}`);
            await runNativeToolCommand(toolPaths.pdftoppm, [
                '-cropbox',
                '-r',
                '72',
                '-f',
                String(pageNumber),
                '-l',
                String(pageNumber),
                '-singlefile',
                stagedPdfPath,
                stagedPrefix,
            ]);
            await runNativeToolCommand(toolPaths.pdftoppm, [
                '-cropbox',
                '-r',
                '72',
                '-f',
                String(pageNumber),
                '-l',
                String(pageNumber),
                '-singlefile',
                canonicalControlPdfPath,
                controlPrefix,
            ]);
            const stagedPpm = await readFile(`${stagedPrefix}.ppm`);
            const controlPpm = await readFile(`${controlPrefix}.ppm`);
            expect(stagedPpm.equals(controlPpm), `page ${pageNumber} (${rawFixture.specs[pageNumber - 1]![0]}) PPM bytes must match`).toBe(true);
        }
    });

    it('runs export, raster print, optimization, visible-page search, and OCR cleanly when pdfinfo is physically absent (W05 Stage 4)', async () => {
        // Build a cropped, Real-rotated PDF with visible & hidden text plus a noisy image so every sibling path runs for real.
        const fixturePdf = await buildFixturePdf(join(tempDir, 'no-pdfinfo-sibling-fixture.pdf'), [
            {
                mediaBox: [0, 0, 200, 100],
                cropBox: [20, 10, 180, 90],
                realRotation: '90.0',
                markers: [{x: 20, y: 10, width: 35, height: 35, color: {r: 220, g: 20, b: 20}}],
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
        searchPage.drawText('VISIBLE_WITHOUT_PDFINFO', {x: 10, y: 160, size: 10});
        searchPage.drawText('HIDDEN_OUTSIDE_CROP', {x: 260, y: 160, size: 10});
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
        const {pageRules} = parsePrintHtmlPages(await readFile(printJob!.htmlPath, 'utf8'));
        expect(pageRules).toEqual([{pageNumber: 1, widthPts: 80, heightPts: 160}]);

        // 3. Raster PDF optimization (runs on pdfRasterHost with zero product-side Poppler)
        const optimizedPdf = join(tempDir, 'no-pdfinfo-optimized.pdf');
        const optResult = await optimizePdfToFile(
            fixturePdf,
            optimizedPdf,
            {preset: 'balancedScanned'},
            {requestId: requireRequestId('w05-no-pdfinfo-opt')},
        );
        expect(optResult.outcome).toBe('saved');
        expect(existsSync(optimizedPdf)).toBe(true);

        // 4. Visible-page search (full stream + page-scoped assistant read)
        const {readPdfPageTexts, streamPdfPageTexts} = await import('@electron/features/search/pdfPageTexts');
        const streamed: string[] = [];
        for await (const page of streamPdfPageTexts(searchPdf, {visiblePageOnly: true})) {
            streamed.push(page.text);
        }
        expect(streamed.join('\n')).toContain('VISIBLE_WITHOUT_PDFINFO');
        expect(streamed.join('\n')).not.toContain('HIDDEN_OUTSIDE_CROP');
        const scoped = await readPdfPageTexts(searchPdf, [1], undefined, {visiblePageOnly: true});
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
                                    words: [{text: 'OCR_SURVIVED', bbox: [20, 40, 200, 80], direction: 'ltr', spaceAfter: false}],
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
                    yield {pageNumber: requirePageNumber(1), layerPath};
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
