import { execFileSync, spawnSync } from 'node:child_process';
import { existsSync } from 'node:fs';
import { mkdir, mkdtemp, readFile, rm, writeFile } from 'node:fs/promises';
import { join } from 'node:path';
import { createCanvas } from '@napi-rs/canvas';
import esbuild from 'esbuild';
import { desktopWasmDefines } from '@scripts/desktopWasmManifest.mjs';
import { resolveExternalPdfOracle } from '@tests/helpers/externalPdfOracle';
import { copyBuiltImageCombineWorkers } from '@tests/helpers/stageImageCombineWorkers';
import { PDFDocument, PDFName, PDFNumber, PDFString, StandardFonts, rgb } from 'pdf-lib';
import { afterAll, beforeAll, describe, expect, it } from 'vitest';
import { resolveNativePageOpsPath } from '@electron/features/page-ops/public/nativePageOpsPath';
import { tryResolvePdfImageCombineHostWasmPath } from '@node-runtime/pdfImageCombineHostWasmRunner';
import {
    buildElectronExecutablePath,
    prepareAutomationAppEntry,
    prepareSharedMacOSHiddenAppBundle,
    sanitizeElectronLaunchEnv,
} from '@scripts/electron-run/electronRunLaunchConfig';

const REPO_ROOT = join(import.meta.dirname, '..', '..', '..');
const HARNESS_ENTRY = join(REPO_ROOT, 'tests', 'integration', 'native', 'optimizePdfRasterCutoverHarness.ts');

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
    mark: { xFrac: number; yFrac: number; wFrac: number; hFrac: number; color: string },
    seedInit: number,
    extraStripe?: { xFrac: number; yFrac: number; wFrac: number; hFrac: number; color: string },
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
            makeNoisyScanWithCornerMark(1200, 1200, { xFrac: 0.05, yFrac: 0.05, wFrac: 0.25, hFrac: 0.25, color: '#dc1414' }, 0x1111),
        );
        page.drawImage(scan, { x: 0, y: 0, width: 200, height: 200 });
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
                AP: { N: greenAp },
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
            makeNoisyScanWithCornerMark(912, 768, { xFrac: 0.0, yFrac: 0.72, wFrac: 0.25, hFrac: 0.28, color: '#1420dc' }, 0x2222),
        );
        page.drawImage(scan, { x: -64, y: -14, width: 228, height: 192 });
    }

    // Page 3: Disjoint CropBox [250,250,400,400] on MediaBox [0,0,200,200] => falls back to MediaBox 200x200 with green center mark.
    {
        const page = pdf.addPage([200, 200]);
        page.setCropBox(250, 250, 150, 150);
        const scan = await pdf.embedJpg(
            makeNoisyScanWithCornerMark(800, 800, { xFrac: 0.3, yFrac: 0.3, wFrac: 0.4, hFrac: 0.4, color: '#14b41e' }, 0x3333),
        );
        page.drawImage(scan, { x: 0, y: 0, width: 200, height: 200 });
    }

    // Page 4: Real /Rotate 90.0 (placeholder 4500 patched in-place) on MediaBox [0,0,200,100] => upright 100x200 portrait.
    // Red mark at raw bottom-left => lands in TOP-LEFT of rotated upright portrait!
    {
        const page = pdf.addPage([200, 100]);
        page.node.set(PDFName.of('Rotate'), PDFNumber.of(4500));
        const scan = await pdf.embedJpg(
            makeNoisyScanWithCornerMark(800, 400, { xFrac: 0.0, yFrac: 0.55, wFrac: 0.25, hFrac: 0.45, color: '#dc1414' }, 0x4444),
        );
        page.drawImage(scan, { x: 0, y: 0, width: 200, height: 100 });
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
                { xFrac: 0.11, yFrac: 0.15, wFrac: 0.2, hFrac: 0.2, color: '#14b41e' },
                0x5555,
                { xFrac: 0.0, yFrac: 0.0, wFrac: 0.095, hFrac: 1.0, color: '#000000' },
            ),
        );
        page.drawImage(scan, { x: 0, y: 0, width: 200, height: 200 });
    }

    // Page 6: Cropped page with visible text both inside and outside CropBox + embedded noisy photo.
    // replace-page-images MUST refuse to flatten visible text (preserving cropped-off text too!),
    // while recompress-images shrinks the embedded photo cleanly.
    {
        const page = pdf.addPage([300, 200]);
        page.setCropBox(0, 0, 180, 200);
        const photo = await pdf.embedJpg(makeNoisyJpegBuffer(800, 600, 0x6666));
        page.drawImage(photo, { x: 10, y: 10, width: 120, height: 90 });
        page.drawText('VISIBLE_CROP_TEXT', { x: 15, y: 150, size: 10, font, color: rgb(0.1, 0.1, 0.1) });
        page.drawText('CROPPED_OFF_TEXT', { x: 190, y: 150, size: 8, font, color: rgb(0.1, 0.1, 0.1) });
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

async function buildInheritedRotateRealZeroFixture(outputPath: string) {
    const pdf = await PDFDocument.create();
    pdf.catalog.Pages().set(PDFName.of('Rotate'), PDFNumber.of(90));
    const page = pdf.addPage([200, 100]);
    // Leaf Real /Rotate 0.0 overrides inherited integer 90 => canonical upright 200x100 landscape.
    page.node.set(PDFName.of('Rotate'), PDFNumber.of(450));
    const scan = await pdf.embedJpg(
        makeNoisyScanWithCornerMark(800, 400, { xFrac: 0.05, yFrac: 0.05, wFrac: 0.25, hFrac: 0.4, color: '#dc1414' }, 0x7777),
    );
    page.drawImage(scan, { x: 0, y: 0, width: 200, height: 100 });

    const rawBytes = await pdf.save({ useObjectStreams: false });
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
        makeNoisyScanWithCornerMark(1200, 1200, { xFrac: 0.05, yFrac: 0.05, wFrac: 0.25, hFrac: 0.25, color: '#dc1414' }, 0x8888),
    );
    page1.drawImage(scan1, { x: 0, y: 0, width: 200, height: 200 });

    const page2 = pdf.addPage([7500, 10]);
    page2.node.set(PDFName.of('UserUnit'), PDFNumber.of(2));
    const scan2 = await pdf.embedJpg(makeNoisyJpegBuffer(400, 16, 0x9999));
    page2.drawImage(scan2, { x: 0, y: 0, width: 7500, height: 10 });
    const keptAnnot = pdf.context.register(
        pdf.context.obj({
            Type: PDFName.of('Annot'),
            Subtype: PDFName.of('Text'),
            Rect: [10, 1, 20, 9],
            Contents: PDFString.of('Kept annotation on oversized skipped page'),
        }),
    );
    page2.node.set(PDFName.of('Annots'), pdf.context.obj([keptAnnot]));

    await writeFile(outputPath, await pdf.save({ useObjectStreams: false }));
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
    await mkdir(devkitTmp, { recursive: true });
    workRoot = await mkdtemp(join(devkitTmp, 'w05-opt-cutover-'));
    const fixturesDir = join(workRoot, 'fixtures');
    outputsDir = join(workRoot, 'outputs');
    await mkdir(fixturesDir, { recursive: true });
    await mkdir(outputsDir, { recursive: true });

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
        define: desktopWasmDefines(REPO_ROOT),
        external: ['electron'],
        plugins: [
            {
                name: 'observe-optimize-pdftoppm',
                setup(build) {
                    build.onResolve({ filter: /runNativeToolCommand(\.ts)?$/ }, (resolveArgs) => {
                        if (resolveArgs.namespace === 'observe-pdftoppm') {
                            return { path: runNativeToolCommandPath };
                        }
                        return { path: runNativeToolCommandPath, namespace: 'observe-pdftoppm' };
                    });
                    build.onLoad({ filter: /.*/, namespace: 'observe-pdftoppm' }, () => ({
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
        const electronBin = buildElectronExecutablePath({ rootDir: REPO_ROOT });
        const linuxSandboxArgs = process.platform === 'linux' ? ['--no-sandbox', '--disable-setuid-sandbox'] : [];
        if (process.platform === 'linux' && !process.env.DISPLAY) {
            command = 'xvfb-run';
            baseArgs = ['-a', electronBin, ...linuxSandboxArgs];
        } else {
            command = electronBin;
            baseArgs = [...linuxSandboxArgs];
        }
    }

    const pageOpsPath = resolveNativePageOpsPath();
    const hostCombineWasmPath = tryResolvePdfImageCombineHostWasmPath({ projectRoot: REPO_ROOT });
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
            appendExtents?: 'off' | 'pilot' | 'simulate-clone-miss';
        }>;
        cancelCase?: { inputPath: string; outputPath: string; preset: 'balancedScanned' | 'smallScanned' | 'blackAndWhite' };
    },
): Promise<IHarnessOutput> {
    const prep = await ensureOptimizeHarnessPrepared();
    const sliceDir = join(prep.workRoot, `slice-${sliceName}`);
    const appStateDir = join(sliceDir, 'app-state');
    const userDataDir = join(sliceDir, 'electron-user-data');
    await mkdir(appStateDir, { recursive: true });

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
            ...(prep.pageOpsPath ? { EVB_PDF_PAGE_OPS_PATH: prep.pageOpsPath } : {}),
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
        await rm(workRoot, { recursive: true, force: true }).catch(() => undefined);
    }
});

describe('W05-raster Cutover 1 (Optimize) append-extent parity', () => {
    let harnessResult: IHarnessOutput;

    beforeAll(async () => {
        const prep = await ensureOptimizeHarnessPrepared();
        harnessResult = await runOptimizeHarnessSlice('fixtures-parity', {
            outputDir: prep.outputsDir,
            cases: [
                {
                    id: 'searchable-ccitt-bw',
                    inputPath: SEARCHABLE_CCITT_FIXTURE,
                    outputPath: join(prep.outputsDir, 'searchable-ccitt-bw.pdf'),
                    preset: 'blackAndWhite',
                },
                {
                    id: 'searchable-ccitt-bw-extents',
                    inputPath: SEARCHABLE_CCITT_FIXTURE,
                    outputPath: join(prep.outputsDir, 'searchable-ccitt-bw-extents.pdf'),
                    preset: 'blackAndWhite',
                    appendExtents: 'simulate-clone-miss',
                },
            ],
        });
    });

    it('publishes the same Optimize result through append extents in the hidden app', () => {
        const control = harnessResult.cases.find((c) => c.id === 'searchable-ccitt-bw')!.candidate;
        const pilot = harnessResult.cases.find((c) => c.id === 'searchable-ccitt-bw-extents')!.candidate;
        expect(pilot.outcome).toBe('saved');
        expect([pilot.optimizedBytes, pilot.optimizedPages, pilot.progressPhases]).toEqual([
            control.optimizedBytes,
            control.optimizedPages,
            control.progressPhases,
        ]);
        expect(pilot.brokerActiveAfter).toBe(0);
        const pdftotext = resolveExternalPdfOracle('pdftotext');
        const readText = (name: string) => execFileSync(pdftotext, [join(outputsDir, name), '-'], { encoding: 'utf8' });
        expect(readText('searchable-ccitt-bw-extents.pdf')).toBe(readText('searchable-ccitt-bw.pdf'));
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
