import {execFileSync, spawnSync} from 'node:child_process';
import {existsSync} from 'node:fs';
import {mkdir, mkdtemp, readFile, rm, writeFile} from 'node:fs/promises';
import {join} from 'node:path';
import {createCanvas} from '@napi-rs/canvas';
import esbuild from 'esbuild';
import {readDesktopWasmPins} from '@scripts/desktopWasmManifest.mjs';
import {copyBuiltImageCombineWorkers} from '@tests/helpers/stageImageCombineWorkers';
import {PDFDocument, PDFName, PDFNumber, PDFString, StandardFonts, rgb} from 'pdf-lib';
import * as pdfjsLib from 'pdfjs-dist/legacy/build/pdf.mjs';
import {afterAll, beforeAll, describe, expect, it} from 'vitest';
import {parsePnmHeader} from '@ocr-core/ppmRaster';
import {resolvePdfPhysicalPageSize} from '@pdf-core/popplerPageGeometry';
import {resolveNativePageOpsPath} from '@electron/features/page-ops/public/nativePageOpsPath';
import {tryResolvePdfImageCombineHostWasmPath} from '@node-runtime/pdfImageCombineHostWasmRunner';
import {runDesktopPageOpsWasm} from '@electron/native-tools/pdfPageOpsWorkerClient';
import {readPdfPageSizeChunks} from '@evb/scan-cleanup/core/pdfPageSizes';
import {resolveExternalPdfOracle} from '@tests/helpers/externalPdfOracle';
import {
    buildElectronExecutablePath,
    prepareAutomationAppEntry,
    prepareSharedMacOSHiddenAppBundle,
    sanitizeElectronLaunchEnv,
} from '@scripts/electron-run/electronRunLaunchConfig';

const REPO_ROOT = join(import.meta.dirname, '..', '..', '..');
const HARNESS_ENTRY = join(REPO_ROOT, 'tests', 'integration', 'native', 'optimizePdfRasterCutoverHarness.ts');

interface IRgbColor {
    r: number;
    g: number;
    b: number;
}

interface IRunStats {
    outcome: string;
    originalBytes: number | null;
    optimizedBytes: number | null;
    optimizedPages: number | null;
    pageCount: number | null;
    outputExists: boolean;
    outputSize: number | null;
    durationMs: number;
    rasterWindowsCreated: number;
    pdftoppmInvocations: number;
    exclusiveFromSiblingViewer: boolean;
    allRasterRenderersExited: boolean;
    brokerActiveAfter: number;
    progressPhases: string[];
}

interface IHarnessOutput {
    ok: boolean;
    siblingPid: number;
    finalBrokerActive: number;
    cases: Array<{
        id: string;
        preset: string;
        candidate: IRunStats;
    }>;
    cancelResult?: {
        cancelTriggered: boolean;
        rejectedName: string | null;
        outputExists: boolean;
        rasterWindowsCreated: number;
        pdftoppmInvocations: number;
        allRasterRenderersExited: boolean;
        brokerActiveAfter: number;
    };
}

function makeNoisyJpegBuffer(widthPx: number, heightPx: number, seedInit = 0x12345678, baseColor: [number, number, number] = [210, 210, 210]) {
    const canvas = createCanvas(widthPx, heightPx);
    const ctx = canvas.getContext('2d');
    const img = ctx.createImageData(widthPx, heightPx);
    let seed = seedInit >>> 0;
    for (let i = 0; i < img.data.length; i += 4) {
        seed = (seed * 1664525 + 1013904223) >>> 0;
        img.data[i] = Math.min(255, Math.max(0, baseColor[0] + ((seed & 31) - 15)));
        img.data[i + 1] = Math.min(255, Math.max(0, baseColor[1] + (((seed >>> 8) & 31) - 15)));
        img.data[i + 2] = Math.min(255, Math.max(0, baseColor[2] + (((seed >>> 16) & 31) - 15)));
        img.data[i + 3] = 255;
    }
    ctx.putImageData(img, 0, 0);
    return canvas.toBuffer('image/jpeg', 100);
}

/**
 * Builds a noisy scan image with an asymmetric colored marker baked into the
 * image itself (so replace-page-images sees a pure-image scanned page with no
 * separate vector paths, guaranteeing raster replacement runs).
 */
function makeNoisyScanWithCornerMark(
    widthPx: number,
    heightPx: number,
    mark: {xFrac: number; yFrac: number; wFrac: number; hFrac: number; color: string},
    seedInit: number,
    extraStripe?: {xFrac: number; yFrac: number; wFrac: number; hFrac: number; color: string},
) {
    const canvas = createCanvas(widthPx, heightPx);
    const ctx = canvas.getContext('2d');
    const img = ctx.createImageData(widthPx, heightPx);
    let seed = seedInit >>> 0;
    for (let i = 0; i < img.data.length; i += 4) {
        seed = (seed * 1664525 + 1013904223) >>> 0;
        img.data[i] = 225 + (seed & 23);
        img.data[i + 1] = 225 + ((seed >>> 8) & 23);
        img.data[i + 2] = 225 + ((seed >>> 16) & 23);
        img.data[i + 3] = 255;
    }
    ctx.putImageData(img, 0, 0);
    if (extraStripe) {
        ctx.fillStyle = extraStripe.color;
        ctx.fillRect(
            Math.round(extraStripe.xFrac * widthPx),
            Math.round(extraStripe.yFrac * heightPx),
            Math.round(extraStripe.wFrac * widthPx),
            Math.round(extraStripe.hFrac * heightPx),
        );
    }
    ctx.fillStyle = mark.color;
    ctx.fillRect(
        Math.round(mark.xFrac * widthPx),
        Math.round(mark.yFrac * heightPx),
        Math.round(mark.wFrac * widthPx),
        Math.round(mark.hFrac * heightPx),
    );
    return canvas.toBuffer('image/jpeg', 100);
}

