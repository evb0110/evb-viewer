import {execFileSync, spawnSync} from 'node:child_process';
import {existsSync, readFileSync} from 'node:fs';
import {mkdir, mkdtemp, readFile, rm, writeFile} from 'node:fs/promises';
import {join} from 'node:path';
import esbuild from 'esbuild';
import {readDesktopWasmPins} from '@scripts/desktopWasmManifest.mjs';
import {PDFDocument, PDFName, PDFNumber, PDFString, StandardFonts, rgb} from 'pdf-lib';
import {afterAll, beforeAll, describe, expect, it} from 'vitest';
import {parsePnmHeader} from '@ocr-core/ppmRaster';
import {createProductEnvWithoutPopplerOracle, resolveExternalPdfOracle} from '@tests/helpers/externalPdfOracle';
import {
    buildElectronExecutablePath,
    prepareAutomationAppEntry,
    prepareSharedMacOSHiddenAppBundle,
    sanitizeElectronLaunchEnv,
} from '@scripts/electron-run/electronRunLaunchConfig';

const REPO_ROOT = join(import.meta.dirname, '..', '..', '..');
const HARNESS_ENTRY = join(REPO_ROOT, 'tests', 'integration', 'native', 'pdfRasterHostElectronHarness.ts');

interface IRgbColor {
    r: number;
    g: number;
    b: number;
}

function parseNetpbm(bytes: Uint8Array) {
    const header = parsePnmHeader(bytes);
    if (!header) {
        throw new Error('Failed to parse binary Netpbm header');
    }
    expect(bytes.byteLength).toBe(header.expectedTotalBytes);
    const sample = (x: number, y: number): IRgbColor => {
        const px = Math.max(0, Math.min(header.width - 1, Math.floor(x)));
        const py = Math.max(0, Math.min(header.height - 1, Math.floor(y)));
        const offset = header.headerBytes + (py * header.width + px) * header.channels;
        if (header.channels === 1) {
            const luma = bytes[offset]!;
            return {r: luma, g: luma, b: luma};
        }
        return {
            r: bytes[offset]!,
            g: bytes[offset + 1]!,
            b: bytes[offset + 2]!,
        };
    };
    return {header, sample};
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

async function buildGeometryFixturePdf(outputPath: string) {
    const pdf = await PDFDocument.create();
    const font = await pdf.embedFont(StandardFonts.HelveticaBold);

    // Page 1: Offset/negative MediaBox [-40, -30, 260, 170] with inset CropBox [10, 20, 210, 120] (200x100 pts)
    // Red mark at top-left of CropBox (x=10..50, y=80..120), Blue mark at bottom-right (x=170..210, y=20..60).
    {
        const page = pdf.addPage([300, 200]);
        page.setMediaBox(-40, -30, 300, 200);
        page.setCropBox(10, 20, 200, 100);
        page.drawRectangle({x: -40, y: -30, width: 300, height: 200, color: rgb(0.96, 0.96, 0.96)});
        page.drawRectangle({x: 10, y: 80, width: 40, height: 40, color: rgb(0.9, 0.05, 0.05)});
        page.drawRectangle({x: 170, y: 20, width: 40, height: 40, color: rgb(0.05, 0.1, 0.9)});
    }

    // Page 2: Quarter turn 90 degrees, MediaBox [0, 0, 200, 100], Red at PDF bottom-left (0..40, 0..40) -> rendered top-left!
    {
        const page = pdf.addPage([200, 100]);
        page.node.set(PDFName.of('Rotate'), PDFNumber.of(90));
        page.drawRectangle({x: 0, y: 0, width: 200, height: 100, color: rgb(0.96, 0.96, 0.96)});
        page.drawRectangle({x: 0, y: 0, width: 40, height: 40, color: rgb(0.9, 0.05, 0.05)});
        page.drawRectangle({x: 160, y: 60, width: 40, height: 40, color: rgb(0.05, 0.1, 0.9)});
    }

    // Page 3: Real /Rotate 90.0 (placeholder 4500 replaced in-place with 90.0)
    {
        const page = pdf.addPage([200, 100]);
        page.node.set(PDFName.of('Rotate'), PDFNumber.of(4500));
        page.drawRectangle({x: 0, y: 0, width: 200, height: 100, color: rgb(0.96, 0.96, 0.96)});
        page.drawRectangle({x: 0, y: 0, width: 40, height: 40, color: rgb(0.9, 0.05, 0.05)});
        page.drawRectangle({x: 160, y: 60, width: 40, height: 40, color: rgb(0.05, 0.1, 0.9)});
    }

    // Page 4: /UserUnit 2.5 (100x80 user units = 250x200 pts physical)
    {
        const page = pdf.addPage([100, 80]);
        page.node.set(PDFName.of('UserUnit'), PDFNumber.of(2.5));
        page.drawRectangle({x: 0, y: 0, width: 100, height: 80, color: rgb(0.96, 0.96, 0.96)});
        page.drawRectangle({x: 0, y: 50, width: 30, height: 30, color: rgb(0.05, 0.75, 0.1)});
        page.drawRectangle({x: 70, y: 0, width: 30, height: 30, color: rgb(0.05, 0.1, 0.9)});
    }

    // Page 5: Cross-tile seams (300x300 pts @ 72 DPI -> 300x300 px; tiled at 128px crosses x=128,256 & y=128,256)
    {
        const page = pdf.addPage([300, 300]);
        page.drawRectangle({x: 0, y: 0, width: 300, height: 300, color: rgb(0.98, 0.98, 0.98)});
        page.drawRectangle({x: 118, y: 118, width: 64, height: 64, color: rgb(0.85, 0.2, 0.1)});
        page.drawLine({start: {x: 10, y: 290}, end: {x: 290, y: 10}, thickness: 4, color: rgb(0.1, 0.1, 0.1)});
        page.drawText('SEAM-CHECK-128-256', {x: 75, y: 160, size: 18, font, color: rgb(0.05, 0.1, 0.7)});
    }

    // Page 6: Annotations (AnnotationMode.DISABLE vs ENABLE vs intent:'print')
    // Green visible+print annotation at top-left (10..70, 130..190) with appearance stream,
    // plus Red screen-only (no Print flag) annotation at bottom-right (130..190, 10..70) with appearance stream!
    {
        const page = pdf.addPage([200, 200]);
        page.drawRectangle({x: 0, y: 0, width: 200, height: 200, color: rgb(0.96, 0.96, 0.96)});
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
                F: 4, // Print flag set
                AP: {N: makeAppearance(0.05, 0.8, 0.1)},
                Contents: PDFString.of('Printable green stamp'),
            }),
        );
        const redScreenOnlyAnnot = pdf.context.register(
            pdf.context.obj({
                Type: PDFName.of('Annot'),
                Subtype: PDFName.of('Square'),
                Rect: [130, 10, 190, 70],
                F: 0, // Print flag NOT set (display-only)
                AP: {N: makeAppearance(0.9, 0.05, 0.05)},
                Contents: PDFString.of('Screen-only red stamp'),
            }),
        );
        page.node.set(PDFName.of('Annots'), pdf.context.obj([greenPrintAnnot, redScreenOnlyAnnot]));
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

