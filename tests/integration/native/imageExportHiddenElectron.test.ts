import {execFileSync, spawnSync} from 'node:child_process';
import {existsSync, readFileSync} from 'node:fs';
import {mkdir, mkdtemp, readFile, rm, writeFile} from 'node:fs/promises';
import {join} from 'node:path';
import {createCanvas} from '@napi-rs/canvas';
import esbuild from 'esbuild';
import {readDesktopWasmPins} from '@scripts/desktopWasmManifest.mjs';
import {copyBuiltImageCombineWorkers} from '@tests/helpers/stageImageCombineWorkers';
import {decode as decodePng} from 'fast-png';
import {PDFDocument, PDFName, PDFNumber, rgb} from 'pdf-lib';
import UTIF from 'utif';
import {afterAll, beforeAll, describe, expect, it} from 'vitest';
import {parsePnmHeader} from '@ocr-core/ppmRaster';
import {readJpegJfifDensity} from '@pdf-core/addJpegJfifDensity';
import {readTiffResolutionDpi} from '@pdf-core/tiffEncoding';
import {readImageDpi} from '@electron/image/imageDpi';
import {resolveNativePageOpsPath} from '@electron/features/page-ops/public/nativePageOpsPath';
import {tryResolvePdfImageCombineHostWasmPath} from '@node-runtime/pdfImageCombineHostWasmRunner';
import {resolveExternalPdfOracle} from '@tests/helpers/externalPdfOracle';
import {
    buildElectronExecutablePath,
    prepareAutomationAppEntry,
    prepareSharedMacOSHiddenAppBundle,
    sanitizeElectronLaunchEnv,
} from '@scripts/electron-run/electronRunLaunchConfig';

const REPO_ROOT = join(import.meta.dirname, '..', '..', '..');
const RASTER_FIXTURES_DIR = join(REPO_ROOT, 'tests', 'fixtures', 'pdf-raster');

const OCG_FIXTURE_NAMES = [
    'ON-ON-ON.pdf',
    'ON-ON-OFF.pdf',
    'ON-OFF-ON.pdf',
    'ON-OFF-OFF.pdf',
    'OFF-ON-ON.pdf',
    'OFF-ON-OFF.pdf',
    'OFF-OFF-ON.pdf',
    'OFF-OFF-OFF.pdf',
    'ocg-base-on-off-array.pdf',
    'ocg-nested-ocmd-ve.pdf',
    'ocg-on-off-arrays.pdf',
    'ocg-radio-group.pdf',
] as const;

type THarnessMode =
    | 'ocg-matrix-a'
    | 'ocg-matrix-b'
    | 'ocg-extra-policy'
    | 'crop-geometry-png'
    | 'crop-geometry-formats'
    | 'density-codecs'
    | 'ipc-dialog'
    | 'resilience-core'
    | 'resilience-tiff-split'
    | 'k1-aborts';

interface IHarnessInput {
    mode: THarnessMode;
    outputDir: string;
    ocgFixtures: Array<{name: string; path: string}>;
    policyFixturePath: string;
    cropFixturePath: string;
    geometryFixturePath: string;
    inheritedRealZeroFixturePath: string;
    userUnitScanFixturePath: string;
    jpegParityFixturePath: string;
    multiPageFixturePath: string;
    splitTiffFixturePath: string;
    opfsMultiTileFixturePath: string;
}

interface IHarnessOutput {
    ok: boolean;
    mode: THarnessMode;
    pdftoppmInvocations: number;
    nativeToolCommands: string[];
    finalBrokerActive: number;
    finalBrokerQueued: number;
    allRasterRenderersExited: boolean;
    ocgOutputs?: Record<string, string>;
    policyOutput?: string;
    cropOutput?: string;
    geometryOutputs?: {
        png: string[];
        jpeg: string[];
        tiff: string[];
        multiTiff: string[];
    };
    inheritedRealZeroOutput?: string;
    userUnitOutputs?: {
        png: string;
        jpeg: string;
        tiff: string;
        multiTiff: string;
    };
    jpegParityOutput?: string;
    repeatedSelectionOutputs?: string[];
    suffixCollision?: {
        existingBefore: string;
        existingAfter: string;
        exportedPaths: string[];
    };
    rollbackResult?: {
        rejected: boolean;
        originalRestored: boolean;
        brokerActiveAfter: number;
    };
    secondWindowFailure?: {
        rejected: boolean;
        publishedFilesCount: number;
        brokerActiveAfter: number;
    };
    shortWriteResult?: {
        rejected: boolean;
        targetExists: boolean;
        brokerActiveAfter: number;
    };
    splitTiffOutputs?: string[];
    k1Aborts?: {
        openRendererLaunched: boolean;
        openAborted: boolean;
        openBrokerActive: number;
        renderTileDispatched: boolean;
        renderAborted: boolean;
        renderBrokerActive: number;
        opfsActivityConfirmed: boolean;
        opfsSpoolBytesObserved: number;
        opfsDownloadStarted: boolean;
        opfsAborted: boolean;
        opfsBrokerActive: number;
        opfsBrokerQueued: number;
        opfsJobDirRemoved: boolean;
        opfsScratchLeaks: number;
        opfsTargetExists: boolean;
        downloadStarted: boolean;
        downloadAborted: boolean;
        downloadBrokerActive: number;
        encodeWorkerLive: boolean;
        encodeAborted: boolean;
        encodeBrokerActive: number;
        publishReplacedBeforeAbort: boolean;
        publishAborted: boolean;
        publishBrokerActive: number;
        publishOriginalRestored: boolean;
        secondWindowPromotedBeforeAbort: number;
        secondWindowPublishAborted: boolean;
        secondWindowPublishFilesCount: number;
        secondWindowPublishBrokerActive: number;
    };
    dialogExports?: {
        singlePng: string[];
        multiPng: string[];
        multiJpeg: string[];
        multiPageTiff: string[];
    };
}

interface IRgbColor {
    r: number;
    g: number;
    b: number;
}

function parseNetpbmRgb(bytes: Uint8Array) {
    const header = parsePnmHeader(bytes);
    if (!header || header.format !== 'P6' || header.channels !== 3) {
        throw new Error('Expected binary P6 PPM output from Poppler oracle');
    }
    expect(bytes.byteLength).toBe(header.expectedTotalBytes);
    return {
        width: header.width,
        height: header.height,
        rgb: bytes.subarray(header.headerBytes),
    };
}

function decodePngToRgb(bytes: Uint8Array) {
    const decoded = decodePng(bytes);
    const width = decoded.width;
    const height = decoded.height;
    const rgbOut = new Uint8Array(width * height * 3);
    if (decoded.channels === 3) {
        rgbOut.set(decoded.data as Uint8Array);
    } else if (decoded.channels === 4) {
        const src = decoded.data as Uint8Array;
        for (let s = 0, d = 0; s < src.length; s += 4, d += 3) {
            rgbOut[d] = src[s]!;
            rgbOut[d + 1] = src[s + 1]!;
            rgbOut[d + 2] = src[s + 2]!;
        }
    } else if (decoded.channels === 1) {
        const src = decoded.data as Uint8Array;
        for (let s = 0, d = 0; s < src.length; s += 1, d += 3) {
            const v = src[s]!;
            rgbOut[d] = v;
            rgbOut[d + 1] = v;
            rgbOut[d + 2] = v;
        }
    } else {
        throw new Error(`Unsupported PNG channel count: ${decoded.channels}`);
    }
    return {width, height, rgb: rgbOut};
}

function assertRgbParityAgainstPoppler(
    label: string,
    candidate: {width: number; height: number; rgb: Uint8Array},
    oracle: {width: number; height: number; rgb: Uint8Array},
) {
    expect([candidate.width, candidate.height], `${label} dimensions`).toEqual([oracle.width, oracle.height]);
    if (Buffer.compare(candidate.rgb, oracle.rgb) === 0) {
        return;
    }
    const {width, height} = candidate;
    const isSamePixel = (buf: Uint8Array, p1: number, p2: number) =>
        buf[p1 * 3] === buf[p2 * 3] && buf[p1 * 3 + 1] === buf[p2 * 3 + 1] && buf[p1 * 3 + 2] === buf[p2 * 3 + 2];

    let interiorDiffs = 0;
    let edgeBlendViolations = 0;
    const samples: string[] = [];
    for (let y = 0; y < height; y += 1) {
        for (let x = 0; x < width; x += 1) {
            const p = y * width + x;
            const i = p * 3;
            const cr = candidate.rgb[i]!;
            const cg = candidate.rgb[i + 1]!;
            const cb = candidate.rgb[i + 2]!;
            const or = oracle.rgb[i]!;
            const og = oracle.rgb[i + 1]!;
            const ob = oracle.rgb[i + 2]!;
            if (cr === or && cg === og && cb === ob) {
                continue;
            }
            const onFractionalPageEdge = x === width - 1 || y === height - 1;
            const neighborIndices: number[] = [];
            for (let dy = -1; dy <= 1; dy += 1) {
                const ny = y + dy;
                if (ny < 0 || ny >= height) {
                    continue;
                }
                for (let dx = -1; dx <= 1; dx += 1) {
                    const nx = x + dx;
                    if (nx < 0 || nx >= width) {
                        continue;
                    }
                    neighborIndices.push(ny * width + nx);
                }
            }

            const onOracleEdge = neighborIndices.some((n) => !isSamePixel(oracle.rgb, p, n));
            if (!onFractionalPageEdge && !onOracleEdge) {
                interiorDiffs += 1;
                if (samples.length < 8) {
                    samples.push(`interior(${x},${y}) cand=[${cr},${cg},${cb}] oracle=[${or},${og},${ob}]`);
                }
                continue;
            }
            // On a 1-pixel fractional-scale edge (300/72), Skia antialiases neighboring vector fills over the opaque white page background.
            const rs = [...neighborIndices.map((n) => oracle.rgb[n * 3]!), 255];
            const gs = [...neighborIndices.map((n) => oracle.rgb[n * 3 + 1]!), 255];
            const bs = [...neighborIndices.map((n) => oracle.rgb[n * 3 + 2]!), 255];
            const inRange = (v: number, arr: number[]) => v >= Math.min(...arr) && v <= Math.max(...arr);
            if (!inRange(cr, rs) || !inRange(cg, gs) || !inRange(cb, bs)) {
                edgeBlendViolations += 1;
                if (samples.length < 8) {
                    samples.push(`edge(${x},${y}) cand=[${cr},${cg},${cb}] oracle=[${or},${og},${ob}]`);
                }
            }
        }
    }
    if (interiorDiffs > 0 || edgeBlendViolations > 0) {
        throw new Error(
            `${label} parity failure: interiorDiffs=${interiorDiffs}, edgeBlendViolations=${edgeBlendViolations} (size=${width}x${height}). First diffs: ${samples.join('; ')}`,
        );
    }
}

function sampleRgb(rgbBytes: Uint8Array, width: number, height: number, x: number, y: number): IRgbColor {
    const px = Math.max(0, Math.min(width - 1, Math.floor(x)));
    const py = Math.max(0, Math.min(height - 1, Math.floor(y)));
    const idx = (py * width + px) * 3;
    return {r: rgbBytes[idx]!, g: rgbBytes[idx + 1]!, b: rgbBytes[idx + 2]!};
}