async function buildGeometryAndAnnotationFixture(outputPath: string) {
    const pdf = await PDFDocument.create();
    const font = await pdf.embedFont(StandardFonts.Helvetica);

    // Page 1: UserUnit=2 (200x200 raw => 400x400 physical pts), pure scanned image with red top-left mark,
    // PLUS a live Text annotation AND a bright green Square annotation with appearance stream!
    // Optimize MUST keep both annotations live once and MUST NOT bake the green square into the raster!
    {
        const page = pdf.addPage([200, 200]);
        page.node.set(PDFName.of('UserUnit'), PDFNumber.of(2));
        const scan = await pdf.embedJpg(
            makeNoisyScanWithCornerMark(1200, 1200, {xFrac: 0.05, yFrac: 0.05, wFrac: 0.25, hFrac: 0.25, color: '#dc1414'}, 0x1111),
        );
        page.drawImage(scan, {x: 0, y: 0, width: 200, height: 200});
        const greenAp = pdf.context.register(
            pdf.context.stream('q 0.05 0.85 0.1 rg 0 0 50 50 re f Q', {
                Type: PDFName.of('XObject'),
                Subtype: PDFName.of('Form'),
                BBox: [0, 0, 50, 50],
            }),
        );
        const textAnnot = pdf.context.register(
            pdf.context.obj({
                Type: PDFName.of('Annot'),
                Subtype: PDFName.of('Text'),
                Rect: [15, 15, 35, 35],
                Contents: PDFString.of('Preserved W05 live note'),
            }),
        );
        const squareAnnot = pdf.context.register(
            pdf.context.obj({
                Type: PDFName.of('Annot'),
                Subtype: PDFName.of('Square'),
                Rect: [130, 15, 180, 65],
                F: 4,
                AP: {N: greenAp},
                Contents: PDFString.of('Unbaked green stamp'),
            }),
        );
        page.node.set(PDFName.of('Annots'), pdf.context.obj([textAnnot, squareAnnot]));
    }

    // Page 2: Negative MediaBox [-100,-50,200,250] (300x300), inset CropBox [-64,-14,164,178] (228x192), Rotate=90 => 192x228 physical.
    // Blue mark placed in raw bottom-left of CropBox => lands in TOP-LEFT of 90-degree rotated upright view!
    {
        const page = pdf.addPage([300, 300]);
        page.setMediaBox(-100, -50, 300, 300);
        page.setCropBox(-64, -14, 228, 192);
        page.node.set(PDFName.of('Rotate'), PDFNumber.of(90));
        // Canvas y=0 is top (raw y=178), canvas y=1 is bottom (raw y=-14).
        // So raw bottom-left (x=-64..-10, y=-14..40) is canvas bottom-left (xFrac=0..0.24, yFrac=0.72..1.0).
        const scan = await pdf.embedJpg(
            makeNoisyScanWithCornerMark(912, 768, {xFrac: 0.0, yFrac: 0.72, wFrac: 0.25, hFrac: 0.28, color: '#1420dc'}, 0x2222),
        );
        page.drawImage(scan, {x: -64, y: -14, width: 228, height: 192});
    }

    // Page 3: Disjoint CropBox [250,250,400,400] on MediaBox [0,0,200,200] => falls back to MediaBox 200x200 with green center mark.
    {
        const page = pdf.addPage([200, 200]);
        page.setCropBox(250, 250, 150, 150);
        const scan = await pdf.embedJpg(
            makeNoisyScanWithCornerMark(800, 800, {xFrac: 0.3, yFrac: 0.3, wFrac: 0.4, hFrac: 0.4, color: '#14b41e'}, 0x3333),
        );
        page.drawImage(scan, {x: 0, y: 0, width: 200, height: 200});
    }

    // Page 4: Real /Rotate 90.0 (placeholder 4500 patched in-place) on MediaBox [0,0,200,100] => upright 100x200 portrait.
    // Red mark at raw bottom-left => lands in TOP-LEFT of rotated upright portrait!
    {
        const page = pdf.addPage([200, 100]);
        page.node.set(PDFName.of('Rotate'), PDFNumber.of(4500));
        const scan = await pdf.embedJpg(
            makeNoisyScanWithCornerMark(800, 400, {xFrac: 0.0, yFrac: 0.55, wFrac: 0.25, hFrac: 0.45, color: '#dc1414'}, 0x4444),
        );
        page.drawImage(scan, {x: 0, y: 0, width: 200, height: 100});
    }

    // Page 5: Fractional CropBox [20.5, 30.5, 140.5, 170.5] (120x140) on MediaBox [0,0,200,200].
    // Black off-crop stripe in x=0..19 MUST NOT bleed into cropped left edge; green mark inside top-left of CropBox!
    {
        const page = pdf.addPage([200, 200]);
        page.setCropBox(20.5, 30.5, 120, 140);
        const scan = await pdf.embedJpg(
            makeNoisyScanWithCornerMark(
                800,
                800,
                {xFrac: 0.11, yFrac: 0.15, wFrac: 0.2, hFrac: 0.2, color: '#14b41e'},
                0x5555,
                {xFrac: 0.0, yFrac: 0.0, wFrac: 0.095, hFrac: 1.0, color: '#000000'},
            ),
        );
        page.drawImage(scan, {x: 0, y: 0, width: 200, height: 200});
    }

    // Page 6: Cropped page with visible text both inside and outside CropBox + embedded noisy photo.
    // replace-page-images MUST refuse to flatten visible text (preserving cropped-off text too!),
    // while recompress-images shrinks the embedded photo cleanly.
    {
        const page = pdf.addPage([300, 200]);
        page.setCropBox(0, 0, 180, 200);
        const photo = await pdf.embedJpg(makeNoisyJpegBuffer(800, 600, 0x6666));
        page.drawImage(photo, {x: 10, y: 10, width: 120, height: 90});
        page.drawText('VISIBLE_CROP_TEXT', {x: 15, y: 150, size: 10, font, color: rgb(0.1, 0.1, 0.1)});
        page.drawText('CROPPED_OFF_TEXT', {x: 190, y: 150, size: 8, font, color: rgb(0.1, 0.1, 0.1)});
    }

    const rawBytes = await pdf.save({useObjectStreams: false});
    const buffer = Buffer.from(rawBytes);
    const placeholder = Buffer.from('/Rotate 4500', 'ascii');
    const replacement = Buffer.from('/Rotate 90.0', 'ascii');
    const offset = buffer.indexOf(placeholder);
    expect(offset).toBeGreaterThan(-1);
    replacement.copy(buffer, offset);
    await writeFile(outputPath, buffer);
}