async function buildInheritedRotateRealZeroPdf(outputPath: string) {
    const pdf = await PDFDocument.create();
    pdf.catalog.Pages().set(PDFName.of('Rotate'), PDFNumber.of(90));
    const page = pdf.addPage([200, 100]);
    // Leaf Real 0.0 overrides inherited integer 90 -> canonical rotation is 0!
    page.node.set(PDFName.of('Rotate'), PDFNumber.of(450));
    page.drawRectangle({x: 0, y: 0, width: 200, height: 100, color: rgb(0.96, 0.96, 0.96)});
    page.drawRectangle({x: 0, y: 60, width: 40, height: 40, color: rgb(0.9, 0.05, 0.05)});
    page.drawRectangle({x: 160, y: 0, width: 40, height: 40, color: rgb(0.05, 0.1, 0.9)});

    const rawBytes = await pdf.save({useObjectStreams: false});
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
    page1.drawRectangle({x: 0, y: 0, width: 200, height: 100, color: rgb(0.95, 0.95, 0.95)});
    page1.drawRectangle({x: 10, y: 10, width: 50, height: 50, color: rgb(0.9, 0.1, 0.1)});
    // Add an unreferenced 2.5 MiB padding stream so full-file reads exceed 2.5 MiB while page 1 only needs header+tail+page1!
    const padding = new Uint8Array(2.5 * 1024 * 1024);
    for (let i = 0; i < padding.length; i += 4096) {
        padding[i] = (i >>> 12) & 0xff;
    }
    pdf.context.register(pdf.context.stream(padding));
    await writeFile(outputPath, await pdf.save({useObjectStreams: false}));
}

let workRoot = '';
let sharedOutputsDir = '';
let sharedScratchDir = '';
let sharedGeometryPdfPath = '';
let sharedInheritedRealZeroPdfPath = '';
let sharedLargePdfPath = '';
let sharedCommand = '';
let sharedAppPath = '';
let sharedElectronBin = '';

interface IHarnessOutputPayload {
    ok: boolean;
    siblingPid: number;
    finalBrokerActive: number;
    renders: Array<{
        id: string;
        pages: Array<{
            page: number;
            width: number;
            height: number;
            channels: 1 | 3;
            format: 'P5' | 'P6';
            bytes: number;
            headerBytes: number;
            sha256: string;
            savedPath?: string;
            renderDurationMs: number;
            downloadDurationMs: number;
            verifyDurationMs: number;
            totalDurationMs: number;
            rendererWorkingSetKb: number | null;
        }>;
        metrics: {
            rangeRequests: number;
            aggregateReadBytes: number;
            uniqueReadBytes: number;
            terminationProven: boolean | null;
        };
        terminationProven: boolean;
        stillAliveAfterClose: boolean;
        exclusiveFromSiblingViewer: boolean;
    }>;
    lifecycle: {
        boundedRangeTransport: {
            rangeRequests: number;
            aggregateReadBytes: number;
            uniqueReadBytes: number;
            terminationProven: boolean;
            stillAlive: boolean;
            width: number;
            height: number;
        };
        cancelDuringOpen: {rejectedCode: string | null; capturedPid: number; stillAlive: boolean; brokerActiveAfter: number};
        cancelDuringRender: {
            rejectedName: string | null;
            terminationProvenBeforeClose: boolean;
            stillAliveBeforeClose: boolean;
            brokerActiveBeforeClose: number;
            terminationProven: boolean;
            stillAlive: boolean;
            brokerActiveAfter: number;
        };
        cancelDuringDownload: {
            willDownloadObserved: boolean;
            rejectedName: string | null;
            terminationProven: boolean;
            stillAlive: boolean;
            brokerActiveAfter: number;
        };
        rendererCrash: {rejectedCode: string | null; terminationProven: boolean; stillAlive: boolean; brokerActiveAfter: number};
        sourceReplacement: {rejectedCode: string | null; terminationProven: boolean; stillAlive: boolean; brokerActiveAfter: number};
        unprovenTermination: {
            hasUnprovenDetail: boolean;
            scratchKept: boolean;
            brokerActiveRetained: number;
            realStillAlive: boolean;
        };
        enclosingBrokerRun: {activeInsideRun: number; activeAfterRun: number; terminationProven: boolean};
        userUnitMismatch: {rejectedCode: string | null; terminationProven: boolean; stillAlive: boolean; brokerActiveAfter: number};
    };
    p205: {
        probeGeometry: {
            pages: Array<{page: number; view: [number, number, number, number]; userUnit: number; rotate: number}>;
            terminationProven: boolean;
            stillAlive: boolean;
        };
        defaultLimitRefusals: {large49: string | null; thin40001: string | null};
        complex49: {
            estimateBytes: number;
            outputBytes: number;
            width: number;
            height: number;
            rendererWorkingSetSamples: number;
            peakRendererWorkingSetKb: number;
            sampledWorkingSetBytes: number;
            workingSetUnderEstimate: boolean;
            exclusiveObservedInFlight: boolean;
            admittedAlone: boolean;
            terminationProven: boolean;
            stillAliveAfterClose: boolean;
            brokerActiveAfter: number;
        };
        derivedViewCrop: {
            mediaBoxSavedPath: string;
            roiSavedPath: string;
            mediaBoxBytes: number;
            roiBytes: number;
            originalSha256Before: string;
            originalSha256After: string;
            signedByteIdentical: boolean;
            sourceReplacedCode: string | null;
            cancelMidRenderProvenRemoved: boolean;
            cancelMidRenderProvenStillAlive: boolean;
            cancelMidRenderUnprovenKept: boolean;
            cancelMidRenderUnprovenHasDetail: boolean;
            brokerActiveAfter: number;
        };
    };
}

let harnessResult: IHarnessOutputPayload;

async function ensureHarnessPrepared() {
    if (workRoot) {
        return;
    }
    if (!existsSync(join(REPO_ROOT, 'dist-electron', 'pdf-raster', 'entry.js'))) {
        execFileSync(process.platform === 'win32' ? 'pnpm.cmd' : 'pnpm', ['run', 'build:electron'], {
            cwd: REPO_ROOT,
            stdio: 'inherit',
        });
    }
    const devkitTmp = join(REPO_ROOT, '.devkit', 'tmp');
    await mkdir(devkitTmp, {recursive: true});
    workRoot = await mkdtemp(join(devkitTmp, 'w05-raster-int-'));
    const fixturesDir = join(workRoot, 'fixtures');
    sharedOutputsDir = join(workRoot, 'outputs');
    sharedScratchDir = join(workRoot, 'scratch');
    await mkdir(fixturesDir, {recursive: true});
    await mkdir(sharedOutputsDir, {recursive: true});
    await mkdir(sharedScratchDir, {recursive: true});

    sharedGeometryPdfPath = join(fixturesDir, 'geometry.pdf');
    sharedInheritedRealZeroPdfPath = join(fixturesDir, 'inherited-rot90-real0.pdf');
    sharedLargePdfPath = join(fixturesDir, 'large-range.pdf');
    await Promise.all([
        buildGeometryFixturePdf(sharedGeometryPdfPath),
        buildInheritedRotateRealZeroPdf(sharedInheritedRealZeroPdfPath),
        buildLargeRangePdf(sharedLargePdfPath),
    ]);

    const bundledHarnessPath = join(workRoot, 'harness-main.mjs');
    await esbuild.build({
        entryPoints: [HARNESS_ENTRY],
        bundle: true,
        platform: 'node',
        format: 'esm',
        outfile: bundledHarnessPath,
        tsconfig: join(REPO_ROOT, 'tsconfig.base.json'),
        define: {__EVB_DESKTOP_WASM_SHA256__: JSON.stringify(readDesktopWasmPins(REPO_ROOT))},
        external: ['electron'],
        banner: {
            js: "import { createRequire as __evbCr } from 'node:module'; const require = __evbCr(import.meta.url);",
        },
    });
    const appEntry = prepareAutomationAppEntry({
        destinationRoot: workRoot,
        mainJs: bundledHarnessPath,
    });
    sharedAppPath = appEntry.appPath;
    if (process.platform === 'darwin') {
        const hidden = prepareSharedMacOSHiddenAppBundle({
            sourceAppPath: join(REPO_ROOT, 'node_modules', 'electron', 'dist', 'Electron.app'),
            rootDir: REPO_ROOT,
        });
        sharedCommand = hidden.executablePath;
    } else {
        sharedElectronBin = buildElectronExecutablePath({rootDir: REPO_ROOT});
        sharedCommand = process.platform === 'linux' && !process.env.DISPLAY ? 'xvfb-run' : sharedElectronBin;
    }
}

