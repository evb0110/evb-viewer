import { execFileSync } from 'node:child_process';
import { createHash, randomUUID } from 'node:crypto';
import { existsSync } from 'node:fs';
import { copyFile, mkdir, mkdtemp, readdir, readFile, rename, rm, writeFile } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import { basename, join } from 'node:path';
import { createPdfPageViewport } from 'evb-pdf-rs';
import { PDFDocument, PDFName, PDFNumber, PDFString, StandardFonts, rgb } from 'pdf-lib';
import { afterAll, afterEach, beforeAll, beforeEach, describe, expect, it, vi } from 'vitest';
import { decodePdfPageTile } from '@app/modules/pdf-viewer/engine/pdf-document-source/renderPdfPageTiles';
import { decodePageGeometry } from '@contracts/decodePageGeometry';
import { resolvePdfRasterDimensions } from '@pdf-core/popplerPageGeometry';
import { isRecordedProcessRunning, OWN_PROFILE, readProcessStartTime } from '@electron/utils/processIdentity';
import { resolveExternalPdfOracle } from '@tests/helpers/externalPdfOracle';

const REPO_ROOT = join(import.meta.dirname, '..', '..', '..');
const RASTER_FIXTURES_DIR = join(REPO_ROOT, 'tests', 'fixtures', 'pdf-raster');
const POPPLER_BINARIES = new Set(['pdftoppm', 'pdfinfo', 'pdftotext', 'pdfimages']);
const TEST_TIMEOUT_MS = 120_000;

interface IRecordedEngineProcess {
    pid: number;
    mode: string;
    startTime: string | null;
    startTimeReady: Promise<void>;
}

const state = vi.hoisted(() => ({
    appTempRoot: '',
    productPopplerCalls: 0,
    spawnedEngines: [] as IRecordedEngineProcess[],
    onEngineSpawned: null as ((entry: IRecordedEngineProcess) => void) | null,
}));

vi.mock('@electron/utils/appTempDir', () => ({
    getAppTempDir: () => state.appTempRoot,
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
            const child = actual.spawnNativeChildProcess(...args);
            if (binaryName === 'evb-engine' && typeof child.pid === 'number' && child.pid > 0) {
                const pid = child.pid;
                const entry: IRecordedEngineProcess = {
                    pid,
                    mode: args[1][0] ?? 'unknown',
                    startTime: null,
                    startTimeReady: Promise.resolve(),
                };
                entry.startTimeReady = readProcessStartTime(pid)
                    .then((startTime) => {
                        entry.startTime = startTime;
                    })
                    .catch(() => undefined);
                state.spawnedEngines.push(entry);
                state.onEngineSpawned?.(entry);
            }
            return child;
        },
    };
});

const { runDesktopEngine, shutdownDesktopEngine } = await import('@electron/engine');

interface IRgbColor {
    r: number;
    g: number;
    b: number;
}

interface IPnmHeaderInfo {
    format: 'P5' | 'P6';
    channels: 1 | 3;
    width: number;
    height: number;
    headerBytes: number;
    pixelBytes: number;
    expectedTotalBytes: number;
}

interface IPdfBoxSpec {
    xPoints: number;
    yPoints: number;
    widthPoints: number;
    heightPoints: number;
}

interface IRenderPageToPnmOptions {
    page: number;
    box: IPdfBoxSpec;
    rotation: number;
    userUnit: number;
    dpi: number;
    channels: 1 | 3;
    intent: 'none' | 'display' | 'print';
    boxMode?: 'view' | 'media';
    layerPolicy?: 'intent-usage' | 'pdf-default';
    layerIntent?: 'display' | 'print';
    region?: { x: number; y: number; width: number; height: number };
    maxTilePx?: number;
    signal?: AbortSignal;
}

function sha256Bytes(bytes: Uint8Array) {
    return createHash('sha256').update(bytes).digest('hex');
}

function parseNetpbm(bytes: Uint8Array) {
    const probeLength = Math.min(bytes.byteLength, 64);
    const decoded = new TextDecoder('latin1').decode(bytes.subarray(0, probeLength));
    const match = /^(P[56])\n([1-9]\d*) ([1-9]\d*)\n255\n/u.exec(decoded);
    if (!match) {
        throw new Error('Failed to parse binary Netpbm header');
    }
    const format: 'P5' | 'P6' = match[1] === 'P5' ? 'P5' : 'P6';
    const channels: 1 | 3 = format === 'P5' ? 1 : 3;
    const width = Number(match[2]);
    const height = Number(match[3]);
    const headerBytes = match[0].length;
    const pixelBytes = width * height * channels;
    const expectedTotalBytes = headerBytes + pixelBytes;
    const header: IPnmHeaderInfo = {
        format,
        channels,
        width,
        height,
        headerBytes,
        pixelBytes,
        expectedTotalBytes,
    };
    expect(bytes.byteLength).toBe(header.expectedTotalBytes);
    const sample = (x: number, y: number): IRgbColor => {
        const px = Math.max(0, Math.min(header.width - 1, Math.floor(x)));
        const py = Math.max(0, Math.min(header.height - 1, Math.floor(y)));
        const offset = header.headerBytes + (py * header.width + px) * header.channels;
        if (header.channels === 1) {
            const luma = bytes[offset]!;
            return { r: luma, g: luma, b: luma };
        }
        return {
            r: bytes[offset]!,
            g: bytes[offset + 1]!,
            b: bytes[offset + 2]!,
        };
    };
    return { header, sample };
}

function createNetpbmBuffer(width: number, height: number, channels: 1 | 3) {
    const header = new TextEncoder().encode(`${channels === 1 ? 'P5' : 'P6'}\n${width} ${height}\n255\n`);
    const image = new Uint8Array(header.byteLength + width * height * channels);
    image.set(header);
    return { image, offset: header.byteLength, channels, width, height };
}

function writeRgbaTileIntoNetpbm(
    target: ReturnType<typeof createNetpbmBuffer>,
    rgba: Uint8Array,
    left: number,
    top: number,
    tileWidth: number,
    tileHeight: number,
) {
    const { channels, width, offset, image } = target;
    for (let row = 0; row < tileHeight; row += 1) {
        let src = row * tileWidth * 4;
        let dst = offset + ((top + row) * width + left) * channels;
        if (channels === 1) {
            for (let col = 0; col < tileWidth; col += 1) {
                const r = rgba[src++]!;
                const g = rgba[src++]!;
                const b = rgba[src++]!;
                src += 1;
                // Integer BT.601 luma, rounded.
                image[dst++] = (77 * r + 150 * g + 29 * b + 128) >> 8;
            }
        } else {
            for (let col = 0; col < tileWidth; col += 1) {
                image[dst++] = rgba[src++]!;
                image[dst++] = rgba[src++]!;
                image[dst++] = rgba[src++]!;
                src += 1;
            }
        }
    }
}

function computeImageMae(a: Uint8Array, b: Uint8Array) {
    const pa = parseNetpbm(a);
    const pb = parseNetpbm(b);
    expect(pa.header.width).toBe(pb.header.width);
    expect(pa.header.height).toBe(pb.header.height);
    expect(pa.header.channels).toBe(pb.header.channels);
    const count = pa.header.pixelBytes;
    let sum = 0;
    for (let i = 0; i < count; i += 1) {
        sum += Math.abs(a[pa.header.headerBytes + i]! - b[pb.header.headerBytes + i]!);
    }
    return sum / count;
}