function expectDominantColor(sample: IRgbColor, expected: 'red' | 'blue' | 'green' | 'light') {
    if (expected === 'red') {
        expect(sample.r).toBeGreaterThan(180);
        expect(sample.g).toBeLessThan(80);
        expect(sample.b).toBeLessThan(80);
    } else if (expected === 'blue') {
        expect(sample.b).toBeGreaterThan(180);
        expect(sample.r).toBeLessThan(80);
        expect(sample.g).toBeLessThan(80);
    } else if (expected === 'green') {
        expect(sample.g).toBeGreaterThan(150);
        expect(sample.r).toBeLessThan(80);
        expect(sample.b).toBeLessThan(80);
    } else {
        expect(sample.r).toBeGreaterThan(200);
        expect(sample.g).toBeGreaterThan(200);
        expect(sample.b).toBeGreaterThan(200);
    }
}

function parsePngPhysChunk(bytes: Uint8Array): {xPpm: number; yPpm: number; unit: number} | null {
    if (bytes.length < 8) {
        return null;
    }
    const view = new DataView(bytes.buffer, bytes.byteOffset, bytes.byteLength);
    let offset = 8;
    while (offset + 12 <= bytes.length) {
        const length = view.getUint32(offset, false);
        const type = Buffer.from(bytes.subarray(offset + 4, offset + 8)).toString('ascii');
        if (type === 'pHYs' && length === 9) {
            return {
                xPpm: view.getUint32(offset + 8, false),
                yPpm: view.getUint32(offset + 12, false),
                unit: bytes[offset + 16]!,
            };
        }
        offset += 12 + length;
    }
    return null;
}

function parseJpegDqtAndSampling(bytes: Uint8Array): {
    dqtTables: Map<number, number[]>;
    sof0Components: Array<{id: number; hSampling: number; vSampling: number; qTableId: number}>;
    jfif: {units: number; xDensity: number; yDensity: number} | null;
} {
    expect(bytes[0]).toBe(0xff);
    expect(bytes[1]).toBe(0xd8);
    const dqtTables = new Map<number, number[]>();
    const sof0Components: Array<{id: number; hSampling: number; vSampling: number; qTableId: number}> = [];
    let jfif: {units: number; xDensity: number; yDensity: number} | null = null;
    let offset = 2;
    while (offset + 4 <= bytes.length) {
        if (bytes[offset] !== 0xff) {
            break;
        }
        while (offset < bytes.length && bytes[offset] === 0xff) {
            offset += 1;
        }
        if (offset >= bytes.length) {
            break;
        }
        const marker = bytes[offset]!;
        offset += 1;
        if (marker === 0xd9 || marker === 0xda) {
            break;
        }
        if (offset + 2 > bytes.length) {
            break;
        }
        const length = (bytes[offset]! << 8) | bytes[offset + 1]!;
        const payloadStart = offset + 2;
        const payloadEnd = offset + length;
        if (payloadEnd > bytes.length) {
            break;
        }
        if (
            marker === 0xe0 &&
            length >= 16 &&
            bytes[payloadStart] === 0x4a &&
            bytes[payloadStart + 1] === 0x46 &&
            bytes[payloadStart + 2] === 0x49 &&
            bytes[payloadStart + 3] === 0x46 &&
            bytes[payloadStart + 4] === 0x00
        ) {
            jfif = {
                units: bytes[payloadStart + 7]!,
                xDensity: (bytes[payloadStart + 8]! << 8) | bytes[payloadStart + 9]!,
                yDensity: (bytes[payloadStart + 10]! << 8) | bytes[payloadStart + 11]!,
            };
        } else if (marker === 0xdb) {
            let pos = payloadStart;
            while (pos < payloadEnd) {
                const pqTq = bytes[pos++]!;
                const precision = pqTq >> 4;
                const tableId = pqTq & 0x0f;
                const entryBytes = precision === 0 ? 1 : 2;
                const values: number[] = [];
                for (let i = 0; i < 64 && pos + entryBytes <= payloadEnd; i += 1) {
                    values.push(precision === 0 ? bytes[pos]! : (bytes[pos]! << 8) | bytes[pos + 1]!);
                    pos += entryBytes;
                }
                dqtTables.set(tableId, values);
            }
        } else if (marker === 0xc0 || marker === 0xc2) {
            const numComponents = bytes[payloadStart + 5]!;
            for (let i = 0; i < numComponents; i += 1) {
                const base = payloadStart + 6 + i * 3;
                const hv = bytes[base + 1]!;
                sof0Components.push({
                    id: bytes[base]!,
                    hSampling: hv >> 4,
                    vSampling: hv & 0x0f,
                    qTableId: bytes[base + 2]!,
                });
            }
        }
        offset = payloadEnd;
    }
    return {dqtTables, sof0Components, jfif};
}

function readSipsDpi(imagePath: string): {dpiWidth: number; dpiHeight: number} | null {
    if (process.platform !== 'darwin') {
        return null;
    }
    const out = execFileSync('/usr/bin/sips', ['-g', 'dpiWidth', '-g', 'dpiHeight', imagePath], {encoding: 'utf8'});
    const widthMatch = out.match(/dpiWidth:\s*([\d.]+)/u);
    const heightMatch = out.match(/dpiHeight:\s*([\d.]+)/u);
    if (!widthMatch || !heightMatch) {
        return null;
    }
    return {
        dpiWidth: Number.parseFloat(widthMatch[1]!),
        dpiHeight: Number.parseFloat(heightMatch[1]!),
    };
}

function tryReadTiffInfo(tiffPath: string): string | null {
    const candidates = ['/opt/homebrew/bin/tiffinfo', '/usr/local/bin/tiffinfo', '/usr/bin/tiffinfo', 'tiffinfo'];
    for (const candidate of candidates) {
        const res = spawnSync(candidate, [tiffPath], {encoding: 'utf8'});
        if (!res.error && res.status === 0) {
            return res.stdout;
        }
    }
    return null;
}

function renderOracleWithPdftoppm(pdfPath: string, outPrefix: string, dpi = 300, format: 'ppm' | 'jpeg' = 'ppm') {
    const pdftoppm = resolveExternalPdfOracle('pdftoppm');
    const args = [
        '-cropbox',
        '-r',
        String(dpi),
        ...(format === 'jpeg' ? ['-jpeg'] : []),
        '-f',
        '1',
        '-l',
        '1',
        '-singlefile',
        pdfPath,
        outPrefix,
    ];
    execFileSync(pdftoppm, args);
    return `${outPrefix}.${format === 'jpeg' ? 'jpg' : 'ppm'}`;
}

async function buildGeometryFixture(outputPath: string) {
    const pdf = await PDFDocument.create();

    // Page 1: Fractional CropBox [20.5, 30.5, 140.5, 170.5] (120x140 pts) with off-crop black stripe and green top-left mark.
    {
        const page = pdf.addPage([200, 200]);
        page.setCropBox(20.5, 30.5, 120, 140);
        page.drawRectangle({x: 0, y: 0, width: 200, height: 200, color: rgb(0.96, 0.96, 0.96)});
        // Off-crop black bar in x=0..19 must NOT bleed into cropped left edge.
        page.drawRectangle({x: 0, y: 0, width: 19, height: 200, color: rgb(0, 0, 0)});
        // Red vertical border right inside CropBox left edge (x=20.5..30.5) & blue bar at right edge (x=130.5..140.5).
        page.drawRectangle({x: 20.5, y: 30.5, width: 10, height: 140, color: rgb(0.9, 0.05, 0.05)});
        page.drawRectangle({x: 130.5, y: 30.5, width: 10, height: 140, color: rgb(0.05, 0.1, 0.9)});
        page.drawRectangle({x: 50, y: 120, width: 40, height: 40, color: rgb(0.05, 0.8, 0.1)});
    }

    // Page 2: Real /Rotate 90.0 (patched from 4500) on [0,0,200,100] -> upright 100x200 portrait.
    // Red at raw bottom-left (0..40, 0..40) lands in TOP-LEFT of 90-degree rotated output.
    {
        const page = pdf.addPage([200, 100]);
        page.node.set(PDFName.of('Rotate'), PDFNumber.of(4500));
        page.drawRectangle({x: 0, y: 0, width: 200, height: 100, color: rgb(0.96, 0.96, 0.96)});
        page.drawRectangle({x: 0, y: 0, width: 40, height: 40, color: rgb(0.9, 0.05, 0.05)});
        page.drawRectangle({x: 160, y: 60, width: 40, height: 40, color: rgb(0.05, 0.1, 0.9)});
    }

    // Page 3: /UserUnit 2.5 (100x80 user units = 250x200 physical pts).
    {
        const page = pdf.addPage([100, 80]);
        page.node.set(PDFName.of('UserUnit'), PDFNumber.of(2.5));
        page.drawRectangle({x: 0, y: 0, width: 100, height: 80, color: rgb(0.96, 0.96, 0.96)});
        page.drawRectangle({x: 0, y: 50, width: 30, height: 30, color: rgb(0.05, 0.8, 0.1)});
        page.drawRectangle({x: 70, y: 0, width: 30, height: 30, color: rgb(0.05, 0.1, 0.9)});
    }

    const rawBytes = await pdf.save({useObjectStreams: false});
    const buf = Buffer.from(rawBytes);
    const placeholder = Buffer.from('/Rotate 4500', 'ascii');
    const replacement = Buffer.from('/Rotate 90.0', 'ascii');
    const offset = buf.indexOf(placeholder);
    expect(offset).toBeGreaterThan(-1);
    replacement.copy(buf, offset);
    await writeFile(outputPath, buf);
}

async function buildInheritedRotateRealZeroFixture(outputPath: string) {
    const pdf = await PDFDocument.create();
    pdf.catalog.Pages().set(PDFName.of('Rotate'), PDFNumber.of(90));
    const page = pdf.addPage([200, 100]);
    page.node.set(PDFName.of('Rotate'), PDFNumber.of(450));
    page.drawRectangle({x: 0, y: 0, width: 200, height: 100, color: rgb(0.96, 0.96, 0.96)});
    page.drawRectangle({x: 0, y: 60, width: 40, height: 40, color: rgb(0.9, 0.05, 0.05)});
    page.drawRectangle({x: 160, y: 0, width: 40, height: 40, color: rgb(0.05, 0.1, 0.9)});

    const rawBytes = await pdf.save({useObjectStreams: false});
    const buf = Buffer.from(rawBytes);
    const placeholder = Buffer.from('/Rotate 450', 'ascii');
    const replacement = Buffer.from('/Rotate 0.0', 'ascii');
    const offset = buf.indexOf(placeholder);
    expect(offset).toBeGreaterThan(-1);
    replacement.copy(buf, offset);
    await writeFile(outputPath, buf);
}

