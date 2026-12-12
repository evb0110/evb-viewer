import { execFileSync, spawnSync } from 'node:child_process';
import { existsSync, readFileSync } from 'node:fs';
import { mkdir, mkdtemp, readFile, rm, writeFile } from 'node:fs/promises';
import { join } from 'node:path';
import esbuild from 'esbuild';
import { desktopWasmDefines } from '@scripts/desktopWasmManifest.mjs';
import { copyBuiltDesktopEngineWorkers } from '@tests/helpers/stageImageCombineWorkers';
import { PDFDocument, PDFName, PDFNumber, PDFString, StandardFonts, rgb } from 'pdf-lib';
import { afterAll, beforeAll, describe, expect, it } from 'vitest';
import { parsePnmHeader } from '@ocr-core/ppmRaster';
import { createProductEnvWithoutPopplerOracle, resolveExternalPdfOracle } from '@tests/helpers/externalPdfOracle';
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
        page.drawRectangle({ x: -40, y: -30, width: 300, height: 200, color: rgb(0.96, 0.96, 0.96) });
        page.drawRectangle({ x: 10, y: 80, width: 40, height: 40, color: rgb(0.9, 0.05, 0.05) });
        page.drawRectangle({ x: 170, y: 20, width: 40, height: 40, color: rgb(0.05, 0.1, 0.9) });
    }

    // Page 2: Quarter turn 90 degrees, MediaBox [0, 0, 200, 100], Red at PDF bottom-left (0..40, 0..40) -> rendered top-left!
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

    // Page 6: Annotations (AnnotationMode.DISABLE vs ENABLE vs intent:'print')
    // Green visible+print annotation at top-left (10..70, 130..190) with appearance stream,
    // plus Red screen-only (no Print flag) annotation at bottom-right (130..190, 10..70) with appearance stream!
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
                F: 4, // Print flag set
                AP: { N: makeAppearance(0.05, 0.8, 0.1) },
                Contents: PDFString.of('Printable green stamp'),
            }),
        );
        const redScreenOnlyAnnot = pdf.context.register(
            pdf.context.obj({
                Type: PDFName.of('Annot'),
                Subtype: PDFName.of('Square'),
                Rect: [130, 10, 190, 70],
                F: 0, // Print flag NOT set (display-only)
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
    // Leaf Real 0.0 overrides inherited integer 90 -> canonical rotation is 0!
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
    // Add an unreferenced 2.5 MiB padding stream so full-file reads exceed 2.5 MiB while page 1 only needs header+tail+page1!
    const padding = new Uint8Array(2.5 * 1024 * 1024);
    for (let i = 0; i < padding.length; i += 4096) {
        padding[i] = (i >>> 12) & 0xff;
    }
    pdf.context.register(pdf.context.stream(padding));
    await writeFile(outputPath, await pdf.save({ useObjectStreams: false }));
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
        cancelDuringOpen: { rejectedCode: string | null; capturedPid: number; stillAlive: boolean; brokerActiveAfter: number };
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
        rendererCrash: { rejectedCode: string | null; terminationProven: boolean; stillAlive: boolean; brokerActiveAfter: number };
        sourceReplacement: { rejectedCode: string | null; terminationProven: boolean; stillAlive: boolean; brokerActiveAfter: number };
        unprovenTermination: {
            hasUnprovenDetail: boolean;
            scratchKept: boolean;
            brokerActiveRetained: number;
        };
        enclosingBrokerRun: { activeInsideRun: number; activeAfterRun: number; terminationProven: boolean };
        userUnitMismatch: { rejectedCode: string | null; terminationProven: boolean; stillAlive: boolean; brokerActiveAfter: number };
    };
    p205: {
        probeGeometry: {
            pages: Array<{ page: number; view: [number, number, number, number]; userUnit: number; rotate: number }>;
            terminationProven: boolean;
            stillAlive: boolean;
        };
        defaultLimitRefusals: { large49: string | null; thin40001: string | null };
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
    await mkdir(devkitTmp, { recursive: true });
    workRoot = await mkdtemp(join(devkitTmp, 'w05-raster-int-'));
    const fixturesDir = join(workRoot, 'fixtures');
    sharedOutputsDir = join(workRoot, 'outputs');
    sharedScratchDir = join(workRoot, 'scratch');
    await mkdir(fixturesDir, { recursive: true });
    await mkdir(sharedOutputsDir, { recursive: true });
    await mkdir(sharedScratchDir, { recursive: true });

    sharedGeometryPdfPath = join(fixturesDir, 'geometry.pdf');
    sharedInheritedRealZeroPdfPath = join(fixturesDir, 'inherited-rot90-real0.pdf');
    sharedLargePdfPath = join(fixturesDir, 'large-range.pdf');
    await Promise.all([
        buildGeometryFixturePdf(sharedGeometryPdfPath),
        buildInheritedRotateRealZeroPdf(sharedInheritedRealZeroPdfPath),
        buildLargeRangePdf(sharedLargePdfPath),
    ]);

    const bundledHarnessPath = join(workRoot, 'harness-main.mjs');
    await copyBuiltDesktopEngineWorkers(REPO_ROOT, workRoot);
    await esbuild.build({
        entryPoints: [HARNESS_ENTRY],
        bundle: true,
        platform: 'node',
        format: 'esm',
        outfile: bundledHarnessPath,
        tsconfig: join(REPO_ROOT, 'tsconfig.base.json'),
        define: desktopWasmDefines(REPO_ROOT),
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
        sharedElectronBin = buildElectronExecutablePath({ rootDir: REPO_ROOT });
        sharedCommand = process.platform === 'linux' && !process.env.DISPLAY ? 'xvfb-run' : sharedElectronBin;
    }
}

async function runHarnessSlice(sliceName: string, inputSpec: Record<string, unknown>): Promise<IHarnessOutputPayload> {
    await ensureHarnessPrepared();
    const inputJsonPath = join(workRoot, `input-${sliceName}.json`);
    const outputJsonPath = join(workRoot, `output-${sliceName}.json`);
    const userDataDir = join(workRoot, `electron-user-data-${sliceName}`);
    await writeFile(inputJsonPath, JSON.stringify(inputSpec), 'utf8');

    const linuxSandboxArgs = process.platform === 'linux' ? ['--no-sandbox', '--disable-setuid-sandbox'] : [];
    const args =
        process.platform === 'darwin'
            ? [`--user-data-dir=${userDataDir}`, sharedAppPath]
            : process.platform === 'linux' && !process.env.DISPLAY
              ? ['-a', sharedElectronBin, ...linuxSandboxArgs, `--user-data-dir=${userDataDir}`, sharedAppPath]
              : [...linuxSandboxArgs, `--user-data-dir=${userDataDir}`, sharedAppPath];

    const run = spawnSync(sharedCommand, args, {
        cwd: REPO_ROOT,
        env: {
            ...createProductEnvWithoutPopplerOracle(sanitizeElectronLaunchEnv(process.env), { shadowDirRoot: userDataDir }),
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
        await rm(workRoot, { recursive: true, force: true }).catch(() => undefined);
    }
});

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
                            box: { xPoints: 0, yPoints: 0, widthPoints: 612, heightPoints: 792 },
                            rotation: 0,
                            userUnit: 1,
                            dpi: 150,
                            intent: 'display',
                            annotations: 'disable',
                            channels: 3,
                        },
                        {
                            page: 1,
                            box: { xPoints: 0, yPoints: 0, widthPoints: 612, heightPoints: 792 },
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
                            box: { xPoints: 0, yPoints: 0, widthPoints: 432, heightPoints: 576 },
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
                            box: { xPoints: 10, yPoints: 20, widthPoints: 200, heightPoints: 100 },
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
                            box: { xPoints: 0, yPoints: 0, widthPoints: 200, heightPoints: 100 },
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
                            box: { xPoints: 0, yPoints: 0, widthPoints: 200, heightPoints: 100 },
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
                            box: { xPoints: 0, yPoints: 0, widthPoints: 100, heightPoints: 80 },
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
                            box: { xPoints: 10, yPoints: 20, widthPoints: 200, heightPoints: 100 },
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
                            box: { xPoints: 10, yPoints: 20, widthPoints: 200, heightPoints: 100 },
                            rotation: 0,
                            userUnit: 1,
                            dpi: 137.5,
                            region: { x: 15, y: 10, width: 80, height: 60 },
                            intent: 'display',
                            annotations: 'disable',
                            channels: 3,
                        },
                        // [6] Single-tile seam baseline
                        {
                            page: 5,
                            box: { xPoints: 0, yPoints: 0, widthPoints: 300, heightPoints: 300 },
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
                            box: { xPoints: 0, yPoints: 0, widthPoints: 200, heightPoints: 200 },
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
                            box: { xPoints: 0, yPoints: 0, widthPoints: 200, heightPoints: 200 },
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
                            box: { xPoints: 0, yPoints: 0, widthPoints: 200, heightPoints: 200 },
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
                            box: { xPoints: 0, yPoints: 0, widthPoints: 200, heightPoints: 100 },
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
                            box: { xPoints: 0, yPoints: 0, widthPoints: 300, heightPoints: 300 },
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
        expect(typesetEntry.pages[0]).toMatchObject({ width: 1275, height: 1650, channels: 3, format: 'P6' });
        expect(typesetEntry.pages[1]).toMatchObject({ width: 1275, height: 1650, channels: 1, format: 'P5' });
        expect(ccittEntry.pages[0]).toMatchObject({ width: 900, height: 1200, channels: 1, format: 'P5' });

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