function expectDominantColor(color: IRgbColor, expected: 'red' | 'green' | 'blue' | 'neutral') {
    if (expected === 'red') {
        expect(color.r).toBeGreaterThan(170);
        expect(color.g).toBeLessThan(80);
        expect(color.b).toBeLessThan(80);
    } else if (expected === 'green') {
        expect(color.g).toBeGreaterThan(140);
        expect(color.r).toBeLessThan(80);
        expect(color.b).toBeLessThan(80);
    } else if (expected === 'blue') {
        expect(color.b).toBeGreaterThan(170);
        expect(color.r).toBeLessThan(80);
        expect(color.g).toBeLessThan(90);
    } else {
        expect(color.r).toBeGreaterThan(225);
        expect(color.g).toBeGreaterThan(225);
        expect(color.b).toBeGreaterThan(225);
    }
}

async function listEngineScratchEntries(dir: string) {
    const entries = await readdir(dir).catch(() => [] as string[]);
    return entries.filter((name) => name.startsWith('engine-'));
}

async function assertEnginesExited(entries: readonly IRecordedEngineProcess[]) {
    await Promise.all(entries.map((entry) => entry.startTimeReady));
    for (const entry of entries) {
        expect(entry.pid).not.toBe(process.pid);
        expect(await isRecordedProcessRunning(entry.pid, entry.startTime, OWN_PROFILE)).toBe(false);
    }
}

async function renderPageToPnm(pdfPath: string, scratchDir: string, options: IRenderPageToPnmOptions) {
    const { box, rotation, userUnit, dpi, channels, intent, region, maxTilePx, signal } = options;
    const viewport = createPdfPageViewport({
        viewBox: [box.xPoints, box.yPoints, box.xPoints + box.widthPoints, box.yPoints + box.heightPoints],
        userUnit,
        scale: dpi / 72,
        rotation,
    });
    const dims = resolvePdfRasterDimensions(
        {
            widthPoints: box.widthPoints,
            heightPoints: box.heightPoints,
            rotation,
            userUnit,
        },
        dpi,
    );
    const fullWidth = dims.widthPx;
    const fullHeight = dims.heightPx;
    const originX = region?.x ?? 0;
    const originY = region?.y ?? 0;
    const outWidth = region?.width ?? fullWidth;
    const outHeight = region?.height ?? fullHeight;
    const baseMatrix = [
        viewport.transform[0]!,
        viewport.transform[1]!,
        viewport.transform[2]!,
        viewport.transform[3]!,
        viewport.transform[4]! - originX,
        viewport.transform[5]! - originY,
    ] as const;

    const tileLimit = maxTilePx ?? Math.max(outWidth, outHeight);
    const target = createNetpbmBuffer(outWidth, outHeight, channels);
    const slice = {
        intent,
        ...(options.boxMode === undefined ? {} : { box: options.boxMode }),
        ...(options.layerPolicy === undefined ? {} : { layerPolicy: options.layerPolicy }),
        ...(options.layerIntent === undefined ? {} : { layerIntent: options.layerIntent }),
    };

    let tileIndex = 0;
    for (let top = 0; top < outHeight; top += tileLimit) {
        const tileHeight = Math.min(tileLimit, outHeight - top);
        for (let left = 0; left < outWidth; left += tileLimit) {
            const tileWidth = Math.min(tileLimit, outWidth - left);
            const tileMatrix = [
                baseMatrix[0],
                baseMatrix[1],
                baseMatrix[2],
                baseMatrix[3],
                baseMatrix[4] - left,
                baseMatrix[5] - top,
            ];
            const tileOutPath = join(scratchDir, `tile-p${options.page}-${tileIndex++}-${randomUUID()}.rgba`);
            try {
                const res = await runDesktopEngine(
                    {
                        kind: 'pdf-operation',
                        options: {
                            operation: 'renderPageTile',
                            pages: [options.page],
                            payload: {
                                width: tileWidth,
                                height: tileHeight,
                                opaque: true,
                                matrix: tileMatrix,
                                slice,
                            },
                        },
                    },
                    [pdfPath],
                    { outputPath: tileOutPath, signal },
                );
                expect(res.output).toBe(tileOutPath);
                const rgba = await readFile(tileOutPath);
                expect(rgba.byteLength).toBe(tileWidth * tileHeight * 4);
                writeRgbaTileIntoNetpbm(target, rgba, left, top, tileWidth, tileHeight);
            } finally {
                await rm(tileOutPath, { force: true }).catch(() => undefined);
            }
        }
    }

    return target.image;
}

async function probePageGeometry(pdfPath: string, page: number) {
    const { report } = await runDesktopEngine(
        { kind: 'pdf-operation', options: { operation: 'getPageGeometry', pages: [page] } },
        [pdfPath],
    );
    const geometry = decodePageGeometry(report.data);
    expect(geometry).not.toBeNull();
    return geometry!;
}