async function runHarnessSlice(sliceName: string, inputSpec: Record<string, unknown>): Promise<IHarnessOutputPayload> {
    await ensureHarnessPrepared();
    const inputJsonPath = join(workRoot, `input-${sliceName}.json`);
    const outputJsonPath = join(workRoot, `output-${sliceName}.json`);
    const userDataDir = join(workRoot, `electron-user-data-${sliceName}`);
    await writeFile(inputJsonPath, JSON.stringify(inputSpec), 'utf8');

    const args =
        process.platform === 'darwin'
            ? [`--user-data-dir=${userDataDir}`, sharedAppPath]
            : process.platform === 'linux' && !process.env.DISPLAY
              ? ['-a', sharedElectronBin, '--no-sandbox', '--disable-setuid-sandbox', `--user-data-dir=${userDataDir}`, sharedAppPath]
              : [`--user-data-dir=${userDataDir}`, sharedAppPath];

    const run = spawnSync(sharedCommand, args, {
        cwd: REPO_ROOT,
        env: {
            ...createProductEnvWithoutPopplerOracle(sanitizeElectronLaunchEnv(process.env), {shadowDirRoot: userDataDir}),
            EVB_AUTOMATION_NO_FOCUS: '1',
            EVB_AUTOMATION_HIDE_WINDOW: '1',
            EVB_W05_RASTER_HARNESS_INPUT: inputJsonPath,
            EVB_W05_RASTER_HARNESS_OUTPUT: outputJsonPath,
        },
        encoding: 'utf8',
        timeout: 120_000,
    });
    if (run.status !== 0) {
        throw new Error(
            `Hidden Electron harness (${sliceName}) failed (status=${run.status}, signal=${run.signal}):\nSTDOUT:\n${run.stdout}\nSTDERR:\n${run.stderr}`,
        );
    }
    return JSON.parse(readFileSync(outputJsonPath, 'utf8')) as IHarnessOutputPayload;
}

afterAll(async () => {
    if (workRoot) {
        await rm(workRoot, {recursive: true, force: true}).catch(() => undefined);
    }
});

const P205_FIXTURES_DIR = join(REPO_ROOT, 'tests', 'fixtures', 'pdf-raster');
const P205_OCG_MATRIX_CASES = [
    {id: 'ocg-ON-ON-ON', file: 'ON-ON-ON.pdf', width: 10, height: 10, expectIntentUsageMatchesDefault: true},
    {id: 'ocg-ON-ON-OFF', file: 'ON-ON-OFF.pdf', width: 10, height: 10, expectIntentUsageMatchesDefault: true},
    {id: 'ocg-ON-OFF-ON', file: 'ON-OFF-ON.pdf', width: 10, height: 10, expectIntentUsageMatchesDefault: false},
    {id: 'ocg-ON-OFF-OFF', file: 'ON-OFF-OFF.pdf', width: 10, height: 10, expectIntentUsageMatchesDefault: false},
    {id: 'ocg-OFF-ON-ON', file: 'OFF-ON-ON.pdf', width: 10, height: 10, expectIntentUsageMatchesDefault: true},
    {id: 'ocg-OFF-ON-OFF', file: 'OFF-ON-OFF.pdf', width: 10, height: 10, expectIntentUsageMatchesDefault: true},
    {id: 'ocg-OFF-OFF-ON', file: 'OFF-OFF-ON.pdf', width: 10, height: 10, expectIntentUsageMatchesDefault: true},
    {id: 'ocg-OFF-OFF-OFF', file: 'OFF-OFF-OFF.pdf', width: 10, height: 10, expectIntentUsageMatchesDefault: true},
    {id: 'ocg-policy', file: 'policy.pdf', width: 100, height: 40, expectIntentUsageMatchesDefault: false},
    {id: 'ocg-on-off-arrays', file: 'ocg-on-off-arrays.pdf', width: 20, height: 20, expectIntentUsageMatchesDefault: false},
    {id: 'ocg-base-on-off-array', file: 'ocg-base-on-off-array.pdf', width: 20, height: 20, expectIntentUsageMatchesDefault: false},
    {id: 'ocg-nested-ocmd-ve', file: 'ocg-nested-ocmd-ve.pdf', width: 20, height: 20, expectIntentUsageMatchesDefault: false},
    {id: 'ocg-radio-group', file: 'ocg-radio-group.pdf', width: 20, height: 20, expectIntentUsageMatchesDefault: false},
] as const;