async function buildUserUnitScanFixture(outputPath: string) {
    // 200x200 raw pts with UserUnit=2 => 400x400 physical pts.
    // Embedded 600x600 image covers 200x200 raw => raw 216 DPI, physical 108 DPI.
    // Exporting at physical 108 DPI yields 600x600 px (never 1200x1200!) with density 108 DPI.
    const pdf = await PDFDocument.create();
    const page = pdf.addPage([200, 200]);
    page.node.set(PDFName.of('UserUnit'), PDFNumber.of(2));
    const canvas = createCanvas(600, 600);
    const ctx = canvas.getContext('2d');
    ctx.fillStyle = '#f2f2f2';
    ctx.fillRect(0, 0, 600, 600);
    ctx.fillStyle = '#d81b1b';
    ctx.fillRect(30, 30, 180, 180);
    ctx.fillStyle = '#1834d8';
    ctx.fillRect(390, 390, 180, 180);
    const embedded = await pdf.embedPng(canvas.toBuffer('image/png'));
    page.drawImage(embedded, {x: 0, y: 0, width: 200, height: 200});
    await writeFile(outputPath, await pdf.save({useObjectStreams: false}));
}

async function buildJpegParityFixture(outputPath: string) {
    const pdf = await PDFDocument.create();
    const page = pdf.addPage([144, 144]);
    page.drawRectangle({x: 0, y: 0, width: 144, height: 144, color: rgb(0.95, 0.94, 0.92)});
    page.drawRectangle({x: 12, y: 80, width: 56, height: 52, color: rgb(0.85, 0.15, 0.1)});
    page.drawRectangle({x: 76, y: 80, width: 56, height: 52, color: rgb(0.1, 0.72, 0.2)});
    page.drawRectangle({x: 12, y: 16, width: 56, height: 52, color: rgb(0.12, 0.24, 0.86)});
    page.drawRectangle({x: 76, y: 16, width: 56, height: 52, color: rgb(0.82, 0.65, 0.08)});
    await writeFile(outputPath, await pdf.save({useObjectStreams: false}));
}

async function buildColoredMultiPageFixture(outputPath: string, pageCount: number) {
    const pdf = await PDFDocument.create();
    const palette: Array<[number, number, number]> = [
        [0.9, 0.08, 0.08],
        [0.08, 0.78, 0.12],
        [0.08, 0.16, 0.9],
        [0.85, 0.55, 0.08],
    ];
    for (let i = 0; i < pageCount; i += 1) {
        const page = pdf.addPage([72, 72]);
        const [r, g, b] = palette[i % palette.length]!;
        page.drawRectangle({x: 0, y: 0, width: 72, height: 72, color: rgb(r, g, b)});
    }
    await writeFile(outputPath, await pdf.save({useObjectStreams: false}));
}

async function buildOpfsMultiTileFixture(outputPath: string) {
    // 1440x1440 pts @ 300 DPI => 6000x6000 px (6x6 = 36 tiles of 1024x1024, ~108 MiB P6).
    // Dense vector rectangles across all tiles ensure measurable multi-tile OPFS spool writes.
    const pdf = await PDFDocument.create();
    const page = pdf.addPage([1440, 1440]);
    page.drawRectangle({x: 0, y: 0, width: 1440, height: 1440, color: rgb(0.96, 0.96, 0.96)});
    const grid = 24;
    const cell = 1440 / grid;
    for (let row = 0; row < grid; row += 1) {
        for (let col = 0; col < grid; col += 1) {
            page.drawRectangle({
                x: col * cell + 4,
                y: row * cell + 4,
                width: cell - 8,
                height: cell - 8,
                color: rgb(((row * 17 + col * 31) % 200) / 255, ((row * 29 + col * 11) % 200) / 255, ((row * 13 + col * 23) % 200) / 255),
            });
        }
    }
    await writeFile(outputPath, await pdf.save({useObjectStreams: false}));
}