async function buildInheritedRotateRealZeroFixture(outputPath: string) {
    const pdf = await PDFDocument.create();
    pdf.catalog.Pages().set(PDFName.of('Rotate'), PDFNumber.of(90));
    const page = pdf.addPage([200, 100]);
    // Leaf Real /Rotate 0.0 overrides inherited integer 90 => canonical upright 200x100 landscape.
    page.node.set(PDFName.of('Rotate'), PDFNumber.of(450));
    const scan = await pdf.embedJpg(
        makeNoisyScanWithCornerMark(800, 400, {xFrac: 0.05, yFrac: 0.05, wFrac: 0.25, hFrac: 0.4, color: '#dc1414'}, 0x7777),
    );
    page.drawImage(scan, {x: 0, y: 0, width: 200, height: 100});

    const rawBytes = await pdf.save({useObjectStreams: false});
    const buffer = Buffer.from(rawBytes);
    const placeholder = Buffer.from('/Rotate 450', 'ascii');
    const replacement = Buffer.from('/Rotate 0.0', 'ascii');
    const offset = buffer.indexOf(placeholder);
    expect(offset).toBeGreaterThan(-1);
    replacement.copy(buffer, offset);
    await writeFile(outputPath, buffer);
}

/**
 * Builds a 2-page fixture mixing one host-eligible page with one page exceeding
 * the 40,000 px Optimize dimension cap (7500x10 pt at UserUnit=2 => 41,667x56 px at
 * 200 DPI) plus a live annotation on the oversized page so Optimize replaces page 1
 * on `pdfRasterHost` and skips page 2 keeping its original content and annotation
 * intact with ZERO `pdftoppm` invocations.
 */
async function buildMixedHostAndFallbackFixture(outputPath: string) {
    const pdf = await PDFDocument.create();

    const page1 = pdf.addPage([200, 200]);
    const scan1 = await pdf.embedJpg(
        makeNoisyScanWithCornerMark(1200, 1200, {xFrac: 0.05, yFrac: 0.05, wFrac: 0.25, hFrac: 0.25, color: '#dc1414'}, 0x8888),
    );
    page1.drawImage(scan1, {x: 0, y: 0, width: 200, height: 200});

    const page2 = pdf.addPage([7500, 10]);
    page2.node.set(PDFName.of('UserUnit'), PDFNumber.of(2));
    const scan2 = await pdf.embedJpg(makeNoisyJpegBuffer(400, 16, 0x9999));
    page2.drawImage(scan2, {x: 0, y: 0, width: 7500, height: 10});
    const keptAnnot = pdf.context.register(
        pdf.context.obj({
            Type: PDFName.of('Annot'),
            Subtype: PDFName.of('Text'),
            Rect: [10, 1, 20, 9],
            Contents: PDFString.of('Kept annotation on oversized skipped page'),
        }),
    );
    page2.node.set(PDFName.of('Annots'), pdf.context.obj([keptAnnot]));

    await writeFile(outputPath, await pdf.save({useObjectStreams: false}));
}

function renderPdfPageWithPdftoppm(
    pdfPath: string,
    pageNumber: number,
    outPrefix: string,
    dpi = 72,
    hideAnnotations = true,
    useCropBox = true,
) {
    const pdftoppm = resolveExternalPdfOracle('pdftoppm');
    const args = [
        ...(useCropBox ? ['-cropbox'] : []),
        '-r',
        String(dpi),
        ...(hideAnnotations ? ['-hide-annotations'] : []),
        '-f',
        String(pageNumber),
        '-l',
        String(pageNumber),
        '-singlefile',
        pdfPath,
        outPrefix,
    ];
    execFileSync(pdftoppm, args);
    return `${outPrefix}.ppm`;
}