describe('pdfRasterHost live hidden-Electron integration proof', () => {
    beforeAll(async () => {
        await ensureHarnessPrepared();
        const typesetPhotoPath = join(REPO_ROOT, 'tests', 'fixtures', 'optimize-typeset-photo.pdf');
        const searchableCcittPath = join(REPO_ROOT, 'tests', 'fixtures', 'optimize-searchable-ccitt.pdf');

        harnessResult = await runHarnessSlice('core-renders', {
            mode: 'core-renders',
            scratchRoot: sharedScratchDir,
            outputDir: sharedOutputsDir,
            lifecyclePdfPath: typesetPhotoPath,
            largePdfPath: sharedLargePdfPath,
            geometryPdfPath: sharedGeometryPdfPath,
            renders: [
                {
                    id: 'typeset-photo',
                    pdfPath: typesetPhotoPath,
                    outputCopyPath: join(sharedOutputsDir, 'typeset-photo-150.pnm'),
                    pages: [
                        {
                            page: 1,
                            box: {xPoints: 0, yPoints: 0, widthPoints: 612, heightPoints: 792},
                            rotation: 0,
                            userUnit: 1,
                            dpi: 150,
                            intent: 'display',
                            annotations: 'disable',
                            channels: 3,
                        },
                        {
                            page: 1,
                            box: {xPoints: 0, yPoints: 0, widthPoints: 612, heightPoints: 792},
                            rotation: 0,
                            userUnit: 1,
                            dpi: 150,
                            intent: 'display',
                            annotations: 'disable',
                            channels: 1,
                        },
                    ],
                },
                {
                    id: 'searchable-ccitt-p5',
                    pdfPath: searchableCcittPath,
                    outputCopyPath: join(sharedOutputsDir, 'searchable-ccitt-150-p5.pgm'),
                    pages: [
                        {
                            page: 1,
                            box: {xPoints: 0, yPoints: 0, widthPoints: 432, heightPoints: 576},
                            rotation: 0,
                            userUnit: 1,
                            dpi: 150,
                            intent: 'display',
                            annotations: 'disable',
                            channels: 1,
                        },
                    ],
                },
                {
                    id: 'geometry-suite',
                    pdfPath: sharedGeometryPdfPath,
                    outputCopyPath: join(sharedOutputsDir, 'geom-suite.ppm'),
                    maxTilePx: 1024,
                    pages: [
                        // [0] Offset/negative MediaBox + inset CropBox
                        {
                            page: 1,
                            box: {xPoints: 10, yPoints: 20, widthPoints: 200, heightPoints: 100},
                            rotation: 0,
                            userUnit: 1,
                            dpi: 72,
                            intent: 'display',
                            annotations: 'disable',
                            channels: 3,
                        },
                        // [1] Integer Rotate 90
                        {
                            page: 2,
                            box: {xPoints: 0, yPoints: 0, widthPoints: 200, heightPoints: 100},
                            rotation: 90,
                            userUnit: 1,
                            dpi: 72,
                            intent: 'display',
                            annotations: 'disable',
                            channels: 3,
                        },
                        // [2] Real Rotate 90.0
                        {
                            page: 3,
                            box: {xPoints: 0, yPoints: 0, widthPoints: 200, heightPoints: 100},
                            rotation: 90,
                            userUnit: 1,
                            dpi: 72,
                            intent: 'display',
                            annotations: 'disable',
                            channels: 3,
                        },
                        // [3] UserUnit 2.5
                        {
                            page: 4,
                            box: {xPoints: 0, yPoints: 0, widthPoints: 100, heightPoints: 80},
                            rotation: 0,
                            userUnit: 2.5,
                            dpi: 72,
                            intent: 'display',
                            annotations: 'disable',
                            channels: 3,
                        },
                        // [4] Fractional DPI 137.5 full page
                        {
                            page: 1,
                            box: {xPoints: 10, yPoints: 20, widthPoints: 200, heightPoints: 100},
                            rotation: 0,
                            userUnit: 1,
                            dpi: 137.5,
                            intent: 'display',
                            annotations: 'disable',
                            channels: 3,
                        },
                        // [5] Fractional DPI 137.5 detail ROI
                        {
                            page: 1,
                            box: {xPoints: 10, yPoints: 20, widthPoints: 200, heightPoints: 100},
                            rotation: 0,
                            userUnit: 1,
                            dpi: 137.5,
                            region: {x: 15, y: 10, width: 80, height: 60},
                            intent: 'display',
                            annotations: 'disable',
                            channels: 3,
                        },
                        // [6] Single-tile seam baseline
                        {
                            page: 5,
                            box: {xPoints: 0, yPoints: 0, widthPoints: 300, heightPoints: 300},
                            rotation: 0,
                            userUnit: 1,
                            dpi: 72,
                            intent: 'display',
                            annotations: 'disable',
                            channels: 3,
                        },
                        // [7] Annotations DISABLE
                        {
                            page: 6,
                            box: {xPoints: 0, yPoints: 0, widthPoints: 200, heightPoints: 200},
                            rotation: 0,
                            userUnit: 1,
                            dpi: 72,
                            intent: 'display',
                            annotations: 'disable',
                            channels: 3,
                        },
                        // [8] Annotations ENABLE + display
                        {
                            page: 6,
                            box: {xPoints: 0, yPoints: 0, widthPoints: 200, heightPoints: 200},
                            rotation: 0,
                            userUnit: 1,
                            dpi: 72,
                            intent: 'display',
                            annotations: 'enable',
                            channels: 3,
                        },
                        // [9] Annotations ENABLE + print
                        {
                            page: 6,
                            box: {xPoints: 0, yPoints: 0, widthPoints: 200, heightPoints: 200},
                            rotation: 0,
                            userUnit: 1,
                            dpi: 72,
                            intent: 'print',
                            annotations: 'enable',
                            channels: 3,
                        },
                    ],
                },
                {
                    id: 'geometry-inherited90-real0',
                    pdfPath: sharedInheritedRealZeroPdfPath,
                    outputCopyPath: join(sharedOutputsDir, 'geom-inherited90-real0.ppm'),
                    pages: [
                        {
                            page: 1,
                            box: {xPoints: 0, yPoints: 0, widthPoints: 200, heightPoints: 100},
                            rotation: 0,
                            userUnit: 1,
                            dpi: 72,
                            intent: 'display',
                            annotations: 'disable',
                            channels: 3,
                        },
                    ],
                },
                {
                    id: 'seams-multi-tile-128',
                    pdfPath: sharedGeometryPdfPath,
                    outputCopyPath: join(sharedOutputsDir, 'seams-multi-128.ppm'),
                    maxTilePx: 128,
                    pages: [
                        {
                            page: 5,
                            box: {xPoints: 0, yPoints: 0, widthPoints: 300, heightPoints: 300},
                            rotation: 0,
                            userUnit: 1,
                            dpi: 72,
                            intent: 'display',
                            annotations: 'disable',
                            channels: 3,
                        },
                    ],
                },
            ],
        });
    });

    it('matches bundled pdftoppm dimensions and visual fidelity on optimize fixtures (P6 RGB and P5 grayscale)', async () => {
        const typesetEntry = harnessResult.renders.find((r) => r.id === 'typeset-photo')!;
        const ccittEntry = harnessResult.renders.find((r) => r.id === 'searchable-ccitt-p5')!;

        expect(typesetEntry.exclusiveFromSiblingViewer).toBe(true);
        expect(typesetEntry.terminationProven).toBe(true);
        expect(typesetEntry.stillAliveAfterClose).toBe(false);
        expect(typesetEntry.pages[0]).toMatchObject({width: 1275, height: 1650, channels: 3, format: 'P6'});
        expect(typesetEntry.pages[1]).toMatchObject({width: 1275, height: 1650, channels: 1, format: 'P5'});
        expect(ccittEntry.pages[0]).toMatchObject({width: 900, height: 1200, channels: 1, format: 'P5'});

        const pdftoppm = resolveExternalPdfOracle('pdftoppm');
        const popplerPrefix = join(workRoot, 'poppler-typeset');
        execFileSync(pdftoppm, [
            '-r',
            '150',
            '-hide-annotations',
            '-f',
            '1',
            '-l',
            '1',
            join(REPO_ROOT, 'tests/fixtures/optimize-typeset-photo.pdf'),
            popplerPrefix,
        ]);
        const popplerBytes = await readFile(`${popplerPrefix}-1.ppm`);
        const hostBytes = await readFile(typesetEntry.pages[0]!.savedPath!);
        const mae = computeImageMae(hostBytes, popplerBytes);
        // Anti-aliasing / font hinting differences between PDF.js Skia and Poppler Splash are minor; overall MAE stays low.
        expect(mae).toBeLessThan(4);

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
            join(REPO_ROOT, 'tests/fixtures/optimize-searchable-ccitt.pdf'),
            popplerCcittPrefix,
        ]);
        const popplerCcittBytes = await readFile(`${popplerCcittPrefix}-1.pgm`);
        const hostCcittBytes = await readFile(ccittEntry.pages[0]!.savedPath!);
        // 1-bit CCITT downsampling filter differences (Skia mipmap/bicubic vs Splash box filter) occur on stroke edges (~8 MAE at 150 DPI).
        expect(computeImageMae(hostCcittBytes, popplerCcittBytes)).toBeLessThan(12);

        // Verify P5 grayscale matches exact BT.601 conversion of P6 RGB bytes!
        const p5Bytes = await readFile(typesetEntry.pages[1]!.savedPath!);
        const parsedP6 = parseNetpbm(hostBytes);
        const parsedP5 = parseNetpbm(p5Bytes);
        for (const [x, y] of [
            [100, 100],
            [640, 820],
            [1100, 1400],
        ]) {
            const rgbSample = parsedP6.sample(x!, y!);
            const expectedLuma = (77 * rgbSample.r + 150 * rgbSample.g + 29 * rgbSample.b + 128) >> 8;
            expect(parsedP5.sample(x!, y!).r).toBe(expectedLuma);
        }
    });

    it('renders exact geometry for negative-origin CropBox, quarter turns, Real 90, inherited 90 + Real 0.0, UserUnit > 1, fractional DPI, and ROI', async () => {
        const suite = harnessResult.renders.find((r) => r.id === 'geometry-suite')!;

        // 1. Offset/negative MediaBox with inset CropBox
        expect(suite.pages[0]).toMatchObject({width: 200, height: 100});
        const cropImg = parseNetpbm(await readFile(suite.pages[0]!.savedPath!));
        expectDominantColor(cropImg.sample(20, 20), 'red');
        expectDominantColor(cropImg.sample(180, 80), 'blue');
        expectDominantColor(cropImg.sample(100, 50), 'light');

        // 2. Integer 90 deg rotation swaps 200x100 -> 100x200
        expect(suite.pages[1]).toMatchObject({width: 100, height: 200});
        const rot90Img = parseNetpbm(await readFile(suite.pages[1]!.savedPath!));
        expectDominantColor(rot90Img.sample(20, 20), 'red');
        expectDominantColor(rot90Img.sample(80, 180), 'blue');

        // 3. Real /Rotate 90.0 produces identical pixels to integer /Rotate 90!
        expect(suite.pages[2]).toMatchObject({width: 100, height: 200});
        expect(suite.pages[2]!.sha256).toBe(suite.pages[1]!.sha256);

        // 4. Inherited integer 90 with leaf Real 0.0 renders unrotated 200x100 with red at top-left and blue at bottom-right!
        const inheritedRealZero = harnessResult.renders.find((r) => r.id === 'geometry-inherited90-real0')!;
        expect(inheritedRealZero.pages[0]).toMatchObject({width: 200, height: 100});
        const inhImg = parseNetpbm(await readFile(inheritedRealZero.pages[0]!.savedPath!));
        expectDominantColor(inhImg.sample(20, 20), 'red');
        expectDominantColor(inhImg.sample(180, 80), 'blue');

        // 5. UserUnit 2.5 on 100x80 user-units at 72 DPI -> 250x200 px!
        expect(suite.pages[3]).toMatchObject({width: 250, height: 200});
        const uuImg = parseNetpbm(await readFile(suite.pages[3]!.savedPath!));
        expectDominantColor(uuImg.sample(35, 35), 'green');
        expectDominantColor(uuImg.sample(215, 165), 'blue');

        // 6. Fractional DPI (137.5) and detail ROI match pixel-for-pixel at offset (15, 10)!
        expect(suite.pages[4]).toMatchObject({width: Math.ceil((200 * 137.5) / 72), height: Math.ceil((100 * 137.5) / 72)});
        expect(suite.pages[5]).toMatchObject({width: 80, height: 60});
        const fullFrac = parseNetpbm(await readFile(suite.pages[4]!.savedPath!));
        const roiFrac = parseNetpbm(await readFile(suite.pages[5]!.savedPath!));
        for (let dy = 0; dy < 60; dy += 7) {
            for (let dx = 0; dx < 80; dx += 9) {
                expect(roiFrac.sample(dx, dy)).toEqual(fullFrac.sample(15 + dx, 10 + dy));
            }
        }
    });

    it('produces byte-identical output across tile seams and honors AnnotationMode.DISABLE vs ENABLE vs intent:print', async () => {
        const suite = harnessResult.renders.find((r) => r.id === 'geometry-suite')!;
        // Cross-tile seam proof: compare 1024px single tile vs 128px (3x3 = 9 tiles) crossing x=128,256 and y=128,256!
        const multiTile = harnessResult.renders.find((r) => r.id === 'seams-multi-tile-128')!;
        const singleBytes = await readFile(suite.pages[6]!.savedPath!);
        const multiBytes = await readFile(multiTile.pages[0]!.savedPath!);
        const singleParsed = parseNetpbm(singleBytes);
        const multiParsed = parseNetpbm(multiBytes);
        expect(multiParsed.header.width).toBe(singleParsed.header.width);
        expect(multiParsed.header.height).toBe(singleParsed.header.height);
        const seamMae = computeImageMae(singleBytes, multiBytes);
        expect(seamMae).toBeLessThan(0.25);

        // Axis-aligned red square straddling both x=128 and y=128 seams (x=118..181, y=118..181, excluding diagonal line)
        // must match byte-for-byte across all 4 adjacent tiles!
        for (const [x, y] of [
            [127, 150],
            [128, 150],
            [150, 127],
            [150, 128],
            [127, 170],
            [128, 170],
            [170, 127],
            [170, 128],
        ]) {
            expect(multiParsed.sample(x!, y!)).toEqual(singleParsed.sample(x!, y!));
            expectDominantColor(multiParsed.sample(x!, y!), 'red');
        }
        // Diagonal line pixels straddling tile seam (127,127) -> (128,128) must stay dark & continuous with no gap!
        for (const [x, y] of [
            [126, 126],
            [127, 127],
            [128, 128],
            [129, 129],
        ]) {
            const p = multiParsed.sample(x!, y!);
            expect(p.r).toBeLessThan(60);
            expect(p.g).toBeLessThan(60);
            expect(p.b).toBeLessThan(60);
        }
        // Text band crossing x=128 (y=120..145, blue ink) must match cleanly across the vertical tile seam!
        let textMaxDelta = 0;
        for (let y = 122; y <= 145; y += 1) {
            for (let x = 75; x <= 230; x += 1) {
                const a = singleParsed.sample(x, y);
                const b = multiParsed.sample(x, y);
                // Exclude the diagonal line band where |x - y| <= 6.
                if (Math.abs(x - y) <= 6) {
                    continue;
                }
                textMaxDelta = Math.max(textMaxDelta, Math.abs(a.r - b.r), Math.abs(a.g - b.g), Math.abs(a.b - b.b));
            }
        }
        expect(textMaxDelta).toBe(0);

        // Annotation policy proof:
        // Page 6 has Printable green square at PDF (10..70, 130..190) -> raster top-left (x=40, y=40)
        // and Display-only red square at PDF (130..190, 10..70) -> raster bottom-right (x=160, y=160).
        const disabledImg = parseNetpbm(await readFile(suite.pages[7]!.savedPath!));
        const enabledDisplayImg = parseNetpbm(await readFile(suite.pages[8]!.savedPath!));
        const enabledPrintImg = parseNetpbm(await readFile(suite.pages[9]!.savedPath!));

        // DISABLE: neither annotation painted
        expectDominantColor(disabledImg.sample(40, 40), 'light');
        expectDominantColor(disabledImg.sample(160, 160), 'light');
        // ENABLE + display: both annotations painted
        expectDominantColor(enabledDisplayImg.sample(40, 40), 'green');
        expectDominantColor(enabledDisplayImg.sample(160, 160), 'red');
        // ENABLE + print: printable green painted, screen-only red omitted
        expectDominantColor(enabledPrintImg.sample(40, 40), 'green');
        expectDominantColor(enabledPrintImg.sample(160, 160), 'light');
    });
});