async function buildGeometryFixturePdf(outputPath: string) {
    const pdf = await PDFDocument.create();
    const font = await pdf.embedFont(StandardFonts.HelveticaBold);

    // Page 1: Offset/negative MediaBox [-40, -30, 260, 170] with inset CropBox [10, 20, 210, 120] (200x100 pts)
    // Red mark at top-left of CropBox (x=10..50, y=80..120), Blue mark at bottom-right (x=170..210, y=20..60).
    {
        const page = pdf.addPage([300, 200]);
        page.setMediaBox(-40, -30, 300, 200);
        page.setCropBox(10, 20, 200, 100);
        page.drawRectangle({ x: -40, y: -30, width: 300, height: 200, color: rgb(0.96, 0.96, 0.96) });
        page.drawRectangle({ x: 10, y: 80, width: 40, height: 40, color: rgb(0.9, 0.05, 0.05) });
        page.drawRectangle({ x: 170, y: 20, width: 40, height: 40, color: rgb(0.05, 0.1, 0.9) });
    }

    // Page 2: Quarter turn 90 degrees, MediaBox [0, 0, 200, 100], Red at PDF bottom-left (0..40, 0..40) -> rendered top-left.
    {
        const page = pdf.addPage([200, 100]);
        page.node.set(PDFName.of('Rotate'), PDFNumber.of(90));
        page.drawRectangle({ x: 0, y: 0, width: 200, height: 100, color: rgb(0.96, 0.96, 0.96) });
        page.drawRectangle({ x: 0, y: 0, width: 40, height: 40, color: rgb(0.9, 0.05, 0.05) });
        page.drawRectangle({ x: 160, y: 60, width: 40, height: 40, color: rgb(0.05, 0.1, 0.9) });
    }

    // Page 3: Real /Rotate 90.0 (placeholder 4500 replaced in-place with 90.0)
    {
        const page = pdf.addPage([200, 100]);
        page.node.set(PDFName.of('Rotate'), PDFNumber.of(4500));
        page.drawRectangle({ x: 0, y: 0, width: 200, height: 100, color: rgb(0.96, 0.96, 0.96) });
        page.drawRectangle({ x: 0, y: 0, width: 40, height: 40, color: rgb(0.9, 0.05, 0.05) });
        page.drawRectangle({ x: 160, y: 60, width: 40, height: 40, color: rgb(0.05, 0.1, 0.9) });
    }

    // Page 4: /UserUnit 2.5 (100x80 user units = 250x200 pts physical)
    {
        const page = pdf.addPage([100, 80]);
        page.node.set(PDFName.of('UserUnit'), PDFNumber.of(2.5));
        page.drawRectangle({ x: 0, y: 0, width: 100, height: 80, color: rgb(0.96, 0.96, 0.96) });
        page.drawRectangle({ x: 0, y: 50, width: 30, height: 30, color: rgb(0.05, 0.75, 0.1) });
        page.drawRectangle({ x: 70, y: 0, width: 30, height: 30, color: rgb(0.05, 0.1, 0.9) });
    }

    // Page 5: Cross-tile seams (300x300 pts @ 72 DPI -> 300x300 px; tiled at 128px crosses x=128,256 & y=128,256)
    {
        const page = pdf.addPage([300, 300]);
        page.drawRectangle({ x: 0, y: 0, width: 300, height: 300, color: rgb(0.98, 0.98, 0.98) });
        page.drawRectangle({ x: 118, y: 118, width: 64, height: 64, color: rgb(0.85, 0.2, 0.1) });
        page.drawLine({ start: { x: 10, y: 290 }, end: { x: 290, y: 10 }, thickness: 4, color: rgb(0.1, 0.1, 0.1) });
        page.drawText('SEAM-CHECK-128-256', { x: 75, y: 160, size: 18, font, color: rgb(0.05, 0.1, 0.7) });
    }

    // Page 6: Annotations (none vs display vs print)
    // Green printable annotation at top-left (10..70, 130..190) with F=4,
    // plus Red display-only annotation at bottom-right (130..190, 10..70) with F=0.
    {
        const page = pdf.addPage([200, 200]);
        page.drawRectangle({ x: 0, y: 0, width: 200, height: 200, color: rgb(0.96, 0.96, 0.96) });
        const makeAppearance = (r: number, g: number, b: number) =>
            pdf.context.register(
                pdf.context.stream(`q ${r} ${g} ${b} rg 0 0 60 60 re f Q`, {
                    Type: PDFName.of('XObject'),
                    Subtype: PDFName.of('Form'),
                    BBox: [0, 0, 60, 60],
                }),
            );
        const greenPrintAnnot = pdf.context.register(
            pdf.context.obj({
                Type: PDFName.of('Annot'),
                Subtype: PDFName.of('Square'),
                Rect: [10, 130, 70, 190],
                F: 4,
                AP: { N: makeAppearance(0.05, 0.8, 0.1) },
                Contents: PDFString.of('Printable green stamp'),
            }),
        );
        const redScreenOnlyAnnot = pdf.context.register(
            pdf.context.obj({
                Type: PDFName.of('Annot'),
                Subtype: PDFName.of('Square'),
                Rect: [130, 10, 190, 70],
                F: 0,
                AP: { N: makeAppearance(0.9, 0.05, 0.05) },
                Contents: PDFString.of('Screen-only red stamp'),
            }),
        );
        page.node.set(PDFName.of('Annots'), pdf.context.obj([greenPrintAnnot, redScreenOnlyAnnot]));
    }

    const rawBytes = await pdf.save({ useObjectStreams: false });
    const buffer = Buffer.from(rawBytes);
    const placeholder = Buffer.from('/Rotate 4500', 'ascii');
    const replacement = Buffer.from('/Rotate 90.0', 'ascii');
    const offset = buffer.indexOf(placeholder);
    expect(offset).toBeGreaterThan(-1);
    replacement.copy(buffer, offset);
    await writeFile(outputPath, buffer);
}

async function buildInheritedRotateRealZeroPdf(outputPath: string) {
    const pdf = await PDFDocument.create();
    pdf.catalog.Pages().set(PDFName.of('Rotate'), PDFNumber.of(90));
    const page = pdf.addPage([200, 100]);
    // Leaf Real 0.0 overrides inherited integer 90 -> canonical rotation is 0.
    page.node.set(PDFName.of('Rotate'), PDFNumber.of(450));
    page.drawRectangle({ x: 0, y: 0, width: 200, height: 100, color: rgb(0.96, 0.96, 0.96) });
    page.drawRectangle({ x: 0, y: 60, width: 40, height: 40, color: rgb(0.9, 0.05, 0.05) });
    page.drawRectangle({ x: 160, y: 0, width: 40, height: 40, color: rgb(0.05, 0.1, 0.9) });

    const rawBytes = await pdf.save({ useObjectStreams: false });
    const buffer = Buffer.from(rawBytes);
    const placeholder = Buffer.from('/Rotate 450', 'ascii');
    const replacement = Buffer.from('/Rotate 0.0', 'ascii');
    const offset = buffer.indexOf(placeholder);
    expect(offset).toBeGreaterThan(-1);
    replacement.copy(buffer, offset);
    await writeFile(outputPath, buffer);
}

async function buildLargeRangePdf(outputPath: string) {
    const pdf = await PDFDocument.create();
    const page1 = pdf.addPage([200, 100]);
    page1.drawRectangle({ x: 0, y: 0, width: 200, height: 100, color: rgb(0.95, 0.95, 0.95) });
    page1.drawRectangle({ x: 10, y: 10, width: 50, height: 50, color: rgb(0.9, 0.1, 0.1) });
    // Unreferenced 2.5 MiB padding stream so range-backed reads never need to scan the bulk payload.
    const padding = new Uint8Array(2.5 * 1024 * 1024);
    for (let i = 0; i < padding.length; i += 4096) {
        padding[i] = (i >>> 12) & 0xff;
    }
    pdf.context.register(pdf.context.stream(padding));
    await writeFile(outputPath, await pdf.save({ useObjectStreams: false }));
}

async function buildSolidColorPdf(outputPath: string, color: readonly [number, number, number], pageCount = 1) {
    const pdf = await PDFDocument.create();
    for (let i = 0; i < pageCount; i += 1) {
        const page = pdf.addPage([200, 100]);
        page.drawRectangle({ x: 0, y: 0, width: 200, height: 100, color: rgb(color[0], color[1], color[2]) });
    }
    await writeFile(outputPath, await pdf.save({ useObjectStreams: false }));
}