function parseNetpbm(bytes: Uint8Array) {
    const header = parsePnmHeader(bytes);
    if (!header) {
        throw new Error('Failed to parse binary Netpbm header');
    }
    const sample = (x: number, y: number): IRgbColor => {
        const px = Math.max(0, Math.min(header.width - 1, Math.floor(x)));
        const py = Math.max(0, Math.min(header.height - 1, Math.floor(y)));
        const offset = header.headerBytes + (py * header.width + px) * header.channels;
        if (header.channels === 1) {
            const v = bytes[offset]!;
            return {r: v, g: v, b: v};
        }
        return {r: bytes[offset]!, g: bytes[offset + 1]!, b: bytes[offset + 2]!};
    };
    return {header, sample};
}

function computePnmMae(a: Uint8Array, b: Uint8Array) {
    const pa = parseNetpbm(a);
    const pb = parseNetpbm(b);
    expect(pa.header.width).toBe(pb.header.width);
    expect(pa.header.height).toBe(pb.header.height);
    expect(pa.header.channels).toBe(pb.header.channels);
    let sum = 0;
    for (let i = 0; i < pa.header.pixelBytes; i += 1) {
        sum += Math.abs(a[pa.header.headerBytes + i]! - b[pb.header.headerBytes + i]!);
    }
    return sum / pa.header.pixelBytes;
}

function expectDominantColor(sample: IRgbColor, target: 'red' | 'blue' | 'green' | 'light') {
    if (target === 'red') {
        expect(sample.r).toBeGreaterThan(170);
        expect(sample.g).toBeLessThan(90);
        expect(sample.b).toBeLessThan(90);
    } else if (target === 'blue') {
        expect(sample.b).toBeGreaterThan(170);
        expect(sample.r).toBeLessThan(90);
        expect(sample.g).toBeLessThan(90);
    } else if (target === 'green') {
        expect(sample.g).toBeGreaterThan(150);
        expect(sample.r).toBeLessThan(90);
        expect(sample.b).toBeLessThan(90);
    } else {
        expect(sample.r).toBeGreaterThan(190);
        expect(sample.g).toBeGreaterThan(190);
        expect(sample.b).toBeGreaterThan(190);
    }
}

async function readAllPageSizes(pdfPath: string, tempDir: string) {
    const pageOps = resolveNativePageOpsPath()!;
    const pages = [];
    for await (const chunk of readPdfPageSizeChunks(pdfPath, {
        pdfPageOpsBinary: pageOps,
        tempDir,
        nativeMetadataOnly: true,
        log: () => undefined,
        runPageOps: runDesktopPageOpsWasm,
    })) {
        pages.push(...chunk.pages);
    }
    return pages;
}

function extractTextWithPdftotext(pdfPath: string) {
    return execFileSync(resolveExternalPdfOracle('pdftotext'), [pdfPath, '-'], {
        encoding: 'utf8',
    });
}

function listPdfImages(pdfPath: string) {
    const stdout = execFileSync(resolveExternalPdfOracle('pdfimages'), ['-list', pdfPath], {
        encoding: 'utf8',
    });
    return stdout
        .split('\n')
        .filter((line) => /^\s*\d+\s+\d+\s+image\s/u.test(line))
        .map((line) => {
            const fields = line.trim().split(/\s+/u);
            return {
                page: Number(fields[0]),
                width: Number(fields[3]),
                height: Number(fields[4]),
                color: fields[5] ?? '',
                comp: Number(fields[6]),
                bpc: Number(fields[7]),
                enc: fields[8] ?? '',
            };
        });
}

interface IPreparedOptimizeHarness {
    workRoot: string;
    outputsDir: string;
    geometryFixturePath: string;
    inheritedRealZeroPath: string;
    mixedFallbackFixturePath: string;
    appPath: string;
    command: string;
    baseArgs: string[];
    pageOpsPath: string | null;
    hostCombineWasmPath: string;
}

let preparedOptimizeHarness: IPreparedOptimizeHarness | null = null;
let workRoot = '';
let outputsDir = '';

const TYPESET_PHOTO_FIXTURE = join(REPO_ROOT, 'tests', 'fixtures', 'optimize-typeset-photo.pdf');
const SEARCHABLE_CCITT_FIXTURE = join(REPO_ROOT, 'tests', 'fixtures', 'optimize-searchable-ccitt.pdf');
const NOLDEKE_SCAN_FIXTURE = join(REPO_ROOT, 'landing', 'recorder', 'documents', 'noldeke-1880-raw-scan.pdf');