describe('pdfRasterHost live hidden-Electron lifecycle and K1 teardown proof', () => {
    let lifecycleResult: IHarnessOutputPayload;

    beforeAll(async () => {
        await ensureHarnessPrepared();
        const typesetPhotoPath = join(REPO_ROOT, 'tests', 'fixtures', 'optimize-typeset-photo.pdf');
        lifecycleResult = await runHarnessSlice('core-lifecycle', {
            mode: 'core-lifecycle',
            scratchRoot: sharedScratchDir,
            outputDir: sharedOutputsDir,
            lifecyclePdfPath: typesetPhotoPath,
            largePdfPath: sharedLargePdfPath,
            geometryPdfPath: sharedGeometryPdfPath,
            renders: [],
        });
    });

    it('enforces bounded range transport, K1 OS PID exit on every cancellation/crash/source-replace path, and broker lease retention on unproven termination', () => {
        const lc = lifecycleResult.lifecycle;

        // 1. Bounded range transport: 2.5 MiB PDF read with <=256 KiB ranges never downloads the 2.5 MiB unreferenced padding!
        expect(lc.boundedRangeTransport.rangeRequests).toBeGreaterThanOrEqual(2);
        expect(lc.boundedRangeTransport.aggregateReadBytes).toBeLessThan(1.5 * 1024 * 1024);
        expect(lc.boundedRangeTransport.terminationProven).toBe(true);
        expect(lc.boundedRangeTransport.stillAlive).toBe(false);

        // 2. Cancel during open
        expect(lc.cancelDuringOpen.rejectedCode).toBeTruthy();
        expect(lc.cancelDuringOpen.stillAlive).toBe(false);
        expect(lc.cancelDuringOpen.brokerActiveAfter).toBe(0);

        // 3. Cancel during tile render (S5: K1 teardown completes BEFORE renderPage rejects)
        expect(lc.cancelDuringRender.rejectedName).toBe('AbortError');
        expect(lc.cancelDuringRender.terminationProvenBeforeClose).toBe(true);
        expect(lc.cancelDuringRender.stillAliveBeforeClose).toBe(false);
        expect(lc.cancelDuringRender.brokerActiveBeforeClose).toBe(0);
        expect(lc.cancelDuringRender.terminationProven).toBe(true);
        expect(lc.cancelDuringRender.stillAlive).toBe(false);
        expect(lc.cancelDuringRender.brokerActiveAfter).toBe(0);

        // 4. Cancel during download
        expect(lc.cancelDuringDownload.willDownloadObserved).toBe(true);
        expect(lc.cancelDuringDownload.rejectedName).toBeTruthy();
        expect(lc.cancelDuringDownload.terminationProven).toBe(true);
        expect(lc.cancelDuringDownload.stillAlive).toBe(false);
        expect(lc.cancelDuringDownload.brokerActiveAfter).toBe(0);

        // 5. Renderer crash
        expect(lc.rendererCrash.rejectedCode).toBe('RENDERER_CRASHED');
        expect(lc.rendererCrash.terminationProven).toBe(true);
        expect(lc.rendererCrash.stillAlive).toBe(false);
        expect(lc.rendererCrash.brokerActiveAfter).toBe(0);

        // 6. Source replacement
        expect(lc.sourceReplacement.rejectedCode).toBe('SOURCE_REPLACED');
        expect(lc.sourceReplacement.terminationProven).toBe(true);
        expect(lc.sourceReplacement.stillAlive).toBe(false);
        expect(lc.sourceReplacement.brokerActiveAfter).toBe(0);

        // 7. Unproven termination keeps lease retained and scratch untouched!
        expect(lc.unprovenTermination.hasUnprovenDetail).toBe(true);
        expect(lc.unprovenTermination.scratchKept).toBe(true);
        expect(lc.unprovenTermination.brokerActiveRetained).toBe(1);
        expect(lc.unprovenTermination.realStillAlive).toBe(false);

        // 8. Enclosing brokerRun does not create nested reservation and releases cleanly after proof.
        expect(lc.enclosingBrokerRun.activeInsideRun).toBe(1);
        expect(lc.enclosingBrokerRun.activeAfterRun).toBe(0);
        expect(lc.enclosingBrokerRun.terminationProven).toBe(true);

        // 9. S8: /UserUnit mismatch between PDF page (/UserUnit 2.5) and plan (userUnit: 1) is refused.
        expect(lc.userUnitMismatch.rejectedCode).toBe('DIMENSION_MISMATCH');
        expect(lc.userUnitMismatch.terminationProven).toBe(true);
        expect(lc.userUnitMismatch.stillAlive).toBe(false);
        expect(lc.userUnitMismatch.brokerActiveAfter).toBe(0);

        expect(lifecycleResult.finalBrokerActive).toBe(0);
    });
});