describe('desktop evb-engine PDF raster fidelity, geometry, isolation, and lifecycle proof', () => {
    let workRoot = '';
    let fixturesDir = '';
    let scratchDir = '';
    let geometryPdfPath = '';
    let inheritedRealZeroPdfPath = '';
    let largeRangePdfPath = '';
    let multiPageCancelPdfPath = '';

    beforeAll(async () => {
        workRoot = await mkdtemp(join(tmpdir(), 'evb-desktop-pdf-raster-'));
        fixturesDir = join(workRoot, 'fixtures');
        scratchDir = join(workRoot, 'scratch');
        state.appTempRoot = join(workRoot, 'app-temp');
        await Promise.all([
            mkdir(fixturesDir, { recursive: true }),
            mkdir(scratchDir, { recursive: true }),
            mkdir(state.appTempRoot, { recursive: true }),
        ]);

        geometryPdfPath = join(fixturesDir, 'geometry.pdf');
        inheritedRealZeroPdfPath = join(fixturesDir, 'inherited-rot90-real0.pdf');
        largeRangePdfPath = join(fixturesDir, 'large-range.pdf');
        multiPageCancelPdfPath = join(fixturesDir, 'cancel-multipage.pdf');
        await Promise.all([
            buildGeometryFixturePdf(geometryPdfPath),
            buildInheritedRotateRealZeroPdf(inheritedRealZeroPdfPath),
            buildLargeRangePdf(largeRangePdfPath),
            buildSolidColorPdf(multiPageCancelPdfPath, [0.2, 0.4, 0.7], 8),
        ]);
    }, TEST_TIMEOUT_MS);

    beforeEach(() => {
        state.productPopplerCalls = 0;
    });

    afterEach(() => {
        expect(state.productPopplerCalls).toBe(0);
    });

    afterAll(async () => {
        await shutdownDesktopEngine();
        await assertEnginesExited(state.spawnedEngines);
        expect(await listEngineScratchEntries(state.appTempRoot)).toEqual([]);
        if (workRoot) {
            await rm(workRoot, { recursive: true, force: true }).catch(() => undefined);
        }
    });

    it.each([
        { width: 2738, height: 6110 },
        { width: 16384, height: 600 },
    ])('renders a $width × $height viewer tile without a seam at the raster limit', async ({ width, height }) => {
        // Compare the join with an independent, small render through the diagonal on page 5.
        const render = async (top: number, rows: number, pixelRuns = false) => {
            const outputPath = join(scratchDir, `viewer-${width}-${rows}.rgba`);
            try {
                const { report } = await runDesktopEngine(
                    {
                        kind: 'pdf-operation',
                        options: {
                            operation: 'renderPageTile',
                            pages: [5],
                            payload: {
                                width,
                                height: rows,
                                ...(pixelRuns ? { pixelRuns } : {}),
                                matrix: [4, 0, 0, -4, width / 2 - 600, height / 2 + 600 - top],
                                opaque: true,
                                slice: { intent: 'none' },
                            },
                        },
                    },
                    [geometryPdfPath],
                    { outputPath },
                );
                const pixels = await readFile(outputPath);
                if (pixelRuns) {
                    expect(report.data).toBe('rgba-rle');
                    expect(pixels.byteLength).toBeLessThan(width * rows * 4);
                    const decoded = decodePdfPageTile({ pixels, encoding: 'rgba-rle' }, width * rows);
                    return Buffer.from(decoded.buffer);
                }
                expect(pixels.byteLength).toBe(width * rows * 4);
                return pixels;
            } finally {
                await rm(outputPath, { force: true });
            }
        };
        const whole = await render(0, height);
        // The transfer crosses the same strip boundary and must preserve
        // every pixel, including the diagonal's antialiased edge.
        expect(whole.equals(await render(0, height, true))).toBe(true);
        const top = height / 2 - 16;
        const strip = await render(top, 32);
        const offset = top * width * 4;
        expect(whole.subarray(offset, offset + strip.length).equals(strip)).toBe(true);
    }, TEST_TIMEOUT_MS);

    it(
        'matches independent pdftoppm dimensions and visual fidelity on optimize fixtures (P6 RGB and P5 grayscale)',
        async () => {
            const typesetPhotoPath = join(REPO_ROOT, 'tests', 'fixtures', 'optimize-typeset-photo.pdf');
            const searchableCcittPath = join(REPO_ROOT, 'tests', 'fixtures', 'optimize-searchable-ccitt.pdf');

            const hostP6Bytes = await renderPageToPnm(typesetPhotoPath, scratchDir, {
                page: 1,
                box: { xPoints: 0, yPoints: 0, widthPoints: 612, heightPoints: 792 },
                rotation: 0,
                userUnit: 1,
                dpi: 150,
                intent: 'none',
                channels: 3,
            });
            const hostP5Bytes = await renderPageToPnm(typesetPhotoPath, scratchDir, {
                page: 1,
                box: { xPoints: 0, yPoints: 0, widthPoints: 612, heightPoints: 792 },
                rotation: 0,
                userUnit: 1,
                dpi: 150,
                intent: 'none',
                channels: 1,
            });
            const hostCcittP5Bytes = await renderPageToPnm(searchableCcittPath, scratchDir, {
                page: 1,
                box: { xPoints: 0, yPoints: 0, widthPoints: 432, heightPoints: 576 },
                rotation: 0,
                userUnit: 1,
                dpi: 150,
                intent: 'none',
                channels: 1,
            });

            const parsedP6 = parseNetpbm(hostP6Bytes);
            const parsedP5 = parseNetpbm(hostP5Bytes);
            const parsedCcitt = parseNetpbm(hostCcittP5Bytes);
            expect(parsedP6.header).toMatchObject({ width: 1275, height: 1650, channels: 3, format: 'P6' });
            expect(parsedP5.header).toMatchObject({ width: 1275, height: 1650, channels: 1, format: 'P5' });
            expect(parsedCcitt.header).toMatchObject({ width: 900, height: 1200, channels: 1, format: 'P5' });

            // Independent Poppler oracle comparison (never invoked by product code).
            const pdftoppm = resolveExternalPdfOracle('pdftoppm');
            const popplerTypesetPrefix = join(workRoot, 'poppler-typeset');
            execFileSync(pdftoppm, ['-r', '150', '-hide-annotations', '-f', '1', '-l', '1', typesetPhotoPath, popplerTypesetPrefix]);
            const popplerTypesetBytes = await readFile(`${popplerTypesetPrefix}-1.ppm`);
            expect(computeImageMae(hostP6Bytes, popplerTypesetBytes)).toBeLessThan(4);

            const popplerCcittPrefix = join(workRoot, 'poppler-ccitt');
            execFileSync(pdftoppm, [
                '-r',
                '150',
                '-gray',
                '-hide-annotations',
                '-f',
                '1',
                '-l',
                '1',
                searchableCcittPath,
                popplerCcittPrefix,
            ]);
            const popplerCcittBytes = await readFile(`${popplerCcittPrefix}-1.pgm`);
            expect(computeImageMae(hostCcittP5Bytes, popplerCcittBytes)).toBeLessThan(12);

            // Verify P5 grayscale matches exact BT.601 conversion of P6 RGB bytes.
            for (const [x, y] of [
                [100, 100],
                [640, 820],
                [1100, 1400],
            ] as const) {
                const rgbSample = parsedP6.sample(x, y);
                const expectedLuma = (77 * rgbSample.r + 150 * rgbSample.g + 29 * rgbSample.b + 128) >> 8;
                expect(parsedP5.sample(x, y).r).toBe(expectedLuma);
            }

            // Observable engine child isolation: runs in an out-of-process evb-engine PID with zero leaked scratch.
            expect(state.spawnedEngines.length).toBeGreaterThanOrEqual(1);
            expect(state.spawnedEngines.every((entry) => entry.pid !== process.pid)).toBe(true);
            expect(await listEngineScratchEntries(state.appTempRoot)).toEqual([]);
        },
        TEST_TIMEOUT_MS,
    );

    it(
        'renders offset CropBox, integer and real /Rotate, inherited /Rotate 0.0, /UserUnit, fractional DPI ROI, multi-tile seams, and annotation intents accurately',
        async () => {
            // 1. Probe geometry via runDesktopEngine (pages 1..4 + inherited real 0.0).
            const [g1, g2, g3, g4, gInherited] = await Promise.all([
                probePageGeometry(geometryPdfPath, 1),
                probePageGeometry(geometryPdfPath, 2),
                probePageGeometry(geometryPdfPath, 3),
                probePageGeometry(geometryPdfPath, 4),
                probePageGeometry(inheritedRealZeroPdfPath, 1),
            ]);
            expect(g1).toMatchObject({
                mediaBox: { x: -40, y: -30, width: 300, height: 200 },
                cropBox: { x: 10, y: 20, width: 200, height: 100 },
                rotation: 0,
                userUnit: 1,
            });
            expect(g2).toMatchObject({ rotation: 90, userUnit: 1 });
            expect(g3).toMatchObject({ rotation: 90, userUnit: 1 });
            expect(g4).toMatchObject({
                mediaBox: { x: 0, y: 0, width: 100, height: 80 },
                rotation: 0,
                userUnit: 2.5,
            });
            expect(gInherited).toMatchObject({ rotation: 0, userUnit: 1 });

            const pdftoppm = resolveExternalPdfOracle('pdftoppm');

            // 2. Page 1: Negative MediaBox + inset CropBox (200x100 @ 72 DPI).
            const p1Bytes = await renderPageToPnm(geometryPdfPath, scratchDir, {
                page: 1,
                box: { xPoints: 10, yPoints: 20, widthPoints: 200, heightPoints: 100 },
                rotation: 0,
                userUnit: 1,
                dpi: 72,
                intent: 'none',
                channels: 3,
            });
            const p1 = parseNetpbm(p1Bytes);
            expect(p1.header).toMatchObject({ width: 200, height: 100, format: 'P6' });
            expectDominantColor(p1.sample(20, 20), 'red');
            expectDominantColor(p1.sample(180, 80), 'blue');
            const popplerP1Prefix = join(workRoot, 'poppler-geom-p1');
            execFileSync(pdftoppm, ['-cropbox', '-r', '72', '-hide-annotations', '-f', '1', '-l', '1', geometryPdfPath, popplerP1Prefix]);
            expect(computeImageMae(p1Bytes, await readFile(`${popplerP1Prefix}-1.ppm`))).toBeLessThan(4);

            // 3. Page 2 (integer Rotate 90) & Page 3 (Real Rotate 90.0): both 100x200 upright and byte-identical.
            const p2Bytes = await renderPageToPnm(geometryPdfPath, scratchDir, {
                page: 2,
                box: { xPoints: 0, yPoints: 0, widthPoints: 200, heightPoints: 100 },
                rotation: 90,
                userUnit: 1,
                dpi: 72,
                intent: 'none',
                channels: 3,
            });
            const p3Bytes = await renderPageToPnm(geometryPdfPath, scratchDir, {
                page: 3,
                box: { xPoints: 0, yPoints: 0, widthPoints: 200, heightPoints: 100 },
                rotation: 90,
                userUnit: 1,
                dpi: 72,
                intent: 'none',
                channels: 3,
            });
            const p2 = parseNetpbm(p2Bytes);
            expect(p2.header).toMatchObject({ width: 100, height: 200, format: 'P6' });
            expectDominantColor(p2.sample(20, 20), 'red');
            expectDominantColor(p2.sample(80, 180), 'blue');
            expect(Buffer.compare(p3Bytes, p2Bytes)).toBe(0);
            const popplerP2Prefix = join(workRoot, 'poppler-geom-p2');
            execFileSync(pdftoppm, ['-r', '72', '-hide-annotations', '-f', '2', '-l', '2', geometryPdfPath, popplerP2Prefix]);
            expect(computeImageMae(p2Bytes, await readFile(`${popplerP2Prefix}-2.ppm`))).toBeLessThan(4);

            // 4. Page 4: /UserUnit 2.5 (100x80 user units = 250x200 physical @ 72 DPI).
            const p4Bytes = await renderPageToPnm(geometryPdfPath, scratchDir, {
                page: 4,
                box: { xPoints: 0, yPoints: 0, widthPoints: 100, heightPoints: 80 },
                rotation: 0,
                userUnit: 2.5,
                dpi: 72,
                intent: 'none',
                channels: 3,
            });
            const p4 = parseNetpbm(p4Bytes);
            expect(p4.header).toMatchObject({ width: 250, height: 200, format: 'P6' });
            expectDominantColor(p4.sample(35, 35), 'green');
            expectDominantColor(p4.sample(215, 165), 'blue');
            const popplerP4Prefix = join(workRoot, 'poppler-geom-p4');
            execFileSync(pdftoppm, ['-r', String(72 * 2.5), '-hide-annotations', '-f', '4', '-l', '4', geometryPdfPath, popplerP4Prefix]);
            expect(computeImageMae(p4Bytes, await readFile(`${popplerP4Prefix}-4.ppm`))).toBeLessThan(4);

            // 5. Inherited /Rotate 90 overridden by leaf Real /Rotate 0.0 -> 200x100 landscape.
            // Note: Poppler ignores Real /Rotate 0.0 and wrongly falls back to inherited 90, so assert upright pixels directly.
            const inheritedBytes = await renderPageToPnm(inheritedRealZeroPdfPath, scratchDir, {
                page: 1,
                box: { xPoints: 0, yPoints: 0, widthPoints: 200, heightPoints: 100 },
                rotation: 0,
                userUnit: 1,
                dpi: 72,
                intent: 'none',
                channels: 3,
            });
            const inherited = parseNetpbm(inheritedBytes);
            expect(inherited.header).toMatchObject({ width: 200, height: 100, format: 'P6' });
            expectDominantColor(inherited.sample(20, 20), 'red');
            expectDominantColor(inherited.sample(180, 80), 'blue');

            // 6. Fractional DPI 137.5 full page vs detail ROI (x=15, y=10, w=80, h=60).
            const fracFullBytes = await renderPageToPnm(geometryPdfPath, scratchDir, {
                page: 1,
                box: { xPoints: 10, yPoints: 20, widthPoints: 200, heightPoints: 100 },
                rotation: 0,
                userUnit: 1,
                dpi: 137.5,
                intent: 'none',
                channels: 3,
            });
            const fracRoiBytes = await renderPageToPnm(geometryPdfPath, scratchDir, {
                page: 1,
                box: { xPoints: 10, yPoints: 20, widthPoints: 200, heightPoints: 100 },
                rotation: 0,
                userUnit: 1,
                dpi: 137.5,
                region: { x: 15, y: 10, width: 80, height: 60 },
                intent: 'none',
                channels: 3,
            });
            const fracFull = parseNetpbm(fracFullBytes);
            const fracRoi = parseNetpbm(fracRoiBytes);
            expect(fracFull.header).toMatchObject({ width: 382, height: 191, format: 'P6' });
            expect(fracRoi.header).toMatchObject({ width: 80, height: 60, format: 'P6' });
            let roiDiffSum = 0;
            for (let y = 0; y < 60; y += 1) {
                for (let x = 0; x < 80; x += 1) {
                    const fullPx = fracFull.sample(15 + x, 10 + y);
                    const roiPx = fracRoi.sample(x, y);
                    roiDiffSum += Math.abs(fullPx.r - roiPx.r) + Math.abs(fullPx.g - roiPx.g) + Math.abs(fullPx.b - roiPx.b);
                }
            }
            expect(roiDiffSum / (80 * 60 * 3)).toBeLessThan(1);

            // 7. Page 5 cross-tile seams: single tile (300x300) vs multi-tile stitched at 128px.
            const singleTileBytes = await renderPageToPnm(geometryPdfPath, scratchDir, {
                page: 5,
                box: { xPoints: 0, yPoints: 0, widthPoints: 300, heightPoints: 300 },
                rotation: 0,
                userUnit: 1,
                dpi: 72,
                intent: 'none',
                channels: 3,
                maxTilePx: 1024,
            });
            const multiTileBytes = await renderPageToPnm(geometryPdfPath, scratchDir, {
                page: 5,
                box: { xPoints: 0, yPoints: 0, widthPoints: 300, heightPoints: 300 },
                rotation: 0,
                userUnit: 1,
                dpi: 72,
                intent: 'none',
                channels: 3,
                maxTilePx: 128,
            });
            expect(computeImageMae(multiTileBytes, singleTileBytes)).toBeLessThan(1);

            // 8. Page 6 annotations: none vs display vs print.
            const [annotNoneBytes, annotDisplayBytes, annotPrintBytes] = await Promise.all([
                renderPageToPnm(geometryPdfPath, scratchDir, {
                    page: 6,
                    box: { xPoints: 0, yPoints: 0, widthPoints: 200, heightPoints: 200 },
                    rotation: 0,
                    userUnit: 1,
                    dpi: 72,
                    intent: 'none',
                    channels: 3,
                }),
                renderPageToPnm(geometryPdfPath, scratchDir, {
                    page: 6,
                    box: { xPoints: 0, yPoints: 0, widthPoints: 200, heightPoints: 200 },
                    rotation: 0,
                    userUnit: 1,
                    dpi: 72,
                    intent: 'display',
                    channels: 3,
                }),
                renderPageToPnm(geometryPdfPath, scratchDir, {
                    page: 6,
                    box: { xPoints: 0, yPoints: 0, widthPoints: 200, heightPoints: 200 },
                    rotation: 0,
                    userUnit: 1,
                    dpi: 72,
                    intent: 'print',
                    channels: 3,
                }),
            ]);
            const annotNone = parseNetpbm(annotNoneBytes);
            const annotDisplay = parseNetpbm(annotDisplayBytes);
            const annotPrint = parseNetpbm(annotPrintBytes);
            // Green printable stamp (/F 4) at top-left (x=40, y=40), Red display-only stamp (/F 0) at bottom-right (x=160, y=160).
            expectDominantColor(annotNone.sample(40, 40), 'neutral');
            expectDominantColor(annotNone.sample(160, 160), 'neutral');
            expectDominantColor(annotDisplay.sample(40, 40), 'green');
            expectDominantColor(annotDisplay.sample(160, 160), 'red');
            expectDominantColor(annotPrint.sample(40, 40), 'green');
            expectDominantColor(annotPrint.sample(160, 160), 'neutral');
        },
        TEST_TIMEOUT_MS,
    );

    it(
        'renders real pdf-raster fixtures (policy.pdf OCG/annotations, crop.pdf & signed-crop.pdf MediaBox/ROI untouched, and 2.5 MiB large-range.pdf)',
        async () => {
            // 1. policy.pdf: OCG + annotation intent matrix on desktop runDesktopEngine.
            const policyPath = join(RASTER_FIXTURES_DIR, 'policy.pdf');
            const policyGeom = await probePageGeometry(policyPath, 1);
            const policyBox: IPdfBoxSpec = {
                xPoints: policyGeom.mediaBox.x,
                yPoints: policyGeom.mediaBox.y,
                widthPoints: policyGeom.mediaBox.width,
                heightPoints: policyGeom.mediaBox.height,
            };
            const policyDisplay = await renderPageToPnm(policyPath, scratchDir, {
                page: 1,
                box: policyBox,
                rotation: policyGeom.rotation,
                userUnit: policyGeom.userUnit,
                dpi: 180,
                intent: 'display',
                layerPolicy: 'intent-usage',
                channels: 3,
            });
            const policyPrint = await renderPageToPnm(policyPath, scratchDir, {
                page: 1,
                box: policyBox,
                rotation: policyGeom.rotation,
                userUnit: policyGeom.userUnit,
                dpi: 180,
                intent: 'print',
                layerPolicy: 'intent-usage',
                channels: 3,
            });
            const policyDisplayNoAnnots = await renderPageToPnm(policyPath, scratchDir, {
                page: 1,
                box: policyBox,
                rotation: policyGeom.rotation,
                userUnit: policyGeom.userUnit,
                dpi: 180,
                intent: 'none',
                layerPolicy: 'intent-usage',
                layerIntent: 'display',
                channels: 3,
            });
            const policyPrintNoAnnots = await renderPageToPnm(policyPath, scratchDir, {
                page: 1,
                box: policyBox,
                rotation: policyGeom.rotation,
                userUnit: policyGeom.userUnit,
                dpi: 180,
                intent: 'none',
                layerPolicy: 'intent-usage',
                layerIntent: 'print',
                channels: 3,
            });
            const policyPdfDefault = await renderPageToPnm(policyPath, scratchDir, {
                page: 1,
                box: policyBox,
                rotation: policyGeom.rotation,
                userUnit: policyGeom.userUnit,
                dpi: 180,
                intent: 'none',
                layerPolicy: 'pdf-default',
                channels: 3,
            });
            const parsedDisplay = parseNetpbm(policyDisplay);
            expect(parsedDisplay.header).toMatchObject({ width: 250, height: 100, format: 'P6' });
            // Display intent: Print-only OCG hidden (white), display-only annot red, printable annot red, NoView+Print hidden (white).
            expectDominantColor(parsedDisplay.sample(24, 75), 'neutral');
            expectDominantColor(parsedDisplay.sample(75, 75), 'red');
            expectDominantColor(parsedDisplay.sample(135, 75), 'red');
            expectDominantColor(parsedDisplay.sample(198, 75), 'neutral');

            const parsedPrint = parseNetpbm(policyPrint);
            expect(parsedPrint.header).toMatchObject({ width: 250, height: 100, format: 'P6' });
            // Print intent: Print-only OCG blue (x=24), display-only annot white (x=75), printable red (x=135), NoView+Print red (x=198).
            expectDominantColor(parsedPrint.sample(24, 75), 'blue');
            expectDominantColor(parsedPrint.sample(75, 75), 'neutral');
            expectDominantColor(parsedPrint.sample(135, 75), 'red');
            expectDominantColor(parsedPrint.sample(198, 75), 'red');
            // Distinct visual hashes across intent, annotation, and OCG policy modes.
            expect(sha256Bytes(policyDisplay)).not.toBe(sha256Bytes(policyPrint));
            expect(sha256Bytes(policyDisplay)).not.toBe(sha256Bytes(policyDisplayNoAnnots));
            expect(sha256Bytes(policyPrint)).not.toBe(sha256Bytes(policyPrintNoAnnots));
            expect(sha256Bytes(policyPrintNoAnnots)).not.toBe(sha256Bytes(policyDisplayNoAnnots));
            expect(parseNetpbm(policyPdfDefault).header).toMatchObject({ width: 250, height: 100, format: 'P6' });

            // 2. crop.pdf & signed-crop.pdf: direct MediaBox + ROI rendering via box='media' without mutating originals.
            const cropPath = join(RASTER_FIXTURES_DIR, 'crop.pdf');
            const signedCropPath = join(RASTER_FIXTURES_DIR, 'signed-crop.pdf');
            const cropShaBefore = sha256Bytes(await readFile(cropPath));
            const signedBefore = await readFile(signedCropPath);

            const cropViewBytes = await renderPageToPnm(cropPath, scratchDir, {
                page: 1,
                box: { xPoints: 16, yPoints: 10, widthPoints: 64, heightPoints: 60 },
                rotation: 0,
                userUnit: 1,
                dpi: 72,
                intent: 'none',
                boxMode: 'view',
                channels: 3,
            });
            const cropMediaBytes = await renderPageToPnm(cropPath, scratchDir, {
                page: 1,
                box: { xPoints: 0, yPoints: 0, widthPoints: 96, heightPoints: 80 },
                rotation: 0,
                userUnit: 1,
                dpi: 72,
                intent: 'none',
                boxMode: 'media',
                channels: 3,
            });
            const cropRoiBytes = await renderPageToPnm(cropPath, scratchDir, {
                page: 1,
                box: { xPoints: 0, yPoints: 0, widthPoints: 96, heightPoints: 80 },
                rotation: 0,
                userUnit: 1,
                dpi: 72,
                region: { x: 2, y: 4, width: 30, height: 40 },
                intent: 'none',
                boxMode: 'media',
                channels: 3,
            });
            const parsedCropView = parseNetpbm(cropViewBytes);
            const parsedCropMedia = parseNetpbm(cropMediaBytes);
            const parsedCropRoi = parseNetpbm(cropRoiBytes);
            expect(parsedCropView.header).toMatchObject({ width: 64, height: 60, format: 'P6' });
            expect(parsedCropMedia.header).toMatchObject({ width: 96, height: 80, format: 'P6' });
            expect(parsedCropRoi.header).toMatchObject({ width: 30, height: 40, format: 'P6' });
            // ROI pixels must match the exact (2, 4, 30, 40) sub-rectangle of the full MediaBox render.
            for (const [rx, ry] of [
                [0, 0],
                [15, 20],
                [29, 39],
            ] as const) {
                expect(parsedCropRoi.sample(rx, ry)).toEqual(parsedCropMedia.sample(2 + rx, 4 + ry));
            }
            // Verify box='media' matches rendering a removeCropFile copy while leaving originals byte-identical.
            const uncroppedCopyPath = join(scratchDir, 'crop-removed.pdf');
            await runDesktopEngine(
                { kind: 'pdf-operation', options: { operation: 'removeCropFile', pages: [1] } },
                [cropPath],
                { outputPath: uncroppedCopyPath },
            );
            const uncroppedBytes = await renderPageToPnm(uncroppedCopyPath, scratchDir, {
                page: 1,
                box: { xPoints: 0, yPoints: 0, widthPoints: 96, heightPoints: 80 },
                rotation: 0,
                userUnit: 1,
                dpi: 72,
                intent: 'none',
                channels: 3,
            });
            expect(Buffer.compare(cropMediaBytes, uncroppedBytes)).toBe(0);
            expect(sha256Bytes(await readFile(cropPath))).toBe(cropShaBefore);

            const signedMediaBytes = await renderPageToPnm(signedCropPath, scratchDir, {
                page: 1,
                box: { xPoints: 0, yPoints: 0, widthPoints: 96, heightPoints: 80 },
                rotation: 0,
                userUnit: 1,
                dpi: 72,
                intent: 'none',
                boxMode: 'media',
                channels: 3,
            });
            expect(parseNetpbm(signedMediaBytes).header).toMatchObject({ width: 96, height: 80, format: 'P6' });
            expect(Buffer.compare(await readFile(signedCropPath), signedBefore)).toBe(0);

            // 3. Real JPX + luminosity soft-mask fixture (complex49.pdf): probe geometry and render a bounded tile cleanly.
            const complex49Path = join(RASTER_FIXTURES_DIR, 'complex49.pdf');
            const complex49Geom = await probePageGeometry(complex49Path, 1);
            expect(complex49Geom.mediaBox.width).toBe(7000);
            expect(complex49Geom.mediaBox.height).toBe(7000);
            const complex49Tile = await renderPageToPnm(complex49Path, scratchDir, {
                page: 1,
                box: { xPoints: 0, yPoints: 0, widthPoints: 7000, heightPoints: 7000 },
                rotation: 0,
                userUnit: 1,
                dpi: 72,
                region: { x: 0, y: 0, width: 256, height: 256 },
                intent: 'none',
                channels: 3,
            });
            expect(parseNetpbm(complex49Tile).header).toMatchObject({ width: 256, height: 256, format: 'P6' });

            // 4. Large range-backed PDF (2.5 MiB unreferenced padding stream) renders page 1 cleanly.
            const largeRangeBytes = await renderPageToPnm(largeRangePdfPath, scratchDir, {
                page: 1,
                box: { xPoints: 0, yPoints: 0, widthPoints: 200, heightPoints: 100 },
                rotation: 0,
                userUnit: 1,
                dpi: 72,
                intent: 'none',
                channels: 3,
            });
            const parsedLarge = parseNetpbm(largeRangeBytes);
            expect(parsedLarge.header).toMatchObject({ width: 200, height: 100, format: 'P6' });
            expectDominantColor(parsedLarge.sample(30, 65), 'red');
        },
        TEST_TIMEOUT_MS,
    );

    it(
        'refuses oversized raster requests cleanly, serves fresh pixels across atomic source replacement, and enforces cancellation and OS child teardown',
        async () => {
            // 1. Oversized raster fixtures (large.pdf 7000x7000 & thin.pdf 40001x8) are refused cleanly with too-large.
            const largeFixturePath = join(RASTER_FIXTURES_DIR, 'large.pdf');
            const thinFixturePath = join(RASTER_FIXTURES_DIR, 'thin.pdf');
            const largeOut = join(scratchDir, 'large-print.jpg');
            const thinOut = join(scratchDir, 'thin-print.jpg');
            await expect(
                runDesktopEngine(
                    { kind: 'image-export', options: { source: 'pdf', format: 'jpeg', pageNumbers: [1], desktop: true, print: true } },
                    [largeFixturePath],
                    { outputPath: largeOut },
                ),
            ).rejects.toMatchObject({ code: 'too-large' });
            await expect(
                runDesktopEngine(
                    { kind: 'image-export', options: { source: 'pdf', format: 'jpeg', pageNumbers: [1], desktop: true, print: true } },
                    [thinFixturePath],
                    { outputPath: thinOut },
                ),
            ).rejects.toMatchObject({ code: 'too-large' });
            expect(existsSync(largeOut)).toBe(false);
            expect(existsSync(thinOut)).toBe(false);
            expect(await listEngineScratchEntries(state.appTempRoot)).toEqual([]);

            // 2. Atomic source replacement at the same path never returns stale pixels.
            const swapDir = await mkdtemp(join(scratchDir, 'swap-'));
            const mutablePath = join(swapDir, 'source.pdf');
            const replacementPath = join(swapDir, 'replacement.pdf');
            await buildSolidColorPdf(mutablePath, [0.9, 0.08, 0.08]);
            await buildSolidColorPdf(replacementPath, [0.08, 0.14, 0.9]);
            const beforeSwap = parseNetpbm(
                await renderPageToPnm(mutablePath, scratchDir, {
                    page: 1,
                    box: { xPoints: 0, yPoints: 0, widthPoints: 200, heightPoints: 100 },
                    rotation: 0,
                    userUnit: 1,
                    dpi: 72,
                    intent: 'none',
                    channels: 3,
                }),
            );
            expectDominantColor(beforeSwap.sample(100, 50), 'red');
            await rename(replacementPath, mutablePath);
            const afterSwap = parseNetpbm(
                await renderPageToPnm(mutablePath, scratchDir, {
                    page: 1,
                    box: { xPoints: 0, yPoints: 0, widthPoints: 200, heightPoints: 100 },
                    rotation: 0,
                    userUnit: 1,
                    dpi: 72,
                    intent: 'none',
                    channels: 3,
                }),
            );
            expectDominantColor(afterSwap.sample(100, 50), 'blue');
            await rm(swapDir, { recursive: true, force: true });

            // 3. One-shot 'run' job (image-export) exits its OS child immediately after resolving with zero leaked scratch.
            const oneShotStartIndex = state.spawnedEngines.length;
            const oneShotOut = join(scratchDir, 'one-shot.png');
            const oneShotRes = await runDesktopEngine(
                { kind: 'image-export', options: { source: 'pdf', format: 'png', pageNumbers: [1], desktop: true, print: true } },
                [geometryPdfPath],
                { outputPath: oneShotOut },
            );
            expect(oneShotRes.output).toBe(oneShotOut);
            expect(existsSync(oneShotOut)).toBe(true);
            const oneShotEngines = state.spawnedEngines.slice(oneShotStartIndex);
            expect(oneShotEngines).toHaveLength(1);
            await assertEnginesExited(oneShotEngines);
            expect(await listEngineScratchEntries(state.appTempRoot)).toEqual([]);

            // 4. Pre-aborted AbortSignal rejects immediately without spawning a child or writing output.
            const preAbortStartIndex = state.spawnedEngines.length;
            const preAborted = new AbortController();
            preAborted.abort(new DOMException('Pre-aborted raster request', 'AbortError'));
            const preAbortOut = join(scratchDir, 'pre-abort.png');
            await expect(
                runDesktopEngine(
                    { kind: 'image-export', options: { source: 'pdf', format: 'png', pageNumbers: [1], desktop: true, print: true } },
                    [geometryPdfPath],
                    { outputPath: preAbortOut, signal: preAborted.signal },
                ),
            ).rejects.toMatchObject({ name: 'AbortError' });
            expect(state.spawnedEngines.slice(preAbortStartIndex)).toHaveLength(0);
            expect(existsSync(preAbortOut)).toBe(false);
            expect(await listEngineScratchEntries(state.appTempRoot)).toEqual([]);

            // 5. Mid-flight AbortSignal cancellation during multi-page image-export via onProgress proves OS child exit & cleanup.
            const cancelExportStartIndex = state.spawnedEngines.length;
            const exportAbort = new AbortController();
            let cancelTriggered = false;
            let observedCompleted = 0;
            let observedTotal = 0;
            const cancelExportOut = join(scratchDir, 'cancel-export.jpg');
            await expect(
                runDesktopEngine(
                    { kind: 'image-export', options: { source: 'pdf', format: 'jpeg', desktop: true, print: true } },
                    [multiPageCancelPdfPath],
                    {
                        outputPath: cancelExportOut,
                        signal: exportAbort.signal,
                        onProgress: (completed, total) => {
                            observedCompleted = Math.max(observedCompleted, completed);
                            observedTotal = Math.max(observedTotal, total);
                            if (completed >= 1 && !cancelTriggered) {
                                cancelTriggered = true;
                                exportAbort.abort(new DOMException('Canceled raster export mid-stream', 'AbortError'));
                            }
                        },
                    },
                ),
            ).rejects.toMatchObject({ name: 'AbortError' });
            expect(cancelTriggered).toBe(true);
            expect(observedCompleted).toBeGreaterThanOrEqual(1);
            expect(observedTotal).toBe(8);
            expect(existsSync(cancelExportOut)).toBe(false);
            const cancelExportEngines = state.spawnedEngines.slice(cancelExportStartIndex);
            expect(cancelExportEngines).toHaveLength(1);
            await assertEnginesExited(cancelExportEngines);
            expect(await listEngineScratchEntries(state.appTempRoot)).toEqual([]);

            // 6. Mid-flight AbortSignal cancellation during cold renderPageTile terminates OS child & engine recovers cleanly.
            await shutdownDesktopEngine();
            await assertEnginesExited(state.spawnedEngines);
            const cancelTileStartIndex = state.spawnedEngines.length;
            const tileAbort = new AbortController();
            const cancelTileOut = join(scratchDir, 'cancel-tile.rgba');
            const typesetCopy = join(scratchDir, 'typeset-copy.pdf');
            await copyFile(join(REPO_ROOT, 'tests', 'fixtures', 'optimize-typeset-photo.pdf'), typesetCopy);
            state.onEngineSpawned = () => {
                state.onEngineSpawned = null;
                queueMicrotask(() => {
                    tileAbort.abort(new DOMException('Canceled tile render after spawn', 'AbortError'));
                });
            };
            try {
                await expect(
                    runDesktopEngine(
                        {
                            kind: 'pdf-operation',
                            options: {
                                operation: 'renderPageTile',
                                pages: [1],
                                payload: {
                                    width: 1275,
                                    height: 1650,
                                    opaque: true,
                                    matrix: createPdfPageViewport({ viewBox: [0, 0, 612, 792], userUnit: 1, scale: 150 / 72, rotation: 0 })
                                        .transform,
                                    slice: { intent: 'none' },
                                },
                            },
                        },
                        [typesetCopy],
                        { outputPath: cancelTileOut, signal: tileAbort.signal },
                    ),
                ).rejects.toMatchObject({ name: 'AbortError' });
            } finally {
                state.onEngineSpawned = null;
            }
            expect(existsSync(cancelTileOut)).toBe(false);
            const cancelTileEngines = state.spawnedEngines.slice(cancelTileStartIndex);
            expect(cancelTileEngines).toHaveLength(1);
            await assertEnginesExited(cancelTileEngines);
            expect(await listEngineScratchEntries(state.appTempRoot)).toEqual([]);

            // Engine immediately recovers for subsequent raster operations.
            const recovered = parseNetpbm(
                await renderPageToPnm(geometryPdfPath, scratchDir, {
                    page: 1,
                    box: { xPoints: 10, yPoints: 20, widthPoints: 200, heightPoints: 100 },
                    rotation: 0,
                    userUnit: 1,
                    dpi: 72,
                    intent: 'none',
                    channels: 3,
                }),
            );
            expectDominantColor(recovered.sample(20, 20), 'red');

            // 7. Full shutdown terminates every warm and one-shot OS child cleanly with zero leaked scratch.
            await shutdownDesktopEngine();
            await assertEnginesExited(state.spawnedEngines);
            expect(await listEngineScratchEntries(state.appTempRoot)).toEqual([]);
        },
        TEST_TIMEOUT_MS,
    );
});