function buildElectronHarnessSource() {
    return `
import {existsSync} from 'node:fs';
import {mkdir, open, readdir, readFile, rm, stat, truncate, writeFile} from 'node:fs/promises';
import {basename, dirname, join} from 'node:path';
import {app, BrowserWindow} from 'electron';
import {getHostResourceProfileSnapshot, initializeHostResourceProfile} from '@electron/resources/hostResourceProfile';
import {configureMainJobBroker, mainJobBroker} from '@electron/resources/jobBroker';
import {countWorkingJobLeases} from '@tests/helpers/countWorkingJobLeases';
import {isRecordedProcessRunning, OWN_PROFILE} from '@electron/utils/processIdentity';
import {usingManagedScratchScope} from '@electron/utils/managedScratchTemp';
import {openDocumentFromFile, cleanupWorkingCopy} from '@electron/file-access/documentStore';
import {exportPdfPagesAsImages, exportPdfAsMultiPageTiff} from '@electron/features/image-export/main/export';
import {handlePdfExportImages, handlePdfExportMultiPageTiff} from '@electron/features/image-export/main/ipc';

const inputPath = process.env.EVB_P209_HARNESS_INPUT!;
const outputPath = process.env.EVB_P209_HARNESS_OUTPUT!;

let pdftoppmInvocations = 0;
const nativeToolCommands: string[] = [];
const observedRasterRenderers: Array<{pid: number; startTime: string}> = [];

function recordNativeCommand(command: string) {
    const base = basename(command).replace(/\\.exe$/iu, '').toLowerCase();
    nativeToolCommands.push(base);
    if (base === 'pdftoppm') {
        pdftoppmInvocations += 1;
    }
}

let onNextOpenRendererReady: ((info: {rendererPid: number; rendererStartTime: string; webContents: Electron.WebContents}) => void) | null =
    null;
let onNextRenderDispatched: (() => void) | null = null;
let onNextRenderPageStart: (() => void) | null = null;
let onNextDownloadStarted: (() => void) | null = null;
let onNextHostConvertWorkerLive: ((options: Record<string, unknown>) => void) | null = null;
let onNextHostConvertAfter: ((options: Record<string, unknown>) => Promise<void>) | null = null;
let onNextAtomicReplaceAfter: ((source: string, target: string) => void) | null = null;
let onMoveFileToMissingPathAfter: ((source: string, target: string) => void) | null = null;
let awaitingRenderDispatch = false;

async function findActiveOpfsSpoolBytes(rootDir: string): Promise<number> {
    if (!rootDir || !existsSync(rootDir)) {
        return 0;
    }
    const queue = [rootDir];
    let bestBytes = 0;
    while (queue.length > 0) {
        const dir = queue.pop()!;
        let entries;
        try {
            entries = await readdir(dir, {withFileTypes: true});
        } catch {
            continue;
        }
        for (const entry of entries) {
            const fullPath = join(dir, entry.name);
            if (entry.isDirectory()) {
                queue.push(fullPath);
                continue;
            }
            if (!entry.isFile()) {
                continue;
            }
            let fileStat;
            try {
                fileStat = await stat(fullPath);
            } catch {
                continue;
            }
            if (fileStat.size < 64 * 1024) {
                continue;
            }
            let hasP6Magic = false;
            try {
                const handle = await open(fullPath, 'r');
                try {
                    const magic = new Uint8Array(3);
                    const {bytesRead} = await handle.read(magic, 0, 3, 0);
                    hasP6Magic = bytesRead === 3 && magic[0] === 0x50 && magic[1] === 0x36 && magic[2] === 0x0a;
                } finally {
                    await handle.close();
                }
            } catch {
                // Only a verified P6 header counts as confirmed OPFS spool activity.
            }
            if (hasP6Magic && fileStat.size > bestBytes) {
                bestBytes = fileStat.size;
            }
        }
    }
    return bestBytes;
}

const originalGetAppMetrics = app.getAppMetrics.bind(app);
app.getAppMetrics = () => {
    if (awaitingRenderDispatch && onNextRenderDispatched) {
        awaitingRenderDispatch = false;
        const cb = onNextRenderDispatched;
        onNextRenderDispatched = null;
        cb();
    }
    return originalGetAppMetrics();
};

(globalThis as Record<string, unknown>).__evbP209OnNativeCommand = (command: string) => {
    recordNativeCommand(command);
};
(globalThis as Record<string, unknown>).__evbP209OnRasterRenderer = (pid: number, startTime: string) => {
    if (pid > 0 && startTime.length > 0) {
        observedRasterRenderers.push({pid, startTime});
    }
};
(globalThis as Record<string, unknown>).__evbP209OnOpenRendererReady = (info: {
    rendererPid: number;
    rendererStartTime: string;
    webContents: Electron.WebContents;
}) => {
    const origDownloadURL = info.webContents.downloadURL.bind(info.webContents);
    info.webContents.downloadURL = (url: string, options?: Electron.DownloadURLOptions) => {
        origDownloadURL(url, options);
        const downloadCb = onNextDownloadStarted;
        if (downloadCb) {
            onNextDownloadStarted = null;
            downloadCb();
        }
    };
    const cb = onNextOpenRendererReady;
    onNextOpenRendererReady = null;
    cb?.(info);
};
(globalThis as Record<string, unknown>).__evbP209OnRenderPageEnter = () => {
    if (onNextRenderDispatched) {
        awaitingRenderDispatch = true;
    }
    const startCb = onNextRenderPageStart;
    if (startCb) {
        onNextRenderPageStart = null;
        startCb();
    }
};
(globalThis as Record<string, unknown>).__evbP209OnHostConvertWorkerLive = (options: Record<string, unknown>) => {
    const cb = onNextHostConvertWorkerLive;
    onNextHostConvertWorkerLive = null;
    cb?.(options);
};
(globalThis as Record<string, unknown>).__evbP209OnHostConvertAfter = async (options: Record<string, unknown>) => {
    const cb = onNextHostConvertAfter;
    if (cb) {
        await cb(options);
    }
};
(globalThis as Record<string, unknown>).__evbP209OnAtomicReplaceAfter = (source: string, target: string) => {
    onNextAtomicReplaceAfter?.(source, target);
};
(globalThis as Record<string, unknown>).__evbP209OnMoveFileToMissingPathAfter = (source: string, target: string) => {
    onMoveFileToMissingPathAfter?.(source, target);
};

async function run() {
    await app.whenReady();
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

    const input = JSON.parse(await readFile(inputPath, 'utf8'));
    const outDir = input.outputDir as string;
    await mkdir(outDir, {recursive: true});

    // Keep one hidden sibling BrowserWindow alive to verify exclusive raster renderer PIDs and drive IPC dialog flow.
    const siblingWin = new BrowserWindow({
        show: false,
        focusable: false,
        skipTaskbar: true,
        width: 320,
        height: 240,
        webPreferences: {
            sandbox: true,
            contextIsolation: true,
            nodeIntegration: false,
        },
    });
    await siblingWin.loadURL('data:text/html,<html><body>P2-09 hidden harness</body></html>');

    try {
        const mode = input.mode as string;
        const payload: Record<string, unknown> = {
            ok: true,
            mode,
        };

        if (mode === 'ocg-matrix-a' || mode === 'ocg-matrix-b' || mode === 'ocg-extra-policy') {
            const allOcg = input.ocgFixtures as Array<{name: string; path: string}>;
            const subset =
                mode === 'ocg-matrix-a' ? allOcg.slice(0, 4) : mode === 'ocg-matrix-b' ? allOcg.slice(4, 8) : allOcg.slice(8);
            const ocgOutputs: Record<string, string> = {};
            for (const fixture of subset) {
                const target = join(outDir, 'ocg', fixture.name.replace(/\\.pdf$/u, '.png'));
                const exported = await exportPdfPagesAsImages(fixture.path, target);
                ocgOutputs[fixture.name] = exported[0]!;
            }
            payload.ocgOutputs = ocgOutputs;
            if (mode === 'ocg-extra-policy') {
                const policyTarget = join(outDir, 'policy.png');
                const policyExported = await exportPdfPagesAsImages(input.policyFixturePath, policyTarget);
                payload.policyOutput = policyExported[0]!;
            }
        } else if (mode === 'crop-geometry-png') {
            // 3. Fractional CropBox fixture (crop.pdf)
            const cropTarget = join(outDir, 'crop.png');
            const cropExported = await exportPdfPagesAsImages(input.cropFixturePath, cropTarget);

            // 4a. Synthetic geometry fixture PNG (fractional CropBox, Real /Rotate 90.0, /UserUnit 2.5)
            const geomPng = await exportPdfPagesAsImages(input.geometryFixturePath, join(outDir, 'geom', 'geom.png'));

            // 5. Inherited /Rotate 90 overridden by Real /Rotate 0.0
            const inheritedTarget = join(outDir, 'inherited-real-zero.png');
            const inheritedExported = await exportPdfPagesAsImages(input.inheritedRealZeroFixturePath, inheritedTarget);

            payload.cropOutput = cropExported[0]!;
            payload.geometryOutputs = {
                png: geomPng,
                jpeg: [],
                tiff: [],
                multiTiff: [],
            };
            payload.inheritedRealZeroOutput = inheritedExported[0]!;
        } else if (mode === 'crop-geometry-formats') {
            // 4b. Synthetic geometry fixture JPEG, TIFF, and multi-page TIFF
            const geomJpeg = await exportPdfPagesAsImages(input.geometryFixturePath, join(outDir, 'geom', 'geom.jpg'));
            const geomTiff = await exportPdfPagesAsImages(input.geometryFixturePath, join(outDir, 'geom', 'geom.tif'));
            const geomMultiTiff = await exportPdfAsMultiPageTiff(input.geometryFixturePath, join(outDir, 'geom', 'geom-multi.tiff'));

            payload.geometryOutputs = {
                png: [],
                jpeg: geomJpeg,
                tiff: geomTiff,
                multiTiff: geomMultiTiff,
            };
        } else if (mode === 'density-codecs') {
            // 6. UserUnit=2 scanned PDF across PNG, JPEG, single TIFF, multi-page TIFF
            const uuPng = (await exportPdfPagesAsImages(input.userUnitScanFixturePath, join(outDir, 'uu', 'uu.png')))[0]!;
            const uuJpeg = (await exportPdfPagesAsImages(input.userUnitScanFixturePath, join(outDir, 'uu', 'uu.jpg')))[0]!;
            const uuTiff = (await exportPdfPagesAsImages(input.userUnitScanFixturePath, join(outDir, 'uu', 'uu.tif')))[0]!;
            const uuMultiTiff = (await exportPdfAsMultiPageTiff(input.userUnitScanFixturePath, join(outDir, 'uu', 'uu-multi.tiff')))[0]!;

            // 7. JPEG DQT & sampling parity fixture
            const jpegParityOut = (await exportPdfPagesAsImages(input.jpegParityFixturePath, join(outDir, 'jpeg-parity.jpg')))[0]!;

            payload.userUnitOutputs = {
                png: uuPng,
                jpeg: uuJpeg,
                tiff: uuTiff,
                multiTiff: uuMultiTiff,
            };
            payload.jpegParityOutput = jpegParityOut;
        } else if (mode === 'ipc-dialog') {
            // 13. Normal export dialog IPC path (single PNG, multi PNG, multi JPEG, multi-page TIFF)
            const dialogDir = join(outDir, 'dialog');
            await mkdir(dialogDir, {recursive: true});
            const singleDoc = await openDocumentFromFile(input.policyFixturePath, {ownerWebContentsId: siblingWin.webContents.id});
            const multiDoc = await openDocumentFromFile(input.multiPageFixturePath, {ownerWebContentsId: siblingWin.webContents.id});
            const ipcContext = {
                sender: siblingWin.webContents,
                senderId: siblingWin.webContents.id,
                parentWindow: siblingWin,
            };
            let singlePngDialog: string[] = [];
            let multiPngDialog: string[] = [];
            let multiJpegDialog: string[] = [];
            let multiTiffDialog: string[] = [];
            try {
                process.env.EVB_E2E_SAVE_DIALOG_PATH = join(dialogDir, 'single.png');
                const res1 = await handlePdfExportImages(ipcContext, singleDoc.ref, undefined, 'req-single-png', 'pdf');
                singlePngDialog = res1.outputPaths ?? [];

                process.env.EVB_E2E_SAVE_DIALOG_PATH = join(dialogDir, 'multi.png');
                const res2 = await handlePdfExportImages(ipcContext, multiDoc.ref, undefined, 'req-multi-png', 'pdf');
                multiPngDialog = res2.outputPaths ?? [];

                process.env.EVB_E2E_SAVE_DIALOG_PATH = join(dialogDir, 'multi.jpg');
                const res3 = await handlePdfExportImages(ipcContext, multiDoc.ref, undefined, 'req-multi-jpg', 'pdf');
                multiJpegDialog = res3.outputPaths ?? [];

                process.env.EVB_E2E_SAVE_DIALOG_PATH = join(dialogDir, 'multi.tiff');
                const res4 = await handlePdfExportMultiPageTiff(ipcContext, multiDoc.ref, undefined, 'req-multi-tiff', 'pdf');
                multiTiffDialog = res4.outputPaths ?? (res4.outputPath ? [res4.outputPath] : []);
            } finally {
                delete process.env.EVB_E2E_SAVE_DIALOG_PATH;
                await cleanupWorkingCopy(singleDoc.ref, siblingWin.webContents.id).catch(() => undefined);
                await cleanupWorkingCopy(multiDoc.ref, siblingWin.webContents.id).catch(() => undefined);
            }

            payload.dialogExports = {
                singlePng: singlePngDialog,
                multiPng: multiPngDialog,
                multiJpeg: multiJpegDialog,
                multiPageTiff: multiTiffDialog,
            };
        } else if (mode === 'resilience-core') {
            // 8. Multi-window repeated/unsorted page selection normalization ([7, 1, 6, 2, 7, 5, 3, 4, 2] -> 7 unique pages across 2 PNG windows)
            const repeatedOut = await exportPdfPagesAsImages(input.splitTiffFixturePath, join(outDir, 'repeated', 'sel.png'), {
                pageNumbers: [7, 1, 6, 2, 7, 5, 3, 4, 2],
            });

            // 9. Suffix collision preservation
            const collisionDir = join(outDir, 'collision');
            await mkdir(collisionDir, {recursive: true});
            const preExisting = join(collisionDir, 'doc-001.png');
            await writeFile(preExisting, 'PRE_EXISTING_BYTES');
            const collisionOut = await exportPdfPagesAsImages(input.multiPageFixturePath, join(collisionDir, 'doc.png'));
            const existingAfter = await readFile(preExisting, 'utf8');

            // 10. Failure rollback restoring pre-existing single target bytes
            const rollbackDir = join(outDir, 'rollback');
            await mkdir(rollbackDir, {recursive: true});
            const rollbackTarget = join(rollbackDir, 'existing.png');
            await writeFile(rollbackTarget, 'ORIGINAL_BEFORE_ROLLBACK');
            let rollbackRejected = false;
            try {
                await exportPdfPagesAsImages(input.policyFixturePath, rollbackTarget, {
                    beforePublish: () => {
                        throw new Error('Injected pre-publish failure');
                    },
                });
            } catch {
                rollbackRejected = true;
            }
            const rollbackRestored = (await readFile(rollbackTarget, 'utf8')) === 'ORIGINAL_BEFORE_ROLLBACK';
            const rollbackBrokerActive = countWorkingJobLeases(mainJobBroker.getSnapshot());

            // 10c. Short write (truncated encoded JPEG output) -> rejected before publication, target absent, broker clean
            const shortWriteDir = join(outDir, 'short-write');
            await mkdir(shortWriteDir, {recursive: true});
            const shortWriteTarget = join(shortWriteDir, 'trunc.jpg');
            let shortWriteRejected = false;
            onNextHostConvertAfter = async (options: Record<string, unknown>) => {
                const outPath = options.outputPath as string;
                if (outPath && existsSync(outPath)) {
                    await truncate(outPath, 12);
                }
            };
            try {
                await exportPdfPagesAsImages(input.policyFixturePath, shortWriteTarget);
            } catch {
                shortWriteRejected = true;
            } finally {
                onNextHostConvertAfter = null;
            }
            const shortWriteTargetExists = existsSync(shortWriteTarget);
            const shortWriteBrokerActive = countWorkingJobLeases(mainJobBroker.getSnapshot());

            payload.repeatedSelectionOutputs = repeatedOut;
            payload.suffixCollision = {
                existingBefore: 'PRE_EXISTING_BYTES',
                existingAfter,
                exportedPaths: collisionOut,
            };
            payload.rollbackResult = {
                rejected: rollbackRejected,
                originalRestored: rollbackRestored,
                brokerActiveAfter: rollbackBrokerActive,
            };
            payload.shortWriteResult = {
                rejected: shortWriteRejected,
                targetExists: shortWriteTargetExists,
                brokerActiveAfter: shortWriteBrokerActive,
            };
        } else if (mode === 'resilience-tiff-split') {
            // 10b. True second-window failure (26-page multi-page TIFF = 25 + 1 windows; window 2 page 26 encode fails -> window 1 rolled back, zero published files)
            const secondWindowDir = join(outDir, 'second-window-fail');
            await mkdir(secondWindowDir, {recursive: true});
            let secondWindowRejected = false;
            let convertCount = 0;
            onNextHostConvertAfter = async () => {
                convertCount += 1;
                if (convertCount === 26) {
                    throw new Error('Injected second-window TIFF encode failure');
                }
            };
            try {
                await exportPdfAsMultiPageTiff(input.splitTiffFixturePath, join(secondWindowDir, 'book.tiff'));
            } catch {
                secondWindowRejected = true;
            } finally {
                onNextHostConvertAfter = null;
            }
            const secondWindowPublished = (await readdir(secondWindowDir)).length;
            const secondWindowBrokerActive = countWorkingJobLeases(mainJobBroker.getSnapshot());

            // 11. Multi-window split multi-page TIFF (26 pages -> 25 + 1 => -part-001.tiff, -part-002.tiff)
            const splitTiffOutputs = await exportPdfAsMultiPageTiff(input.splitTiffFixturePath, join(outDir, 'split', 'book.tiff'));

            payload.secondWindowFailure = {
                rejected: secondWindowRejected,
                publishedFilesCount: secondWindowPublished,
                brokerActiveAfter: secondWindowBrokerActive,
            };
            payload.splitTiffOutputs = splitTiffOutputs;
        } else if (mode === 'k1-aborts') {
            // 12. K1 aborts at real in-flight lifecycle boundaries: host open, tile render, download handoff,
            // live Wasm encode worker, mid-promotion single publish, and mid-promotion second-window publish.
            let openRendererLaunched = false;
            let openAborted = false;
            {
                const ac = new AbortController();
                onNextOpenRendererReady = (info) => {
                    openRendererLaunched = info.rendererPid > 0;
                    // Runs on the microtask right after postToRenderer({type: 'open'}) dispatches to the live renderer.
                    queueMicrotask(() => ac.abort(new Error('K1 in-flight open abort')));
                };
                try {
                    await exportPdfPagesAsImages(input.policyFixturePath, join(outDir, 'k1-open.png'), {signal: ac.signal});
                } catch {
                    openAborted = true;
                } finally {
                    onNextOpenRendererReady = null;
                }
            }
            const openBrokerActive = countWorkingJobLeases(mainJobBroker.getSnapshot());

            let renderTileDispatched = false;
            let renderAborted = false;
            {
                const ac = new AbortController();
                onNextRenderDispatched = () => {
                    renderTileDispatched = true;
                    // Runs right after dispatched=true & postToRenderer({type: 'render'}) sends the tile render request.
                    queueMicrotask(() => ac.abort(new Error('K1 in-flight tile render abort')));
                };
                try {
                    await exportPdfPagesAsImages(input.geometryFixturePath, join(outDir, 'k1-render.png'), {
                        pageNumbers: [3],
                        signal: ac.signal,
                    });
                } catch {
                    renderAborted = true;
                } finally {
                    awaitingRenderDispatch = false;
                    onNextRenderDispatched = null;
                }
            }
            const renderBrokerActive = countWorkingJobLeases(mainJobBroker.getSnapshot());

            let opfsActivityConfirmed = false;
            let opfsSpoolBytesObserved = 0;
            let opfsDownloadStarted = false;
            let opfsAborted = false;
            let observedOpfsSessionDir = '';
            let observedOpfsJobDir = '';
            const opfsScratchRoot = join(outDir, 'k1-opfs-scratch');
            const opfsTargetPath = join(outDir, 'k1-opfs.png');
            await mkdir(opfsScratchRoot, {recursive: true});
            {
                const ac = new AbortController();
                let pollingStopped = false;
                let pollTimer: ReturnType<typeof setTimeout> | null = null;
                const stopPolling = () => {
                    pollingStopped = true;
                    if (pollTimer !== null) {
                        clearTimeout(pollTimer);
                        pollTimer = null;
                    }
                };
                const pollOpfsSpool = async () => {
                    if (pollingStopped || ac.signal.aborted) {
                        return;
                    }
                    const spoolBytes = await findActiveOpfsSpoolBytes(observedOpfsSessionDir);
                    if (pollingStopped || ac.signal.aborted) {
                        return;
                    }
                    if (spoolBytes >= 1024 * 1024) {
                        stopPolling();
                        opfsActivityConfirmed = true;
                        opfsSpoolBytesObserved = spoolBytes;
                        ac.abort(new Error('K1 in-flight OPFS spool abort'));
                        return;
                    }
                    pollTimer = setTimeout(() => {
                        void pollOpfsSpool();
                    }, 5);
                };
                onNextOpenRendererReady = (info) => {
                    observedOpfsSessionDir = info.webContents.session.getStoragePath() ?? '';
                    observedOpfsJobDir = observedOpfsSessionDir ? dirname(observedOpfsSessionDir) : '';
                };
                onNextDownloadStarted = () => {
                    opfsDownloadStarted = true;
                };
                onNextRenderPageStart = () => {
                    void pollOpfsSpool();
                };
                try {
                    await exportPdfPagesAsImages(input.opfsMultiTileFixturePath, opfsTargetPath, {
                        signal: ac.signal,
                        scratch: {
                            using: (prefix, runScope) => usingManagedScratchScope(prefix, opfsScratchRoot, runScope),
                        },
                    });
                } catch {
                    opfsAborted = true;
                } finally {
                    stopPolling();
                    onNextOpenRendererReady = null;
                    onNextDownloadStarted = null;
                    onNextRenderPageStart = null;
                }
            }
            const opfsBrokerSnapshot = mainJobBroker.getSnapshot();
            const opfsBrokerActive = countWorkingJobLeases(opfsBrokerSnapshot);
            const opfsBrokerQueued = opfsBrokerSnapshot.queued;
            const opfsJobDirRemoved = observedOpfsJobDir.length > 0 && !existsSync(observedOpfsJobDir);
            const opfsScratchLeaks = (await readdir(opfsScratchRoot)).length;
            const opfsTargetExists = existsSync(opfsTargetPath);

            let downloadStarted = false;
            let downloadAborted = false;
            {
                const ac = new AbortController();
                onNextDownloadStarted = () => {
                    downloadStarted = true;
                    // Runs immediately after downloadURL(blobUrl) begins the Chromium DownloadItem handoff.
                    queueMicrotask(() => ac.abort(new Error('K1 in-flight download abort')));
                };
                try {
                    await exportPdfPagesAsImages(input.geometryFixturePath, join(outDir, 'k1-download.png'), {
                        pageNumbers: [3],
                        signal: ac.signal,
                    });
                } catch {
                    downloadAborted = true;
                } finally {
                    onNextDownloadStarted = null;
                }
            }
            const downloadBrokerActive = countWorkingJobLeases(mainJobBroker.getSnapshot());

            let encodeWorkerLive = false;
            let encodeAborted = false;
            {
                const ac = new AbortController();
                onNextHostConvertWorkerLive = () => {
                    encodeWorkerLive = true;
                    // Runs after the host Wasm worker thread has spawned and registered its termination proof.
                    ac.abort(new Error('K1 in-flight encode abort'));
                };
                try {
                    await exportPdfPagesAsImages(input.geometryFixturePath, join(outDir, 'k1-encode.jpg'), {
                        pageNumbers: [3],
                        signal: ac.signal,
                    });
                } catch {
                    encodeAborted = true;
                } finally {
                    onNextHostConvertWorkerLive = null;
                }
            }
            const encodeBrokerActive = countWorkingJobLeases(mainJobBroker.getSnapshot());

            let publishReplacedBeforeAbort = false;
            let publishAborted = false;
            const k1PublishTarget = join(outDir, 'k1-publish.png');
            await writeFile(k1PublishTarget, 'ORIGINAL_BEFORE_K1_PUBLISH');
            {
                const ac = new AbortController();
                onNextAtomicReplaceAfter = (_source, target) => {
                    if (target === k1PublishTarget) {
                        onNextAtomicReplaceAfter = null;
                        publishReplacedBeforeAbort = true;
                        ac.abort(new Error('K1 in-flight publish abort after atomicReplace'));
                    }
                };
                try {
                    await exportPdfPagesAsImages(input.policyFixturePath, k1PublishTarget, {
                        signal: ac.signal,
                    });
                } catch {
                    publishAborted = true;
                } finally {
                    onNextAtomicReplaceAfter = null;
                }
            }
            const publishBrokerActive = countWorkingJobLeases(mainJobBroker.getSnapshot());
            const publishOriginalRestored = (await readFile(k1PublishTarget, 'utf8')) === 'ORIGINAL_BEFORE_K1_PUBLISH';

            let secondWindowPromotedBeforeAbort = 0;
            let secondWindowPublishAborted = false;
            const k1SecondWinDir = join(outDir, 'k1-second-win-publish');
            await mkdir(k1SecondWinDir, {recursive: true});
            {
                const ac = new AbortController();
                onMoveFileToMissingPathAfter = (_source, target) => {
                    if (target.startsWith(k1SecondWinDir)) {
                        secondWindowPromotedBeforeAbort += 1;
                        if (secondWindowPromotedBeforeAbort === 6) {
                            // Pages 1..5 (window 1) + page 6 (window 2) have landed on disk; abort mid-promotion!
                            ac.abort(new Error('K1 in-flight second-window publish abort'));
                        }
                    }
                };
                try {
                    await exportPdfPagesAsImages(input.splitTiffFixturePath, join(k1SecondWinDir, 'multi.png'), {
                        pageNumbers: [1, 2, 3, 4, 5, 6, 7],
                        signal: ac.signal,
                    });
                } catch {
                    secondWindowPublishAborted = true;
                } finally {
                    onMoveFileToMissingPathAfter = null;
                }
            }
            const secondWindowPublishFilesCount = (await readdir(k1SecondWinDir)).length;
            const secondWindowPublishBrokerActive = countWorkingJobLeases(mainJobBroker.getSnapshot());

            payload.k1Aborts = {
                openRendererLaunched,
                openAborted,
                openBrokerActive,
                renderTileDispatched,
                renderAborted,
                renderBrokerActive,
                opfsActivityConfirmed,
                opfsSpoolBytesObserved,
                opfsDownloadStarted,
                opfsAborted,
                opfsBrokerActive,
                opfsBrokerQueued,
                opfsJobDirRemoved,
                opfsScratchLeaks,
                opfsTargetExists,
                downloadStarted,
                downloadAborted,
                downloadBrokerActive,
                encodeWorkerLive,
                encodeAborted,
                encodeBrokerActive,
                publishReplacedBeforeAbort,
                publishAborted,
                publishBrokerActive,
                publishOriginalRestored,
                secondWindowPromotedBeforeAbort,
                secondWindowPublishAborted,
                secondWindowPublishFilesCount,
                secondWindowPublishBrokerActive,
            };
        }

        // Verify all observed raster renderer PIDs exited cleanly (K1)
        let allExited = true;
        for (const r of observedRasterRenderers) {
            if (await isRecordedProcessRunning(r.pid, r.startTime, OWN_PROFILE)) {
                allExited = false;
            }
        }

        const snapshot = mainJobBroker.getSnapshot();
        payload.pdftoppmInvocations = pdftoppmInvocations;
        payload.nativeToolCommands = nativeToolCommands;
        payload.finalBrokerActive = countWorkingJobLeases(snapshot);
        payload.finalBrokerQueued = snapshot.queued;
        payload.allRasterRenderersExited = allExited;
        await writeFile(outputPath, JSON.stringify(payload, null, 2), 'utf8');
    } finally {
        if (!siblingWin.isDestroyed()) {
            siblingWin.destroy();
        }
    }
}

run()
    .then(() => {
        app.exit(0);
    })
    .catch((error) => {
        console.error('P2-09 hidden Electron harness failed:', error);
        app.exit(1);
    });
`;
}