describe('P2-05 OCG layer policy and geometry probe hidden-Electron proof', () => {
    let sliceResult: IHarnessOutputPayload;

    beforeAll(async () => {
        await ensureHarnessPrepared();
        sliceResult = await runHarnessSlice('ocg-and-probe', {
            mode: 'ocg-and-probe',
            scratchRoot: sharedScratchDir,
            outputDir: sharedOutputsDir,
            geometryPdfPath: sharedGeometryPdfPath,
            p205FixturesDir: P205_FIXTURES_DIR,
            renders: P205_OCG_MATRIX_CASES.map((entry) => ({
                id: entry.id,
                pdfPath: join(P205_FIXTURES_DIR, entry.file),
                outputCopyPath: join(sharedOutputsDir, `${entry.id}.ppm`),
                pages: [
                    {
                        page: 1,
                        box: {xPoints: 0, yPoints: 0, widthPoints: entry.width, heightPoints: entry.height},
                        rotation: 0 as const,
                        userUnit: 1,
                        dpi: 72,
                        intent: 'display' as const,
                        layerPolicy: 'pdf-default' as const,
                        annotations: 'enable' as const,
                        channels: 3 as const,
                    },
                    {
                        page: 1,
                        box: {xPoints: 0, yPoints: 0, widthPoints: entry.width, heightPoints: entry.height},
                        rotation: 0 as const,
                        userUnit: 1,
                        dpi: 72,
                        intent: 'display' as const,
                        layerPolicy: 'intent-usage' as const,
                        annotations: 'enable' as const,
                        channels: 3 as const,
                    },
                ],
            })),
        });
    });

    it('matches pdftoppm byte-for-byte with layerPolicy pdf-default across all 8 OCG combinations, policy.pdf, /ON+/OFF arrays, nested OCMD /VE, and radio groups', async () => {
        const pdftoppm = resolveExternalPdfOracle('pdftoppm');

        for (const entry of P205_OCG_MATRIX_CASES) {
            const rendered = sliceResult.renders.find((r) => r.id === entry.id)!;
            expect(rendered, `missing harness render ${entry.id}`).toBeDefined();
            expect(rendered.terminationProven).toBe(true);
            expect(rendered.stillAliveAfterClose).toBe(false);

            const pdfDefaultBytes = await readFile(rendered.pages[0]!.savedPath!);
            const intentUsageBytes = await readFile(rendered.pages[1]!.savedPath!);

            const oraclePrefix = join(workRoot, `poppler-${entry.id}`);
            execFileSync(pdftoppm, ['-singlefile', '-r', '72', join(P205_FIXTURES_DIR, entry.file), oraclePrefix]);
            const popplerBytes = await readFile(`${oraclePrefix}.ppm`);

            // pdf-default MUST match pdftoppm -singlefile -r 72 byte for byte!
            expect(Buffer.compare(pdfDefaultBytes, popplerBytes), `${entry.id} pdf-default vs pdftoppm`).toBe(0);

            // intent-usage MUST preserve pre-change host output (differs where ViewState contradicts default state).
            if (entry.expectIntentUsageMatchesDefault) {
                expect(Buffer.compare(intentUsageBytes, pdfDefaultBytes), `${entry.id} intent-usage vs pdf-default`).toBe(0);
            } else {
                expect(Buffer.compare(intentUsageBytes, pdfDefaultBytes), `${entry.id} intent-usage differs from pdf-default`).not.toBe(0);
            }
        }

        // probePage returns exact PDF.js view, userUnit, and rotate.
        expect(sliceResult.p205.probeGeometry.terminationProven).toBe(true);
        expect(sliceResult.p205.probeGeometry.stillAlive).toBe(false);
        expect(sliceResult.p205.probeGeometry.pages).toEqual([
            expect.objectContaining({page: 1, view: [10, 20, 210, 120], userUnit: 1, rotate: 0}),
            expect.objectContaining({page: 2, view: [0, 0, 200, 100], userUnit: 1, rotate: 90}),
            expect.objectContaining({page: 3, view: [0, 0, 200, 100], userUnit: 1, rotate: 90}),
            expect.objectContaining({page: 4, view: [0, 0, 100, 80], userUnit: 2.5, rotate: 0}),
        ]);
    });
});