async function ensureOptimizeHarnessPrepared(): Promise<IPreparedOptimizeHarness> {
    if (preparedOptimizeHarness) {
        return preparedOptimizeHarness;
    }
    if (!existsSync(join(REPO_ROOT, 'dist-electron', 'pdf-raster', 'entry.js'))) {
        execFileSync(process.platform === 'win32' ? 'pnpm.cmd' : 'pnpm', ['run', 'build:electron'], {
            cwd: REPO_ROOT,
            stdio: 'inherit',
        });
    }

    const devkitTmp = join(REPO_ROOT, '.devkit', 'tmp');
    await mkdir(devkitTmp, {recursive: true});
    workRoot = await mkdtemp(join(devkitTmp, 'w05-opt-cutover-'));
    const fixturesDir = join(workRoot, 'fixtures');
    outputsDir = join(workRoot, 'outputs');
    await mkdir(fixturesDir, {recursive: true});
    await mkdir(outputsDir, {recursive: true});

    const geometryFixturePath = join(fixturesDir, 'optimize-geometry-annots.pdf');
    const inheritedRealZeroPath = join(fixturesDir, 'optimize-inherited-rot90-real0.pdf');
    const mixedFallbackFixturePath = join(fixturesDir, 'optimize-mixed-host-fallback.pdf');
    await Promise.all([
        buildGeometryAndAnnotationFixture(geometryFixturePath),
        buildInheritedRotateRealZeroFixture(inheritedRealZeroPath),
        buildMixedHostAndFallbackFixture(mixedFallbackFixturePath),
    ]);

    const bundledHarnessPath = join(workRoot, 'harness-main.mjs');
    const runNativeToolCommandPath = join(REPO_ROOT, 'electron', 'native-tools', 'runNativeToolCommand.ts');
    await copyBuiltImageCombineWorkers(REPO_ROOT, workRoot);
    await esbuild.build({
        entryPoints: [HARNESS_ENTRY],
        bundle: true,
        platform: 'node',
        format: 'esm',
        outfile: bundledHarnessPath,
        tsconfig: join(REPO_ROOT, 'tsconfig.base.json'),
        define: {__EVB_DESKTOP_WASM_SHA256__: JSON.stringify(readDesktopWasmPins(REPO_ROOT))},
        external: ['electron'],
        plugins: [
            {
                name: 'observe-optimize-pdftoppm',
                setup(build) {
                    build.onResolve({filter: /runNativeToolCommand(\.ts)?$/}, (resolveArgs) => {
                        if (resolveArgs.namespace === 'observe-pdftoppm') {
                            return {path: runNativeToolCommandPath};
                        }
                        return {path: runNativeToolCommandPath, namespace: 'observe-pdftoppm'};
                    });
                    build.onLoad({filter: /.*/, namespace: 'observe-pdftoppm'}, () => ({
                        contents: `
                            import * as actual from ${JSON.stringify(runNativeToolCommandPath)};
                            export * from ${JSON.stringify(runNativeToolCommandPath)};
                            export async function runNativeToolCommand(command, args, options) {
                                globalThis.__evbOptimizeHarnessOnNativeToolCommand?.(command, args, options);
                                return actual.runNativeToolCommand(command, args, options);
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
        destinationRoot: workRoot,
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

    const pageOpsPath = resolveNativePageOpsPath();
    const hostCombineWasmPath = tryResolvePdfImageCombineHostWasmPath({projectRoot: REPO_ROOT});
    if (!hostCombineWasmPath) {
        throw new Error('Missing evb-pdf-image-combine-host.wasm; run node scripts/ensure-wasm-artifacts.mjs first');
    }

    preparedOptimizeHarness = {
        workRoot,
        outputsDir,
        geometryFixturePath,
        inheritedRealZeroPath,
        mixedFallbackFixturePath,
        appPath: appEntry.appPath,
        command,
        baseArgs,
        pageOpsPath,
        hostCombineWasmPath,
    };
    return preparedOptimizeHarness;
}

async function runOptimizeHarnessSlice(
    sliceName: string,
    inputSpec: {
        outputDir: string;
        cases: Array<{
            id: string;
            inputPath: string;
            outputPath: string;
            preset: 'balancedScanned' | 'smallScanned' | 'blackAndWhite';
            settings?: Record<string, unknown>;
        }>;
        cancelCase?: {inputPath: string; outputPath: string; preset: 'balancedScanned' | 'smallScanned' | 'blackAndWhite'};
    },
): Promise<IHarnessOutput> {
    const prep = await ensureOptimizeHarnessPrepared();
    const sliceDir = join(prep.workRoot, `slice-${sliceName}`);
    const appStateDir = join(sliceDir, 'app-state');
    const userDataDir = join(sliceDir, 'electron-user-data');
    await mkdir(appStateDir, {recursive: true});

    const inputJsonPath = join(sliceDir, 'input.json');
    const outputJsonPath = join(sliceDir, 'output.json');
    await writeFile(inputJsonPath, JSON.stringify(inputSpec), 'utf8');

    const run = spawnSync(prep.command, [...prep.baseArgs, `--user-data-dir=${userDataDir}`, prep.appPath], {
        cwd: REPO_ROOT,
        env: {
            ...sanitizeElectronLaunchEnv(process.env),
            EVB_AUTOMATION_NO_FOCUS: '1',
            EVB_AUTOMATION_HIDE_WINDOW: '1',
            EVB_APP_STATE_DIR: appStateDir,
            EVB_PDF_IMAGE_COMBINE_ENABLE: '1',
            // Point the retired native combiner binary to a nonexistent path to prove Optimize uses host-I/O WASM.
            EVB_PDF_IMAGE_COMBINE_PATH: join(prep.workRoot, 'nonexistent-evb-pdf-image-combine'),
            EVB_PDF_IMAGE_COMBINE_HOST_WASM_PATH: prep.hostCombineWasmPath,
            ...(prep.pageOpsPath ? {EVB_PDF_PAGE_OPS_PATH: prep.pageOpsPath} : {}),
            EVB_W05_OPT_HARNESS_INPUT: inputJsonPath,
            EVB_W05_OPT_HARNESS_OUTPUT: outputJsonPath,
        },
        encoding: 'utf8',
        timeout: 240_000,
    });
    if (run.status !== 0) {
        throw new Error(
            `Hidden Electron Optimize harness (${sliceName}) failed (status=${run.status}, signal=${run.signal}):\nSTDOUT:\n${run.stdout}\nSTDERR:\n${run.stderr}`,
        );
    }
    return JSON.parse(await readFile(outputJsonPath, 'utf8')) as IHarnessOutput;
}

beforeAll(async () => {
    await ensureOptimizeHarnessPrepared();
});

afterAll(async () => {
    if (workRoot) {
        await rm(workRoot, {recursive: true, force: true}).catch(() => undefined);
    }
});

describe('W05-raster Cutover 1 (Optimize) fixture parity and size-growth refusal', () => {
    let harnessResult: IHarnessOutput;

    beforeAll(async () => {
        const prep = await ensureOptimizeHarnessPrepared();
        harnessResult = await runOptimizeHarnessSlice('fixtures-parity', {
            outputDir: prep.outputsDir,
            cases: [
                {
                    id: 'typeset-photo-balanced',
                    inputPath: TYPESET_PHOTO_FIXTURE,
                    outputPath: join(prep.outputsDir, 'typeset-photo-balanced.pdf'),
                    preset: 'balancedScanned',
                },
                {
                    id: 'searchable-ccitt-small',
                    inputPath: SEARCHABLE_CCITT_FIXTURE,
                    outputPath: join(prep.outputsDir, 'searchable-ccitt-small.pdf'),
                    preset: 'smallScanned',
                    // Disable lossless 1-bit JBIG2 re-encoding and keep linearization so this case isolates raster size-growth refusal.
                    settings: {losslessImageOptimization: false, linearize: true},
                },
                {
                    id: 'searchable-ccitt-bw',
                    inputPath: SEARCHABLE_CCITT_FIXTURE,
                    outputPath: join(prep.outputsDir, 'searchable-ccitt-bw.pdf'),
                    preset: 'blackAndWhite',
                },
            ],
        });
    });

    it('matches pdftoppm parity on optimize-typeset-photo.pdf and optimize-searchable-ccitt.pdf (including size-growth refusal)', async () => {
        // 1. Typeset photo: source-only page preflight skips whole-page rasterization, photo recompressed 1200x900 -> 400x300, text preserved byte-for-byte, <= 60% size.
        const typeset = harnessResult.cases.find((c) => c.id === 'typeset-photo-balanced')!;
        expect(typeset.candidate.outcome).toBe('saved');
        expect(typeset.candidate.rasterWindowsCreated).toBe(0);
        expect(typeset.candidate.pdftoppmInvocations).toBe(0);
        expect(typeset.candidate.exclusiveFromSiblingViewer).toBe(true);
        expect(typeset.candidate.allRasterRenderersExited).toBe(true);
        expect(typeset.candidate.brokerActiveAfter).toBe(0);
        expect(typeset.candidate.outputSize!).toBeLessThanOrEqual(typeset.candidate.originalBytes! * 0.6);
        expect(extractTextWithPdftotext(join(outputsDir, 'typeset-photo-balanced.pdf'))).toBe(
            extractTextWithPdftotext(TYPESET_PHOTO_FIXTURE),
        );
        expect(listPdfImages(join(outputsDir, 'typeset-photo-balanced.pdf')).map((img) => [img.width, img.height])).toEqual([[400, 300]]);

        // 2. Searchable CCITT with smallScanned: refuses size growth and writes NO output file.
        const ccittSmall = harnessResult.cases.find((c) => c.id === 'searchable-ccitt-small')!;
        expect(ccittSmall.candidate.outcome).toBe('not-smaller');
        expect(ccittSmall.candidate.outputExists).toBe(false);
        expect(ccittSmall.candidate.rasterWindowsCreated).toBeGreaterThanOrEqual(1);
        expect(ccittSmall.candidate.pdftoppmInvocations).toBe(0);
        expect(ccittSmall.candidate.allRasterRenderersExited).toBe(true);

        // 3. Searchable CCITT with blackAndWhite: saves smaller 1-bit copy and retains hidden OCR text on all 3 pages.
        const ccittBw = harnessResult.cases.find((c) => c.id === 'searchable-ccitt-bw')!;
        expect(ccittBw.candidate.outcome).toBe('saved');
        expect(ccittBw.candidate.rasterWindowsCreated).toBeGreaterThanOrEqual(1);
        expect(ccittBw.candidate.pdftoppmInvocations).toBe(0);
        expect(ccittBw.candidate.allRasterRenderersExited).toBe(true);
        expect(ccittBw.candidate.outputSize!).toBeLessThan(ccittBw.candidate.originalBytes!);
        const ccittBwText = extractTextWithPdftotext(join(outputsDir, 'searchable-ccitt-bw.pdf'));
        for (const pageNo of [1, 2, 3]) {
            expect(ccittBwText).toContain(`Synthetic searchable scan page ${pageNo}`);
        }
        const ccittImages = listPdfImages(join(outputsDir, 'searchable-ccitt-bw.pdf'));
        expect(ccittImages.map((img) => img.bpc)).toEqual([1, 1, 1]);
        // Visual legibility & parity vs input rendered by test-side Poppler oracle on page 1.
        const candCcittPpm = await readFile(
            renderPdfPageWithPdftoppm(join(outputsDir, 'searchable-ccitt-bw.pdf'), 1, join(workRoot, 'ccitt-cand-p1'), 72),
        );
        const inputCcittPpm = await readFile(
            renderPdfPageWithPdftoppm(SEARCHABLE_CCITT_FIXTURE, 1, join(workRoot, 'ccitt-input-p1'), 72),
        );
        expect(computePnmMae(candCcittPpm, inputCcittPpm)).toBeLessThan(20);
    });
});

describe('W05-raster Cutover 1 (Optimize) geometry, live annotations, and oversized fallback', () => {
    let harnessResult: IHarnessOutput;

    beforeAll(async () => {
        const prep = await ensureOptimizeHarnessPrepared();
        harnessResult = await runOptimizeHarnessSlice('geometry-annots', {
            outputDir: prep.outputsDir,
            cases: [
                {
                    id: 'geometry-annots-balanced',
                    inputPath: prep.geometryFixturePath,
                    outputPath: join(prep.outputsDir, 'geometry-annots-balanced.pdf'),
                    preset: 'balancedScanned',
                },
                {
                    id: 'inherited-rot90-real0-balanced',
                    inputPath: prep.inheritedRealZeroPath,
                    outputPath: join(prep.outputsDir, 'inherited-rot90-real0-balanced.pdf'),
                    preset: 'balancedScanned',
                },
                {
                    id: 'mixed-host-and-fallback-balanced',
                    inputPath: prep.mixedFallbackFixturePath,
                    outputPath: join(prep.outputsDir, 'mixed-host-and-fallback-balanced.pdf'),
                    preset: 'balancedScanned',
                },
            ],
        });
    });

    it('preserves UserUnit, negative/inset/disjoint/fractional CropBox, Real /Rotate 90.0 & 0.0, live annotations once, cropped-off text, and skips >40k px pages with 0 pdftoppm calls', async () => {
        const geomEntry = harnessResult.cases.find((c) => c.id === 'geometry-annots-balanced')!;
        expect(geomEntry.candidate.outcome).toBe('saved');
        expect(geomEntry.candidate.rasterWindowsCreated).toBeGreaterThanOrEqual(1);
        expect(geomEntry.candidate.pdftoppmInvocations).toBe(0);
        expect(geomEntry.candidate.allRasterRenderersExited).toBe(true);
        const geomPdf = join(outputsDir, 'geometry-annots-balanced.pdf');

        // 1. Physical page dimensions and metadata preserved across all 6 pages.
        const sizes = await readAllPageSizes(geomPdf, workRoot);
        expect(sizes).toHaveLength(6);
        expect(sizes[0]!.userUnit).toBe(2);
        expect(sizes[1]!.rotation).toBe(90);
        expect(sizes[3]!.rotation).toBe(90);
        expect(
            sizes.map((page) => {
                const phys = resolvePdfPhysicalPageSize(page);
                return [Math.round(phys.widthPts), Math.round(phys.heightPts)];
            }),
        ).toEqual([
            [400, 400],
            [192, 228],
            [200, 200],
            [100, 200],
            [120, 140],
            [180, 200],
        ]);

        // 2. Page 1: red mark at top-left, AND green Square annotation MUST NOT be baked into the raster!
        const p1NoAnnots = parseNetpbm(await readFile(renderPdfPageWithPdftoppm(geomPdf, 1, join(workRoot, 'g-p1-noannot'), 72, true)));
        const p1WithAnnots = parseNetpbm(await readFile(renderPdfPageWithPdftoppm(geomPdf, 1, join(workRoot, 'g-p1-annot'), 72, false)));
        expectDominantColor(p1NoAnnots.sample(p1NoAnnots.header.width * 0.15, p1NoAnnots.header.height * 0.15), 'red');
        expectDominantColor(p1NoAnnots.sample(p1NoAnnots.header.width * 0.775, p1NoAnnots.header.height * 0.8), 'light');
        expectDominantColor(p1WithAnnots.sample(p1WithAnnots.header.width * 0.775, p1WithAnnots.header.height * 0.8), 'green');

        const loadingTask = pdfjsLib.getDocument({data: new Uint8Array(await readFile(geomPdf))});
        const pdfDoc = await loadingTask.promise;
        try {
            const page1 = await pdfDoc.getPage(1);
            const annots = await page1.getAnnotations();
            const contents = annots.map((a) => String(a.contentsObj?.str ?? ''));
            expect(contents.filter((c) => c.includes('Preserved W05 live note'))).toHaveLength(1);
            expect(contents.filter((c) => c.includes('Unbaked green stamp'))).toHaveLength(1);
        } finally {
            await loadingTask.destroy();
        }

        // 3. Page 2: rotated negative-origin inset CropBox -> blue mark in top-left.
        const p2 = parseNetpbm(await readFile(renderPdfPageWithPdftoppm(geomPdf, 2, join(workRoot, 'g-p2'), 72, true)));
        expectDominantColor(p2.sample(p2.header.width * 0.14, p2.header.height * 0.12), 'blue');

        // 4. Page 3: disjoint CropBox fell back to MediaBox -> green center mark visible.
        const p3 = parseNetpbm(await readFile(renderPdfPageWithPdftoppm(geomPdf, 3, join(workRoot, 'g-p3'), 72, true, false)));
        expectDominantColor(p3.sample(p3.header.width * 0.5, p3.header.height * 0.5), 'green');

        // 5. Page 4: Real /Rotate 90.0 -> canonicalized upright 100x200 portrait with red mark in top-left.
        const p4Sizes = sizes[3]!;
        expect(p4Sizes.rotation).toBe(90);
        const p4 = parseNetpbm(await readFile(renderPdfPageWithPdftoppm(geomPdf, 4, join(workRoot, 'g-p4'), 72, true)));
        expect(p4.header.height).toBeGreaterThan(p4.header.width);
        expectDominantColor(p4.sample(p4.header.width * 0.2, p4.header.height * 0.12), 'red');

        // 6. Page 5: Fractional CropBox -> green mark in top-left, ZERO dark bleed from off-crop black stripe on column 0.
        const p5 = parseNetpbm(await readFile(renderPdfPageWithPdftoppm(geomPdf, 5, join(workRoot, 'g-p5'), 72, true)));
        expectDominantColor(p5.sample(p5.header.width * 0.15, p5.header.height * 0.15), 'green');
        let darkLeftPixels = 0;
        for (let y = 0; y < p5.header.height; y += 1) {
            const px = p5.sample(0, y);
            if (px.r < 120 && px.g < 120 && px.b < 120) {
                darkLeftPixels += 1;
            }
        }
        expect(darkLeftPixels).toBe(0);

        // 7. Page 6: cropped page with visible text preserves BOTH visible and cropped-off authored text intact!
        const allText = extractTextWithPdftotext(geomPdf);
        expect(allText).toContain('VISIBLE_CROP_TEXT');
        expect(allText).toContain('CROPPED_OFF_TEXT');

        // 8. Leaf Real /Rotate 0.0 overriding inherited integer 90 -> canonical rotation 0, upright landscape with red top-left mark!
        const realZeroEntry = harnessResult.cases.find((c) => c.id === 'inherited-rot90-real0-balanced')!;
        expect(realZeroEntry.candidate.outcome).toBe('saved');
        expect(realZeroEntry.candidate.rasterWindowsCreated).toBeGreaterThanOrEqual(1);
        expect(realZeroEntry.candidate.pdftoppmInvocations).toBe(0);
        expect(realZeroEntry.candidate.allRasterRenderersExited).toBe(true);
        const realZeroPdf = join(outputsDir, 'inherited-rot90-real0-balanced.pdf');
        const realZeroSizes = await readAllPageSizes(realZeroPdf, workRoot);
        expect(realZeroSizes[0]!.rotation).toBe(0);
        const rzCandPpm = parseNetpbm(await readFile(renderPdfPageWithPdftoppm(realZeroPdf, 1, join(workRoot, 'rz-cand-p1'), 72, true)));
        expect(rzCandPpm.header.width).toBeGreaterThan(rzCandPpm.header.height);
        expectDominantColor(rzCandPpm.sample(rzCandPpm.header.width * 0.16, rzCandPpm.header.height * 0.25), 'red');

        // 9. Mixed host-eligible + >40,000 px oversized page: renders page 1 on pdfRasterHost, skips page 2 keeping original content & live annotation, ZERO pdftoppm calls!
        const mixedEntry = harnessResult.cases.find((c) => c.id === 'mixed-host-and-fallback-balanced')!;
        expect(mixedEntry.candidate.outcome).toBe('saved');
        expect(mixedEntry.candidate.rasterWindowsCreated).toBe(1);
        expect(mixedEntry.candidate.pdftoppmInvocations).toBe(0);
        expect(mixedEntry.candidate.exclusiveFromSiblingViewer).toBe(true);
        expect(mixedEntry.candidate.allRasterRenderersExited).toBe(true);
        expect(mixedEntry.candidate.brokerActiveAfter).toBe(0);
        const mixedPdf = join(outputsDir, 'mixed-host-and-fallback-balanced.pdf');
        const mixedSizes = await readAllPageSizes(mixedPdf, workRoot);
        expect(mixedSizes).toHaveLength(2);
        expect(mixedSizes[1]!.userUnit).toBe(2);
        const mixedLoadingTask = pdfjsLib.getDocument({data: new Uint8Array(await readFile(mixedPdf))});
        const mixedDoc = await mixedLoadingTask.promise;
        try {
            const p2Annots = await (await mixedDoc.getPage(2)).getAnnotations();
            expect(p2Annots.map((a) => String(a.contentsObj?.str ?? ''))).toContain('Kept annotation on oversized skipped page');
        } finally {
            await mixedLoadingTask.destroy();
        }
    });
});

describe('W05-raster Cutover 1 (Optimize) mid-raster K1 cancellation cleanup', () => {
    let harnessResult: IHarnessOutput;

    beforeAll(async () => {
        const prep = await ensureOptimizeHarnessPrepared();
        harnessResult = await runOptimizeHarnessSlice('cancel-k1', {
            outputDir: prep.outputsDir,
            cases: [],
            cancelCase: {
                inputPath: NOLDEKE_SCAN_FIXTURE,
                outputPath: join(prep.outputsDir, 'noldeke-canceled.pdf'),
                preset: 'blackAndWhite',
            },
        });
    });

    it('cancels mid-rasterization cleanly with K1 renderer OS exit, zero leaked broker leases, and no published output', () => {
        const cancelResult = harnessResult.cancelResult!;
        expect(cancelResult.cancelTriggered).toBe(true);
        expect(cancelResult.rejectedName).toBe('AbortError');
        expect(cancelResult.outputExists).toBe(false);
        expect(cancelResult.rasterWindowsCreated).toBeGreaterThanOrEqual(1);
        expect(cancelResult.pdftoppmInvocations).toBe(0);
        expect(cancelResult.allRasterRenderersExited).toBe(true);
        expect(cancelResult.brokerActiveAfter).toBe(0);
        expect(harnessResult.finalBrokerActive).toBe(0);
    });
});