interface IPreparedHarness {
    workRoot: string;
    oracleDir: string;
    outputsDir: string;
    appPath: string;
    command: string;
    baseArgs: string[];
    baseInput: Omit<IHarnessInput, 'mode' | 'outputDir'>;
}

let preparedHarness: IPreparedHarness | null = null;

async function ensureHarnessPrepared(): Promise<IPreparedHarness> {
    if (preparedHarness) {
        return preparedHarness;
    }
    const devkitTmp = join(REPO_ROOT, '.devkit', 'tmp');
    await mkdir(devkitTmp, {recursive: true});
    const workRootDir = await mkdtemp(join(devkitTmp, 'p209-image-export-'));
    const fixturesDir = join(workRootDir, 'fixtures');
    const outputsDir = join(workRootDir, 'outputs');
    const oracleDir = join(workRootDir, 'oracle');
    await Promise.all([mkdir(fixturesDir, {recursive: true}), mkdir(outputsDir, {recursive: true}), mkdir(oracleDir, {recursive: true})]);

    const geometryFixturePath = join(fixturesDir, 'geometry.pdf');
    const inheritedRealZeroFixturePath = join(fixturesDir, 'inherited-real-zero.pdf');
    const userUnitScanFixturePath = join(fixturesDir, 'userunit-scan.pdf');
    const jpegParityFixturePath = join(fixturesDir, 'jpeg-parity.pdf');
    const multiPageFixturePath = join(fixturesDir, 'multi-page.pdf');
    const splitTiffFixturePath = join(fixturesDir, 'split-26-pages.pdf');
    const opfsMultiTileFixturePath = join(fixturesDir, 'opfs-multi-tile.pdf');

    await Promise.all([
        buildGeometryFixture(geometryFixturePath),
        buildInheritedRotateRealZeroFixture(inheritedRealZeroFixturePath),
        buildUserUnitScanFixture(userUnitScanFixturePath),
        buildJpegParityFixture(jpegParityFixturePath),
        buildColoredMultiPageFixture(multiPageFixturePath, 3),
        buildColoredMultiPageFixture(splitTiffFixturePath, 26),
        buildOpfsMultiTileFixture(opfsMultiTileFixturePath),
    ]);

    const harnessSourcePath = join(workRootDir, 'imageExportHarness.ts');
    const bundledHarnessPath = join(workRootDir, 'image-export-harness.mjs');
    await writeFile(harnessSourcePath, buildElectronHarnessSource(), 'utf8');

    const runNativeToolCommandPath = join(REPO_ROOT, 'electron', 'native-tools', 'runNativeToolCommand.ts');
    const runNativeCommandPath = join(REPO_ROOT, 'electron', 'native-tools', 'runNativeCommand.ts');
    const pdfRasterHostPath = join(REPO_ROOT, 'electron', 'pdf', 'pdfRasterHost.ts');
    const hostWasmRunnerPath = join(REPO_ROOT, 'packages', 'node-runtime', 'pdfImageCombineHostWasmRunner.ts');
    const atomicReplacePath = join(REPO_ROOT, 'electron', 'utils', 'atomicReplace.ts');

    await copyBuiltImageCombineWorkers(REPO_ROOT, workRootDir);
    await esbuild.build({
        entryPoints: [harnessSourcePath],
        bundle: true,
        platform: 'node',
        format: 'esm',
        outfile: bundledHarnessPath,
        tsconfig: join(REPO_ROOT, 'tsconfig.base.json'),
        define: {__EVB_DESKTOP_WASM_SHA256__: JSON.stringify(readDesktopWasmPins(REPO_ROOT))},
        external: ['electron'],
        plugins: [
            {
                name: 'observe-native-commands',
                setup(build) {
                    build.onResolve({filter: /runNativeToolCommand(\.ts)?$/}, (resolveArgs) => {
                        if (resolveArgs.namespace === 'observe-native-tool') {
                            return {path: runNativeToolCommandPath};
                        }
                        return {path: runNativeToolCommandPath, namespace: 'observe-native-tool'};
                    });
                    build.onLoad({filter: /.*/, namespace: 'observe-native-tool'}, () => ({
                        contents: `
                            import * as actual from ${JSON.stringify(runNativeToolCommandPath)};
                            export * from ${JSON.stringify(runNativeToolCommandPath)};
                            export async function runNativeToolCommand(command, args, options) {
                                globalThis.__evbP209OnNativeCommand?.(command);
                                return actual.runNativeToolCommand(command, args, options);
                            }
                        `,
                        resolveDir: REPO_ROOT,
                        loader: 'js',
                    }));

                    build.onResolve({filter: /runNativeCommand(\.ts)?$/}, (resolveArgs) => {
                        if (resolveArgs.namespace === 'observe-native-cmd') {
                            return {path: runNativeCommandPath};
                        }
                        return {path: runNativeCommandPath, namespace: 'observe-native-cmd'};
                    });
                    build.onLoad({filter: /.*/, namespace: 'observe-native-cmd'}, () => ({
                        contents: `
                            import * as actual from ${JSON.stringify(runNativeCommandPath)};
                            export * from ${JSON.stringify(runNativeCommandPath)};
                            export async function runNativeCommand(command, args, options) {
                                globalThis.__evbP209OnNativeCommand?.(command);
                                return actual.runNativeCommand(command, args, options);
                            }
                        `,
                        resolveDir: REPO_ROOT,
                        loader: 'js',
                    }));

                    build.onResolve({filter: /pdfRasterHost(\.ts)?$/}, (resolveArgs) => {
                        if (resolveArgs.namespace === 'observe-raster-host') {
                            return {path: pdfRasterHostPath};
                        }
                        return {path: pdfRasterHostPath, namespace: 'observe-raster-host'};
                    });
                    build.onLoad({filter: /.*/, namespace: 'observe-raster-host'}, () => ({
                        contents: `
                            import * as actual from ${JSON.stringify(pdfRasterHostPath)};
                            export * from ${JSON.stringify(pdfRasterHostPath)};
                            export async function openPdfRasterJob(options) {
                                const wrappedOptions = {
                                    ...options,
                                    onRendererReady: (info) => {
                                        options?.onRendererReady?.(info);
                                        globalThis.__evbP209OnRasterRenderer?.(info.rendererPid, info.rendererStartTime);
                                        globalThis.__evbP209OnOpenRendererReady?.(info);
                                    },
                                };
                                const job = await actual.openPdfRasterJob(wrappedOptions);
                                globalThis.__evbP209OnRasterRenderer?.(job.rendererPid, job.rendererStartTime);
                                const origRenderPage = job.renderPage.bind(job);
                                return {
                                    ...job,
                                    renderPage: async (request) => {
                                        globalThis.__evbP209OnRenderPageEnter?.(request);
                                        return origRenderPage(request);
                                    },
                                };
                            }
                        `,
                        resolveDir: REPO_ROOT,
                        loader: 'js',
                    }));

                    build.onResolve({filter: /pdfImageCombineHostWasmRunner(\.ts)?$/}, (resolveArgs) => {
                        if (resolveArgs.namespace === 'observe-host-wasm') {
                            return {path: hostWasmRunnerPath};
                        }
                        return {path: hostWasmRunnerPath, namespace: 'observe-host-wasm'};
                    });
                    build.onLoad({filter: /.*/, namespace: 'observe-host-wasm'}, () => ({
                        contents: `
                            import * as actual from ${JSON.stringify(hostWasmRunnerPath)};
                            export * from ${JSON.stringify(hostWasmRunnerPath)};
                            export async function runPdfImageCombineHostConvertImageInWorker(options) {
                                const wrappedOptions = {
                                    ...options,
                                    onTerminationProof: (proof) => {
                                        options?.onTerminationProof?.(proof);
                                        globalThis.__evbP209OnHostConvertWorkerLive?.(options);
                                    },
                                };
                                const result = await actual.runPdfImageCombineHostConvertImageInWorker(wrappedOptions);
                                await globalThis.__evbP209OnHostConvertAfter?.(options);
                                return result;
                            }
                        `,
                        resolveDir: REPO_ROOT,
                        loader: 'js',
                    }));

                    build.onResolve({filter: /atomicReplace(\.ts)?$/}, (resolveArgs) => {
                        if (resolveArgs.namespace === 'observe-atomic-replace') {
                            return {path: atomicReplacePath};
                        }
                        return {path: atomicReplacePath, namespace: 'observe-atomic-replace'};
                    });
                    build.onLoad({filter: /.*/, namespace: 'observe-atomic-replace'}, () => ({
                        contents: `
                            import * as actual from ${JSON.stringify(atomicReplacePath)};
                            export * from ${JSON.stringify(atomicReplacePath)};
                            export async function atomicReplace(source, target) {
                                await actual.atomicReplace(source, target);
                                globalThis.__evbP209OnAtomicReplaceAfter?.(source, target);
                            }
                            export async function moveFileToMissingPath(source, target) {
                                await actual.moveFileToMissingPath(source, target);
                                globalThis.__evbP209OnMoveFileToMissingPathAfter?.(source, target);
                            }
                        `,
                        resolveDir: REPO_ROOT,
                        loader: 'js',
                    }));
                },
            },
        ],
        banner: {
            js: "import { createRequire as __evbCr } from 'node:module'; const require = __evbCr(import.meta.url);",
        },
    });

    const appEntry = prepareAutomationAppEntry({
        destinationRoot: workRootDir,
        mainJs: bundledHarnessPath,
    });

    let command: string;
    let baseArgs: string[];
    if (process.platform === 'darwin') {
        const hidden = prepareSharedMacOSHiddenAppBundle({
            sourceAppPath: join(REPO_ROOT, 'node_modules', 'electron', 'dist', 'Electron.app'),
            rootDir: REPO_ROOT,
        });
        command = hidden.executablePath;
        baseArgs = [];
    } else {
        const electronBin = buildElectronExecutablePath({rootDir: REPO_ROOT});
        if (process.platform === 'linux' && !process.env.DISPLAY) {
            command = 'xvfb-run';
            baseArgs = ['-a', electronBin, '--no-sandbox', '--disable-setuid-sandbox'];
        } else {
            command = electronBin;
            baseArgs = [];
        }
    }

    preparedHarness = {
        workRoot: workRootDir,
        oracleDir,
        outputsDir,
        appPath: appEntry.appPath,
        command,
        baseArgs,
        baseInput: {
            ocgFixtures: OCG_FIXTURE_NAMES.map((name) => ({name, path: join(RASTER_FIXTURES_DIR, name)})),
            policyFixturePath: join(RASTER_FIXTURES_DIR, 'policy.pdf'),
            cropFixturePath: join(RASTER_FIXTURES_DIR, 'crop.pdf'),
            geometryFixturePath,
            inheritedRealZeroFixturePath,
            userUnitScanFixturePath,
            jpegParityFixturePath,
            multiPageFixturePath,
            splitTiffFixturePath,
            opfsMultiTileFixturePath,
        },
    };
    return preparedHarness;
}