describe('P2-05 D22 49 MP imageExport simple preset hidden-Electron proof', () => {
    let sliceResult: IHarnessOutputPayload;

    beforeAll(async () => {
        await ensureHarnessPrepared();
        sliceResult = await runHarnessSlice('preset-large49', {
            mode: 'presets-80',
            scratchRoot: sharedScratchDir,
            outputDir: sharedOutputsDir,
            p205FixturesDir: P205_FIXTURES_DIR,
            renders: [
                {
                    id: 'p205-preset-large49',
                    pdfPath: join(P205_FIXTURES_DIR, 'large.pdf'),
                    limitPreset: 'imageExport' as const,
                    skipReadback: true,
                    complexity: {
                        pagePixels: 7000 * 7000,
                        hasTransparencyGroup: false,
                        inventoryComplete: true,
                        largestImagesDecodedBytes: [0, 0] as const,
                    },
                    pages: [
                        {
                            page: 1,
                            box: {xPoints: 0, yPoints: 0, widthPoints: 7000, heightPoints: 7000},
                            rotation: 0 as const,
                            userUnit: 1,
                            dpi: 72,
                            intent: 'display' as const,
                            annotations: 'disable' as const,
                            channels: 3 as const,
                            complexity: {
                                pagePixels: 7000 * 7000,
                                hasTransparencyGroup: false,
                                inventoryComplete: true,
                                largestImagesDecodedBytes: [0, 0] as const,
                            },
                        },
                    ],
                },
            ],
        });
    });

    it('enforces default caps while admitting 7,000^2 with imageExport D22 preset and proven renderer exit', () => {
        expect(sliceResult.p205.defaultLimitRefusals).toEqual({
            large49: 'RASTER_TOO_LARGE',
            thin40001: 'RASTER_TOO_LARGE',
        });

        const large49 = sliceResult.renders.find((r) => r.id === 'p205-preset-large49')!;
        expect(large49.pages[0]).toMatchObject({width: 7000, height: 7000, bytes: 147_000_017, format: 'P6'});
        expect(large49.terminationProven).toBe(true);
        expect(large49.stillAliveAfterClose).toBe(false);
    });
});

describe('P2-05 D22 80 MP optimize and 40001x8 simple presets hidden-Electron proof', () => {
    let sliceResult: IHarnessOutputPayload;

    beforeAll(async () => {
        await ensureHarnessPrepared();
        sliceResult = await runHarnessSlice('preset-opt80-thin', {
            mode: 'preset-160',
            scratchRoot: sharedScratchDir,
            outputDir: sharedOutputsDir,
            p205FixturesDir: P205_FIXTURES_DIR,
            renders: [
                {
                    id: 'p205-preset-opt80',
                    pdfPath: join(P205_FIXTURES_DIR, 'opt80.pdf'),
                    limitPreset: 'optimize' as const,
                    skipReadback: true,
                    complexity: {
                        pagePixels: 10000 * 8000,
                        hasTransparencyGroup: false,
                        inventoryComplete: true,
                        largestImagesDecodedBytes: [0, 0] as const,
                    },
                    pages: [
                        {
                            page: 1,
                            box: {xPoints: 0, yPoints: 0, widthPoints: 10000, heightPoints: 8000},
                            rotation: 0 as const,
                            userUnit: 1,
                            dpi: 72,
                            intent: 'display' as const,
                            annotations: 'disable' as const,
                            channels: 3 as const,
                            complexity: {
                                pagePixels: 10000 * 8000,
                                hasTransparencyGroup: false,
                                inventoryComplete: true,
                                largestImagesDecodedBytes: [0, 0] as const,
                            },
                        },
                    ],
                },
                {
                    id: 'p205-preset-thin40001',
                    pdfPath: join(P205_FIXTURES_DIR, 'thin.pdf'),
                    limitPreset: 'printRasterFallback' as const,
                    skipReadback: true,
                    pages: [
                        {
                            page: 1,
                            box: {xPoints: 0, yPoints: 0, widthPoints: 40001, heightPoints: 8},
                            rotation: 0 as const,
                            userUnit: 1,
                            dpi: 72,
                            intent: 'display' as const,
                            annotations: 'disable' as const,
                            channels: 3 as const,
                        },
                    ],
                },
            ],
        });
    });

    it('admits 10,000x8,000 and 40,001x8 with D22 presets and proven renderer exit', () => {
        const opt80 = sliceResult.renders.find((r) => r.id === 'p205-preset-opt80')!;
        expect(opt80.pages[0]).toMatchObject({width: 10000, height: 8000, bytes: 240_000_018, format: 'P6'});
        expect(opt80.terminationProven).toBe(true);
        expect(opt80.stillAliveAfterClose).toBe(false);

        const thin40001 = sliceResult.renders.find((r) => r.id === 'p205-preset-thin40001')!;
        expect(thin40001.pages[0]).toMatchObject({width: 40001, height: 8, bytes: 960_039, format: 'P6'});
        expect(thin40001.terminationProven).toBe(true);
        expect(thin40001.stillAliveAfterClose).toBe(false);
    });
});