async function runHarnessSlice(mode: THarnessMode): Promise<IHarnessOutput> {
    const prep = await ensureHarnessPrepared();
    const sliceRoot = join(prep.workRoot, `slice-${mode}`);
    const sliceOutputDir = join(prep.outputsDir, mode);
    const appStateDir = join(sliceRoot, 'app-state');
    const userDataDir = join(sliceRoot, 'electron-user-data');
    const inputJsonPath = join(sliceRoot, 'harness-input.json');
    const outputJsonPath = join(sliceRoot, 'harness-output.json');
    await Promise.all([mkdir(sliceRoot, {recursive: true}), mkdir(sliceOutputDir, {recursive: true})]);
    const input: IHarnessInput = {
        ...prep.baseInput,
        mode,
        outputDir: sliceOutputDir,
    };
    await writeFile(inputJsonPath, JSON.stringify(input, null, 2), 'utf8');

    const pageOpsPath = resolveNativePageOpsPath();
    const hostCombineWasmPath = tryResolvePdfImageCombineHostWasmPath({projectRoot: REPO_ROOT});
    const run = spawnSync(prep.command, [...prep.baseArgs, `--user-data-dir=${userDataDir}`, prep.appPath], {
        cwd: REPO_ROOT,
        env: {
            ...sanitizeElectronLaunchEnv(process.env),
            EVB_AUTOMATION_NO_FOCUS: '1',
            EVB_AUTOMATION_HIDE_WINDOW: '1',
            EVB_AUTOMATION_USER_DATA_DIR: userDataDir,
            EVB_APP_STATE_DIR: appStateDir,
            ...(pageOpsPath ? {EVB_PDF_PAGE_OPS_PATH: pageOpsPath} : {}),
            ...(hostCombineWasmPath ? {EVB_PDF_IMAGE_COMBINE_HOST_WASM_PATH: hostCombineWasmPath} : {}),
            EVB_P209_HARNESS_INPUT: inputJsonPath,
            EVB_P209_HARNESS_OUTPUT: outputJsonPath,
        },
        encoding: 'utf8',
        timeout: 120_000,
    });
    if (run.status !== 0 || run.error || !existsSync(outputJsonPath)) {
        throw new Error(
            `Hidden Electron Image Export harness (${mode}) failed (status=${run.status}, signal=${run.signal}, error=${run.error?.message ?? 'none'}):\nSTDOUT:\n${run.stdout}\nSTDERR:\n${run.stderr}`,
        );
    }
    return JSON.parse(readFileSync(outputJsonPath, 'utf8')) as IHarnessOutput;
}

beforeAll(async () => {
    await ensureHarnessPrepared();
});

afterAll(async () => {
    if (preparedHarness?.workRoot) {
        await rm(preparedHarness.workRoot, {recursive: true, force: true}).catch(() => undefined);
    }
});

function expectSliceClean(result: IHarnessOutput) {
    expect(result.ok).toBe(true);
    expect(result.pdftoppmInvocations).toBe(0);
    expect(result.nativeToolCommands).not.toContain('pdftoppm');
    expect(result.finalBrokerActive).toBe(0);
    expect(result.finalBrokerQueued).toBe(0);
    expect(result.allRasterRenderersExited).toBe(true);
}

describe('P2-09 hidden-Electron parity: OCG matrix part 1', () => {
    let sliceResult: IHarnessOutput;

    beforeAll(async () => {
        sliceResult = await runHarnessSlice('ocg-matrix-a');
    });

    it('invokes pdftoppm ZERO times and matches pdftoppm pixel-for-pixel on BaseState=ON OCG fixtures', async () => {
        expectSliceClean(sliceResult);
        for (const name of OCG_FIXTURE_NAMES.slice(0, 4)) {
            const exportedPath = sliceResult.ocgOutputs![name]!;
            expect(existsSync(exportedPath)).toBe(true);
            const candidate = decodePngToRgb(new Uint8Array(await readFile(exportedPath)));

            const oraclePpmPath = renderOracleWithPdftoppm(
                join(RASTER_FIXTURES_DIR, name),
                join(preparedHarness!.oracleDir, name.replace(/\.pdf$/u, '')),
            );
            const oracle = parseNetpbmRgb(new Uint8Array(await readFile(oraclePpmPath)));

            assertRgbParityAgainstPoppler(name, candidate, oracle);
        }
    });
});

describe('P2-09 hidden-Electron parity: OCG matrix part 2', () => {
    let sliceResult: IHarnessOutput;

    beforeAll(async () => {
        sliceResult = await runHarnessSlice('ocg-matrix-b');
    });

    it('matches pdftoppm pixel-for-pixel on BaseState=OFF OCG fixtures', async () => {
        expectSliceClean(sliceResult);
        for (const name of OCG_FIXTURE_NAMES.slice(4, 8)) {
            const exportedPath = sliceResult.ocgOutputs![name]!;
            expect(existsSync(exportedPath)).toBe(true);
            const candidate = decodePngToRgb(new Uint8Array(await readFile(exportedPath)));

            const oraclePpmPath = renderOracleWithPdftoppm(
                join(RASTER_FIXTURES_DIR, name),
                join(preparedHarness!.oracleDir, name.replace(/\.pdf$/u, '')),
            );
            const oracle = parseNetpbmRgb(new Uint8Array(await readFile(oraclePpmPath)));

            assertRgbParityAgainstPoppler(name, candidate, oracle);
        }
    });
});

describe('P2-09 hidden-Electron parity: extra OCG and annotation policy', () => {
    let sliceResult: IHarnessOutput;

    beforeAll(async () => {
        sliceResult = await runHarnessSlice('ocg-extra-policy');
    });

    it('matches pdftoppm pixel-for-pixel on the 4 extra OCG fixtures', async () => {
        expectSliceClean(sliceResult);
        for (const name of OCG_FIXTURE_NAMES.slice(8)) {
            const exportedPath = sliceResult.ocgOutputs![name]!;
            expect(existsSync(exportedPath)).toBe(true);
            const candidate = decodePngToRgb(new Uint8Array(await readFile(exportedPath)));

            const oraclePpmPath = renderOracleWithPdftoppm(
                join(RASTER_FIXTURES_DIR, name),
                join(preparedHarness!.oracleDir, name.replace(/\.pdf$/u, '')),
            );
            const oracle = parseNetpbmRgb(new Uint8Array(await readFile(oraclePpmPath)));

            assertRgbParityAgainstPoppler(name, candidate, oracle);
        }
    });

    it('matches pdftoppm on policy.pdf (screen-only & screen+print exported, Hidden & NoView excluded)', async () => {
        const candidate = decodePngToRgb(new Uint8Array(await readFile(sliceResult.policyOutput!)));
        const oraclePpmPath = renderOracleWithPdftoppm(join(RASTER_FIXTURES_DIR, 'policy.pdf'), join(preparedHarness!.oracleDir, 'policy'));
        const oracle = parseNetpbmRgb(new Uint8Array(await readFile(oraclePpmPath)));

        assertRgbParityAgainstPoppler('policy.pdf', candidate, oracle);
        // Verify exact semantic regions in policy.pdf (100x40 pts @ 300 DPI => 417x167 px, origin bottom-left):
        // OCG blue band [0..20, 0..40] visible
        expectDominantColor(sampleRgb(candidate.rgb, candidate.width, candidate.height, 40, 80), 'blue');
        // Screen-only annotation /F 0 [20..40, 0..20] exported (bottom half of image)
        expectDominantColor(sampleRgb(candidate.rgb, candidate.width, candidate.height, 125, 125), 'red');
        // Screen+print annotation /F 4 [45..65, 0..20] exported
        expectDominantColor(sampleRgb(candidate.rgb, candidate.width, candidate.height, 230, 125), 'red');
        // Print-only / NoView annotation /F 36 [70..90, 0..20] excluded (white)
        expectDominantColor(sampleRgb(candidate.rgb, candidate.width, candidate.height, 330, 125), 'light');
    });
});

describe('P2-09 hidden-Electron parity: CropBox, Real /Rotate, inherited rotation, and /UserUnit PNG geometry', () => {
    let sliceResult: IHarnessOutput;

    beforeAll(async () => {
        sliceResult = await runHarnessSlice('crop-geometry-png');
    });

    it('preserves fractional CropBox edges (crop.pdf), Real /Rotate, inherited /Rotate override, and /UserUnit geometry', async () => {
        expectSliceClean(sliceResult);
        // 1. crop.pdf parity against pdftoppm
        const cropCandidate = decodePngToRgb(new Uint8Array(await readFile(sliceResult.cropOutput!)));
        const cropOraclePpm = renderOracleWithPdftoppm(join(RASTER_FIXTURES_DIR, 'crop.pdf'), join(preparedHarness!.oracleDir, 'crop'));
        const cropOracle = parseNetpbmRgb(new Uint8Array(await readFile(cropOraclePpm)));
        assertRgbParityAgainstPoppler('crop.pdf', cropCandidate, cropOracle);

        // 2. Synthetic geometry fixture (3 pages @ 300 DPI)
        const geom = sliceResult.geometryOutputs!;
        expect(geom.png).toHaveLength(3);

        // Page 1: fractional CropBox 120x140 pts @ 300 DPI => 500x584 px, red at first pixel column, blue at last pixel column, no black bleed!
        const p1 = decodePngToRgb(new Uint8Array(await readFile(geom.png[0]!)));
        expect([p1.width, p1.height]).toEqual([500, 584]);
        expectDominantColor(sampleRgb(p1.rgb, p1.width, p1.height, 4, p1.height / 2), 'red');
        expectDominantColor(sampleRgb(p1.rgb, p1.width, p1.height, p1.width - 5, p1.height / 2), 'blue');

        // Page 2: Real /Rotate 90.0 on 200x100 pts @ 300 DPI => upright 417x834 portrait, red at TOP-LEFT!
        const p2 = decodePngToRgb(new Uint8Array(await readFile(geom.png[1]!)));
        expect([p2.width, p2.height]).toEqual([417, 834]);
        expectDominantColor(sampleRgb(p2.rgb, p2.width, p2.height, 40, 40), 'red');
        expectDominantColor(sampleRgb(p2.rgb, p2.width, p2.height, p2.width - 40, p2.height - 40), 'blue');

        // Page 3: /UserUnit 2.5 on 100x80 user units = 250x200 physical pts @ 300 DPI => 1042x834 px!
        const p3 = decodePngToRgb(new Uint8Array(await readFile(geom.png[2]!)));
        expect([p3.width, p3.height]).toEqual([1042, 834]);
        expectDominantColor(sampleRgb(p3.rgb, p3.width, p3.height, 50, 50), 'green');
        expectDominantColor(sampleRgb(p3.rgb, p3.width, p3.height, p3.width - 50, p3.height - 50), 'blue');

        // Inherited Rotate 90 overridden by Real /Rotate 0.0 => landscape 834x417, red top-left!
        const inh = decodePngToRgb(new Uint8Array(await readFile(sliceResult.inheritedRealZeroOutput!)));
        expect([inh.width, inh.height]).toEqual([834, 417]);
        expectDominantColor(sampleRgb(inh.rgb, inh.width, inh.height, 40, 40), 'red');
        expectDominantColor(sampleRgb(inh.rgb, inh.width, inh.height, inh.width - 40, inh.height - 40), 'blue');
    });
});

describe('P2-09 hidden-Electron parity: geometry JPEG, TIFF, and multi-page TIFF outputs', () => {
    let sliceResult: IHarnessOutput;

    beforeAll(async () => {
        sliceResult = await runHarnessSlice('crop-geometry-formats');
    });

    it('exports geometry fixture across JPEG, single-page TIFF, and multi-page TIFF cleanly', () => {
        expectSliceClean(sliceResult);
        const geom = sliceResult.geometryOutputs!;
        expect(geom.jpeg).toHaveLength(3);
        expect(geom.tiff).toHaveLength(3);
        expect(geom.multiTiff).toHaveLength(1);
    });
});