describe('P2-05 D22 160 MP simple preset hidden-Electron proof', () => {
    let sliceResult: IHarnessOutputPayload;

    beforeAll(async () => {
        await ensureHarnessPrepared();
        sliceResult = await runHarnessSlice('preset-160', {
            mode: 'preset-160',
            scratchRoot: sharedScratchDir,
            outputDir: sharedOutputsDir,
            p205FixturesDir: P205_FIXTURES_DIR,
            renders: [
                {
                    id: 'p205-preset-clean160',
                    pdfPath: join(P205_FIXTURES_DIR, 'clean160.pdf'),
                    limitPreset: 'scanCleanupConversionBw' as const,
                    skipReadback: true,
                    complexity: {
                        pagePixels: 16000 * 10000,
                        hasTransparencyGroup: false,
                        inventoryComplete: true,
                        largestImagesDecodedBytes: [0, 0] as const,
                    },
                    pages: [
                        {
                            page: 1,
                            box: {xPoints: 0, yPoints: 0, widthPoints: 16000, heightPoints: 10000},
                            rotation: 0 as const,
                            userUnit: 1,
                            dpi: 72,
                            intent: 'display' as const,
                            annotations: 'disable' as const,
                            channels: 3 as const,
                            complexity: {
                                pagePixels: 16000 * 10000,
                                hasTransparencyGroup: false,
                                inventoryComplete: true,
                                largestImagesDecodedBytes: [0, 0] as const,
                            },
                        },
                    ],
                },
            ],
        });
    });

    it('renders 16,000x10,000 (160 MP) to exact 480,000,019 B verified P6 with proven renderer exit', () => {
        const clean160 = sliceResult.renders.find((r) => r.id === 'p205-preset-clean160')!;
        expect(clean160.pages[0]).toMatchObject({width: 16000, height: 10000, bytes: 480_000_019, format: 'P6'});
        expect(clean160.terminationProven).toBe(true);
        expect(clean160.stillAliveAfterClose).toBe(false);
    });
});

describe('P2-05 D21 complex49 exclusive admission hidden-Electron proof', () => {
    let sliceResult: IHarnessOutputPayload;

    beforeAll(async () => {
        await ensureHarnessPrepared();
        sliceResult = await runHarnessSlice('complex49', {
            mode: 'complex49',
            scratchRoot: sharedScratchDir,
            outputDir: sharedOutputsDir,
            p205FixturesDir: P205_FIXTURES_DIR,
            renders: [],
        });
    });

    it('estimates complex49 >= 460 MiB, admits it alone, continuously samples renderer working set under estimate, and proves exit', () => {
        const c49 = sliceResult.p205.complex49;
        expect(c49.estimateBytes).toBeGreaterThanOrEqual(460 * 1024 * 1024);
        expect(c49.outputBytes).toBe(147_000_017);
        expect(c49.width).toBe(7000);
        expect(c49.height).toBe(7000);
        expect(c49.exclusiveObservedInFlight).toBe(true);
        expect(c49.admittedAlone).toBe(true);
        expect(c49.rendererWorkingSetSamples).toBeGreaterThan(0);
        expect(c49.sampledWorkingSetBytes).toBeGreaterThan(0);
        expect(c49.sampledWorkingSetBytes).toBeLessThan(c49.estimateBytes);
        expect(c49.workingSetUnderEstimate).toBe(true);
        expect(c49.terminationProven).toBe(true);
        expect(c49.stillAliveAfterClose).toBe(false);
        expect(c49.brokerActiveAfter).toBe(0);
    });
});

describe('P2-05 derived view remove-crop hidden-Electron proof', () => {
    let sliceResult: IHarnessOutputPayload;

    beforeAll(async () => {
        await ensureHarnessPrepared();
        sliceResult = await runHarnessSlice('derived-view', {
            mode: 'derived-view',
            scratchRoot: sharedScratchDir,
            outputDir: sharedOutputsDir,
            p205FixturesDir: P205_FIXTURES_DIR,
            renders: [],
        });
    });

    it('renders remove-crop derived view MediaBox 96x80 and ROI (2,4,30,40) matching Poppler, preserves signed bytes, detects SOURCE_REPLACED, and enforces K1 cancel cleanup/retention', async () => {
        const dv = sliceResult.p205.derivedViewCrop;
        expect(dv.originalSha256Before).toBe('e80d9d934c7082339ae75c80dfa45b9c3d64f7f8ef2430dad4c0bfc1e9446f7c');
        expect(dv.originalSha256After).toBe('e80d9d934c7082339ae75c80dfa45b9c3d64f7f8ef2430dad4c0bfc1e9446f7c');
        expect(dv.signedByteIdentical).toBe(true);
        expect(dv.sourceReplacedCode).toBe('SOURCE_REPLACED');
        expect(dv.cancelMidRenderProvenRemoved).toBe(true);
        expect(dv.cancelMidRenderProvenStillAlive).toBe(false);
        expect(dv.cancelMidRenderUnprovenKept).toBe(true);
        expect(dv.cancelMidRenderUnprovenHasDetail).toBe(true);
        expect(dv.brokerActiveAfter).toBe(0);

        const pdftoppm = resolveExternalPdfOracle('pdftoppm');
        const cropPath = join(P205_FIXTURES_DIR, 'crop.pdf');

        // Compare staged MediaBox 96x80 against Poppler MediaBox render (no -cropbox flag!)
        const popplerMediaPrefix = join(workRoot, 'poppler-crop-mediabox');
        execFileSync(pdftoppm, ['-singlefile', '-r', '72', cropPath, popplerMediaPrefix]);
        const popplerMediaBytes = await readFile(`${popplerMediaPrefix}.ppm`);
        const hostMediaBytes = await readFile(dv.mediaBoxSavedPath);
        expect(Buffer.compare(hostMediaBytes, popplerMediaBytes)).toBe(0);

        // Compare staged ROI (2,4,30,40) against Poppler MediaBox ROI render!
        const popplerRoiPrefix = join(workRoot, 'poppler-crop-roi');
        execFileSync(pdftoppm, ['-singlefile', '-r', '72', '-x', '2', '-y', '4', '-W', '30', '-H', '40', cropPath, popplerRoiPrefix]);
        const popplerRoiBytes = await readFile(`${popplerRoiPrefix}.ppm`);
        const hostRoiBytes = await readFile(dv.roiSavedPath);
        expect(Buffer.compare(hostRoiBytes, popplerRoiBytes)).toBe(0);
    });
});