describe('P2-09 hidden-Electron density and D19 JPEG/TIFF codecs', () => {
    let sliceResult: IHarnessOutput;

    beforeAll(async () => {
        sliceResult = await runHarnessSlice('density-codecs');
    });

    it('writes accurate physical DPI density tags on PNG, JPEG, and TIFF verified by independent readers', async () => {
        expectSliceClean(sliceResult);
        const {png, jpeg, tiff, multiTiff} = sliceResult.userUnitOutputs!;
        const expectedDpi = 108;
        const expectedPpm = Math.round(expectedDpi / 0.0254);

        // PNG pHYs + sips
        const pngBytes = new Uint8Array(await readFile(png));
        const pngDecoded = decodePngToRgb(pngBytes);
        expect([pngDecoded.width, pngDecoded.height]).toEqual([600, 600]);
        const phys = parsePngPhysChunk(pngBytes);
        expect(phys).toEqual({xPpm: expectedPpm, yPpm: expectedPpm, unit: 1});
        expect(readImageDpi(pngBytes, '.png')).toBe(expectedDpi);
        const sipsPng = readSipsDpi(png);
        if (sipsPng) {
            expect(Math.round(sipsPng.dpiWidth)).toBe(expectedDpi);
            expect(Math.round(sipsPng.dpiHeight)).toBe(expectedDpi);
        }

        // JPEG JFIF APP0 + sips
        const jpegBytes = new Uint8Array(await readFile(jpeg));
        const jpegParsed = parseJpegDqtAndSampling(jpegBytes);
        expect(jpegParsed.jfif).toEqual({units: 1, xDensity: expectedDpi, yDensity: expectedDpi});
        expect(readJpegJfifDensity(jpegBytes)).toEqual({xDpi: expectedDpi, yDpi: expectedDpi});
        const sipsJpeg = readSipsDpi(jpeg);
        if (sipsJpeg) {
            expect(Math.round(sipsJpeg.dpiWidth)).toBe(expectedDpi);
            expect(Math.round(sipsJpeg.dpiHeight)).toBe(expectedDpi);
        }

        // Single-page and multi-page TIFF tags 282, 283, 296 + tiffinfo + sips
        for (const tiffPath of [tiff, multiTiff]) {
            const tiffBytes = new Uint8Array(await readFile(tiffPath));
            const ifds = UTIF.decode(tiffBytes);
            expect(ifds).toHaveLength(1);
            const ifd = ifds[0]!;
            expect((ifd.t296 as number[] | undefined)?.[0]).toBe(2); // ResolutionUnit = inch
            expect(readTiffResolutionDpi(tiffBytes)).toEqual({xDpi: expectedDpi, yDpi: expectedDpi});
            const sipsTiff = readSipsDpi(tiffPath);
            if (sipsTiff) {
                expect(Math.round(sipsTiff.dpiWidth)).toBe(expectedDpi);
                expect(Math.round(sipsTiff.dpiHeight)).toBe(expectedDpi);
            }
            const tiffInfo = tryReadTiffInfo(tiffPath);
            if (tiffInfo !== null) {
                expect(tiffInfo).toMatch(/Resolution:\s*108,\s*108\s+pixels\/inch/u);
            }
        }
    });

    it('matches Poppler JPEG DQT tables and chroma sampling exactly (D19) and produces Deflate RGB TIFFs matching PNG pixels', async () => {
        // JPEG DQT & SOF0 sampling parity vs direct Poppler `pdftoppm -jpeg`
        const candidateJpeg = new Uint8Array(await readFile(sliceResult.jpegParityOutput!));
        const oracleJpegPath = renderOracleWithPdftoppm(
            preparedHarness!.baseInput.jpegParityFixturePath,
            join(preparedHarness!.oracleDir, 'jpeg-parity'),
            300,
            'jpeg',
        );
        const oracleJpeg = new Uint8Array(await readFile(oracleJpegPath));

        const candParsed = parseJpegDqtAndSampling(candidateJpeg);
        const oracleParsed = parseJpegDqtAndSampling(oracleJpeg);

        expect(candParsed.dqtTables.size).toBeGreaterThanOrEqual(2);
        expect(candParsed.dqtTables.size).toBe(oracleParsed.dqtTables.size);
        for (const [tableId, oracleTable] of oracleParsed.dqtTables) {
            expect(candParsed.dqtTables.get(tableId)).toEqual(oracleTable);
        }
        expect(candParsed.sof0Components.map(({hSampling, vSampling, qTableId}) => ({hSampling, vSampling, qTableId}))).toEqual(
            oracleParsed.sof0Components.map(({hSampling, vSampling, qTableId}) => ({hSampling, vSampling, qTableId})),
        );

        // TIFF compression 8 (Deflate), photometric 2 (RGB), lossless decoded rows matching PNG, valid strips/IFDs in tiffinfo
        const {png, tiff, multiTiff} = sliceResult.userUnitOutputs!;
        const refPng = decodePngToRgb(new Uint8Array(await readFile(png)));
        for (const tiffPath of [tiff, multiTiff]) {
            const tiffBytes = new Uint8Array(await readFile(tiffPath));
            const ifds = UTIF.decode(tiffBytes);
            expect(ifds).toHaveLength(1);
            const ifd = ifds[0]!;
            expect((ifd.t259 as number[] | undefined)?.[0]).toBe(8); // Compression = Deflate (Adobe Deflate)
            expect((ifd.t262 as number[] | undefined)?.[0]).toBe(2); // PhotometricInterpretation = RGB
            UTIF.decodeImage(tiffBytes, ifd);
            const rgba = UTIF.toRGBA8(ifd);
            expect([ifd.width, ifd.height]).toEqual([refPng.width, refPng.height]);
            let mismatchedChannels = 0;
            for (let s = 0, d = 0; d < refPng.rgb.length; s += 4, d += 3) {
                if (rgba[s] !== refPng.rgb[d] || rgba[s + 1] !== refPng.rgb[d + 1] || rgba[s + 2] !== refPng.rgb[d + 2]) {
                    mismatchedChannels += 1;
                }
            }
            expect(mismatchedChannels).toBe(0);
            const tiffInfo = tryReadTiffInfo(tiffPath);
            if (tiffInfo !== null) {
                expect(tiffInfo).toMatch(/Compression Scheme:\s*(AdobeDeflate|Deflate)/u);
                expect(tiffInfo).toMatch(/Photometric Interpretation:\s*RGB color/u);
            }
        }
    });

});

describe('P2-09 hidden-Electron IPC export dialog', () => {
    let sliceResult: IHarnessOutput;

    beforeAll(async () => {
        sliceResult = await runHarnessSlice('ipc-dialog');
    });

    it('completes single and multi-page PNG, JPEG, and multi-page TIFF through the normal IPC export dialog with 0 pdftoppm calls', async () => {
        expectSliceClean(sliceResult);
        const dialogExports = sliceResult.dialogExports!;
        expect(dialogExports.singlePng).toHaveLength(1);
        expect(dialogExports.multiPng).toHaveLength(3);
        expect(dialogExports.multiJpeg).toHaveLength(3);
        expect(dialogExports.multiPageTiff).toHaveLength(1);

        for (const p of [
            ...dialogExports.singlePng,
            ...dialogExports.multiPng,
            ...dialogExports.multiJpeg,
            ...dialogExports.multiPageTiff,
        ]) {
            expect(existsSync(p)).toBe(true);
        }
        const multiTiffIfds = UTIF.decode(new Uint8Array(await readFile(dialogExports.multiPageTiff[0]!)));
        expect(multiTiffIfds).toHaveLength(3);
        expect(sliceResult.pdftoppmInvocations).toBe(0);
    });
});

describe('P2-09 hidden-Electron multi-window selections, collisions, rollback, and short write', () => {
    let sliceResult: IHarnessOutput;

    beforeAll(async () => {
        sliceResult = await runHarnessSlice('resilience-core');
    });

    it('handles multi-window repeated selections, suffix collisions, rollback, and short write cleanly', () => {
        expectSliceClean(sliceResult);
        // Multi-window repeated/unsorted selection [7, 1, 6, 2, 7, 5, 3, 4, 2] -> 7 normalized pages across 2 PNG windows
        expect(sliceResult.repeatedSelectionOutputs!).toHaveLength(7);
        for (const p of sliceResult.repeatedSelectionOutputs!) {
            expect(existsSync(p)).toBe(true);
        }

        // Suffix collision preserves existing file and writes -001-1
        expect(sliceResult.suffixCollision!.existingAfter).toBe(sliceResult.suffixCollision!.existingBefore);
        expect(sliceResult.suffixCollision!.exportedPaths).toHaveLength(3);
        expect(sliceResult.suffixCollision!.exportedPaths[0]).toMatch(/-001-1\.png$/u);

        // Rollback restores pre-existing bytes cleanly
        expect(sliceResult.rollbackResult).toEqual({
            rejected: true,
            originalRestored: true,
            brokerActiveAfter: 0,
        });

        // Short write (truncated encoded output) rejects before publication and returns broker to 0
        expect(sliceResult.shortWriteResult).toEqual({
            rejected: true,
            targetExists: false,
            brokerActiveAfter: 0,
        });
    });
});

describe('P2-09 hidden-Electron second-window failure rollback and classic-TIFF split', () => {
    let sliceResult: IHarnessOutput;

    beforeAll(async () => {
        sliceResult = await runHarnessSlice('resilience-tiff-split');
    });

    it('handles second-window failure rollback and 26-page TIFF split cleanly', async () => {
        expectSliceClean(sliceResult);
        // Second-window failure rolls back window 1 and leaves zero published files, broker at 0
        expect(sliceResult.secondWindowFailure).toEqual({
            rejected: true,
            publishedFilesCount: 0,
            brokerActiveAfter: 0,
        });

        // 26-page multi-page TIFF splits deterministically across 25-page window boundary
        expect(sliceResult.splitTiffOutputs!).toHaveLength(2);
        expect(sliceResult.splitTiffOutputs![0]).toMatch(/-part-001\.tiff$/u);
        expect(sliceResult.splitTiffOutputs![1]).toMatch(/-part-002\.tiff$/u);
        expect(UTIF.decode(new Uint8Array(await readFile(sliceResult.splitTiffOutputs![0]!)))).toHaveLength(25);
        expect(UTIF.decode(new Uint8Array(await readFile(sliceResult.splitTiffOutputs![1]!)))).toHaveLength(1);
    });
});

describe('P2-09 hidden-Electron K1 abort matrix', () => {
    let sliceResult: IHarnessOutput;

    beforeAll(async () => {
        sliceResult = await runHarnessSlice('k1-aborts');
    });

    it('returns broker to baseline and proves renderer exit on real in-flight K1 aborts at open, tile render, confirmed OPFS spool, download, encode, publish, and second-window publish', () => {
        expectSliceClean(sliceResult);
        expect(sliceResult.k1Aborts!.opfsSpoolBytesObserved).toBeGreaterThanOrEqual(1024 * 1024);
        expect(sliceResult.k1Aborts).toMatchObject({
            openRendererLaunched: true,
            openAborted: true,
            openBrokerActive: 0,
            renderTileDispatched: true,
            renderAborted: true,
            renderBrokerActive: 0,
            opfsActivityConfirmed: true,
            opfsDownloadStarted: false,
            opfsAborted: true,
            opfsBrokerActive: 0,
            opfsBrokerQueued: 0,
            opfsJobDirRemoved: true,
            opfsScratchLeaks: 0,
            opfsTargetExists: false,
            downloadStarted: true,
            downloadAborted: true,
            downloadBrokerActive: 0,
            encodeWorkerLive: true,
            encodeAborted: true,
            encodeBrokerActive: 0,
            publishReplacedBeforeAbort: true,
            publishAborted: true,
            publishBrokerActive: 0,
            publishOriginalRestored: true,
            secondWindowPromotedBeforeAbort: 6,
            secondWindowPublishAborted: true,
            secondWindowPublishFilesCount: 0,
            secondWindowPublishBrokerActive: 0,
        });
    });
});
