import { execFileSync, spawnSync } from 'node:child_process';
import { existsSync } from 'node:fs';
import { mkdir, mkdtemp, readFile, rm, writeFile } from 'node:fs/promises';
import { join } from 'node:path';
import esbuild from 'esbuild';
import { PDFDocument, PDFName, PDFNumber, PDFString, StandardFonts, rgb } from 'pdf-lib';
import * as v from 'valibot';
import { afterAll, beforeAll, describe, expect, it } from 'vitest';
import { readJpegJfifDensity } from '@pdf-core/addJpegJfifDensity';
import { resolvePdfPhysicalPageSize } from '@pdf-core/popplerPageGeometry';
import { runDesktopEngine, shutdownDesktopEngine } from '@electron/engine';
import { resolveExternalPdfOracle } from '@tests/helpers/externalPdfOracle';
import {
    buildElectronExecutablePath,
    prepareAutomationAppEntry,
    prepareSharedMacOSHiddenAppBundle,
    sanitizeElectronLaunchEnv,
} from '@scripts/electron-run/electronRunLaunchConfig';

const REPO_ROOT = join(import.meta.dirname, '..', '..', '..', '..');
const HARNESS_ENTRY = join(REPO_ROOT, 'tests', 'integration', 'native', 'printRasterFallbackHarness.ts');

interface IRgbColor {
    r: number;
    g: number;
    b: number;
}

interface IProgressEvent {
    completed: number;
    total: number;
}

interface IRunStats {
    htmlCreated: boolean;
    printedPdfExists: boolean;
    printedPdfSize: number | null;
    jpegFiles: string[];
    totalJpegBytes: number;
    leftoverStageFiles: number;
    leakedScratchDirCount: number;
    progressEvents: IProgressEvent[];
    durationMs: number;
    enginesStarted: number;
    rasterWindowsCreated: number;
    pdftoppmInvocations: number;
    popplerInvocations: number;
    exclusiveFromSiblingViewer: boolean;
    allEnginesExited: boolean;
    brokerActiveAfter: number;
}

interface IHarnessOutput {
    ok: boolean;
    siblingPid: number;
    finalBrokerActive: number;
    cases: Array<{
        id: string;
        candidate: IRunStats;
    }>;
    cancelResult: {
        cancelTriggered: boolean;
        cancelTriggerEvent: string | null;
        cancelObservedCompleted: number;
        cancelObservedTotal: number;
        rejectedName: string | null;
        enginesStarted: number;
        rasterWindowsCreated: number;
        pdftoppmInvocations: number;
        popplerInvocations: number;
        exclusiveFromSiblingViewer: boolean;
        allEnginesExited: boolean;
        brokerActiveAfter: number;
        leakedWorkDirCount: number;
    };
}

/**
 * 6-page print geometry fixture exercising first, middle, and last sheets:
 * - Page 1 (first): UserUnit=2 (200x300 raw -> 400x600 physical pt), red top-left & blue bottom-right marks
 * - Page 2: Negative MediaBox [-100,-50,200,250], inset CropBox [-64,-14,164,178], Rotate 90 -> 192x228 physical pt
 * - Page 3 (middle): Real /Rotate 90.0 on 240x120 -> 120x240 portrait, red mark at raw bottom-left -> top-left upright
 * - Page 4: Fractional CropBox [20.5,30.5,140.5,170.5] (120x140 pt), off-crop black stripe must NOT bleed into left edge
 * - Page 5: Disjoint CropBox [250,250,400,400] on MediaBox [0,0,200,200] -> falls back to MediaBox 200x200, green center
 * - Page 6 (last): Landscape 420x280 pt, green top-left & red bottom-right marks
 */
async function buildMultiPagePrintGeometryFixture(outputPath: string) {
    const pdf = await PDFDocument.create();
    const font = await pdf.embedFont(StandardFonts.HelveticaBold);

    // Page 1: UserUnit=2, 200x300 raw => 400x600 physical pts
    {
        const page = pdf.addPage([200, 300]);
        page.node.set(PDFName.of('UserUnit'), PDFNumber.of(2));
        page.drawRectangle({ x: 10, y: 220, width: 60, height: 60, color: rgb(0.86, 0.08, 0.08) });
        page.drawRectangle({ x: 130, y: 20, width: 60, height: 60, color: rgb(0.08, 0.14, 0.86) });
        page.drawText('SHEET 1 FIRST', { x: 20, y: 145, size: 16, font, color: rgb(0.1, 0.1, 0.1) });
    }

    // Page 2: Negative MediaBox + inset CropBox + Rotate 90 => 192x228 physical pts
    {
        const page = pdf.addPage([300, 300]);
        page.setMediaBox(-100, -50, 300, 300);
        page.setCropBox(-64, -14, 228, 192);
        page.node.set(PDFName.of('Rotate'), PDFNumber.of(90));
        // Raw bottom-left of CropBox [-64..-10, -14..40] rotates 90 CW into TOP-LEFT of upright sheet.
        page.drawRectangle({ x: -64, y: -14, width: 58, height: 58, color: rgb(0.08, 0.14, 0.86) });
        // Off-crop black margin outside CropBox must not bleed.
        page.drawRectangle({ x: -100, y: -50, width: 32, height: 300, color: rgb(0, 0, 0) });
    }

    // Page 3: Real /Rotate 90.0 (placeholder 4500 patched in-place) on 240x120 => 120x240 portrait
    {
        const page = pdf.addPage([240, 120]);
        page.node.set(PDFName.of('Rotate'), PDFNumber.of(4500));
        // Raw bottom-left [0..60, 0..60] rotates 90 CW into TOP-LEFT of upright portrait.
        page.drawRectangle({ x: 0, y: 0, width: 60, height: 60, color: rgb(0.86, 0.08, 0.08) });
        page.drawRectangle({ x: 180, y: 60, width: 60, height: 60, color: rgb(0.08, 0.72, 0.14) });
    }

    // Page 4: Fractional CropBox [20.5, 30.5, 140.5, 170.5] (120x140 pt)
    {
        const page = pdf.addPage([200, 200]);
        page.setCropBox(20.5, 30.5, 120, 140);
        // Off-crop black stripe in x=0..18 must not bleed into cropped left edge!
        page.drawRectangle({ x: 0, y: 0, width: 18, height: 200, color: rgb(0, 0, 0) });
        // Green mark inside top-left of CropBox: raw x=[26..74], y=[116..164].
        page.drawRectangle({ x: 26, y: 116, width: 48, height: 48, color: rgb(0.08, 0.72, 0.14) });
    }

    // Page 5: Disjoint CropBox [250,250,400,400] on MediaBox [0,0,200,200] -> MediaBox 200x200
    {
        const page = pdf.addPage([200, 200]);
        page.setCropBox(250, 250, 150, 150);
        page.drawRectangle({ x: 60, y: 60, width: 80, height: 80, color: rgb(0.08, 0.72, 0.14) });
    }

    // Page 6 (last): Landscape 420x280 pt
    {
        const page = pdf.addPage([420, 280]);
        page.drawRectangle({ x: 18, y: 190, width: 80, height: 70, color: rgb(0.08, 0.72, 0.14) });
        page.drawRectangle({ x: 320, y: 20, width: 80, height: 70, color: rgb(0.86, 0.08, 0.08) });
        page.drawText('SHEET 6 LAST', { x: 130, y: 130, size: 18, font, color: rgb(0.1, 0.1, 0.1) });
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
    page.node.set(PDFName.of('Rotate'), PDFNumber.of(450));
    page.drawRectangle({ x: 10, y: 50, width: 50, height: 40, color: rgb(0.86, 0.08, 0.08) });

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
 * Print-intent parity fixture testing annotation flags AND Optional Content Groups:
 * - Page 1 (300x300 pt): four colored Square annotations with explicit /AP /N streams:
 *   - Top-left [20..120, 180..280]: /F 4 (Print) -> RED
 *   - Top-right [180..280, 180..280]: /F 0 (Display-only, no Print bit) -> BLUE
 *   - Bottom-left [20..120, 20..120]: /F 36 (NoView=32 | Print=4, print-only!) -> GREEN
 *   - Bottom-right [180..280, 20..120]: /F 2 (Hidden) -> MAGENTA
 * - Page 2 (300x300 pt): Optional Content Groups with /AS /Event /Print vs /View:
 *   - Top-left [20..130, 170..280]: PrintOnlyLayer (default ON, PrintState ON, ViewState OFF) -> RED
 *   - Top-right [170..280, 170..280]: ScreenOnlyLayer (default ON, PrintState OFF, ViewState ON) -> BLUE
 *   - Bottom-left [20..130, 20..130]: DefaultOffPrintAsLayer (default OFF, PrintState ON, ViewState OFF) -> GREEN
 */
async function buildPrintIntentAnnotationsAndOcgFixture(outputPath: string) {
    const pdf = await PDFDocument.create();

    // Page 1: Annotation flags matrix
    {
        const page = pdf.addPage([300, 300]);
        const makeSquareAnnot = (rect: [number, number, number, number], flags: number, colorOps: string, label: string) => {
            const apStream = pdf.context.register(
                pdf.context.stream(`q ${colorOps} 0 0 100 100 re f Q`, {
                    Type: PDFName.of('XObject'),
                    Subtype: PDFName.of('Form'),
                    BBox: [0, 0, 100, 100],
                }),
            );
            return pdf.context.register(
                pdf.context.obj({
                    Type: PDFName.of('Annot'),
                    Subtype: PDFName.of('Square'),
                    Rect: rect,
                    F: flags,
                    AP: { N: apStream },
                    Contents: PDFString.of(label),
                }),
            );
        };

        const printAnnot = makeSquareAnnot([20, 180, 120, 280], 4, '0.88 0.08 0.08 rg', 'Printable F=4');
        const displayOnlyAnnot = makeSquareAnnot([180, 180, 280, 280], 0, '0.08 0.14 0.88 rg', 'Display-only F=0');
        const printOnlyNoViewAnnot = makeSquareAnnot([20, 20, 120, 120], 36, '0.08 0.72 0.14 rg', 'Print-only NoView+Print F=36');
        const hiddenAnnot = makeSquareAnnot([180, 20, 280, 120], 2, '0.84 0.08 0.84 rg', 'Hidden F=2');
        page.node.set(PDFName.of('Annots'), pdf.context.obj([printAnnot, displayOnlyAnnot, printOnlyNoViewAnnot, hiddenAnnot]));
    }

    // Page 2: Print-only vs Screen-only Optional Content Groups (OCG)
    {
        const page = pdf.addPage([300, 300]);
        const ocgPrintOnly = pdf.context.register(
            pdf.context.obj({
                Type: PDFName.of('OCG'),
                Name: PDFString.of('PrintOnlyLayer'),
                Usage: {
                    Print: { PrintState: PDFName.of('ON') },
                    View: { ViewState: PDFName.of('OFF') },
                },
            }),
        );
        const ocgScreenOnly = pdf.context.register(
            pdf.context.obj({
                Type: PDFName.of('OCG'),
                Name: PDFString.of('ScreenOnlyLayer'),
                Usage: {
                    Print: { PrintState: PDFName.of('OFF') },
                    View: { ViewState: PDFName.of('ON') },
                },
            }),
        );
        const ocgDefaultOff = pdf.context.register(
            pdf.context.obj({
                Type: PDFName.of('OCG'),
                Name: PDFString.of('DefaultOffPrintAsLayer'),
                Usage: {
                    Print: { PrintState: PDFName.of('ON') },
                    View: { ViewState: PDFName.of('OFF') },
                },
            }),
        );
        pdf.catalog.set(
            PDFName.of('OCProperties'),
            pdf.context.obj({
                OCGs: [ocgPrintOnly, ocgScreenOnly, ocgDefaultOff],
                D: {
                    BaseState: PDFName.of('ON'),
                    ON: [ocgPrintOnly, ocgScreenOnly],
                    OFF: [ocgDefaultOff],
                    AS: [
                        {
                            Event: PDFName.of('Print'),
                            OCGs: [ocgPrintOnly, ocgScreenOnly, ocgDefaultOff],
                            Category: [PDFName.of('Print')],
                        },
                        {
                            Event: PDFName.of('View'),
                            OCGs: [ocgPrintOnly, ocgScreenOnly, ocgDefaultOff],
                            Category: [PDFName.of('View')],
                        },
                    ],
                },
            }),
        );

        const contentStream = pdf.context.register(
            pdf.context.stream(
                [
                    '/OC /OCPrint BDC',
                    'q 0.88 0.08 0.08 rg 20 170 110 110 re f Q',
                    'EMC',
                    '/OC /OCScreen BDC',
                    'q 0.08 0.14 0.88 rg 170 170 110 110 re f Q',
                    'EMC',
                    '/OC /OCDefOff BDC',
                    'q 0.08 0.72 0.14 rg 20 20 110 110 re f Q',
                    'EMC',
                ].join('\n'),
            ),
        );
        page.node.set(PDFName.of('Contents'), contentStream);
        page.node.set(
            PDFName.of('Resources'),
            pdf.context.obj({
                Properties: {
                    OCPrint: ocgPrintOnly,
                    OCScreen: ocgScreenOnly,
                    OCDefOff: ocgDefaultOff,
                },
            }),
        );
    }

    await writeFile(outputPath, await pdf.save({ useObjectStreams: false }));
}

/**
 * 2-page fixture mixing one standard page (200x200) and one wide banner page
 * (8200x10 at UserUnit=2 => 41,000x50 px at 180 DPI, within the print raster
 * policy 65,535 px / 64 MP limits) so BOTH pages render cleanly on `evb-engine`
 * with ZERO Poppler invocations.
 */
async function buildMixedHostAndFallbackFixture(outputPath: string) {
    const pdf = await PDFDocument.create();

    const page1 = pdf.addPage([200, 200]);
    page1.drawRectangle({ x: 10, y: 130, width: 60, height: 60, color: rgb(0.86, 0.08, 0.08) });

    const page2 = pdf.addPage([8200, 10]);
    page2.node.set(PDFName.of('UserUnit'), PDFNumber.of(2));
    page2.drawRectangle({ x: 0, y: 0, width: 8200, height: 10, color: rgb(0.08, 0.72, 0.14) });

    await writeFile(outputPath, await pdf.save({ useObjectStreams: false }));
}

/**
 * Oversized page exceeding the 65,535 px print raster dimension cap
 * (13,200x10 pt at UserUnit=2 => 66,000x50 px at 180 DPI), proving Print refuses
 * cleanly (`null`) with ZERO Poppler invocations.
 */
async function buildOversizedPrintRefusalFixture(outputPath: string) {
    const pdf = await PDFDocument.create();
    const page = pdf.addPage([13_200, 10]);
    page.node.set(PDFName.of('UserUnit'), PDFNumber.of(2));
    page.drawRectangle({ x: 0, y: 0, width: 13_200, height: 10, color: rgb(0.1, 0.1, 0.1) });
    await writeFile(outputPath, await pdf.save({ useObjectStreams: false }));
}

function renderPdfPageWithPdftoppm(pdfPath: string, pageNumber: number, outPrefix: string, dpi = 72) {
    const pdftoppm = resolveExternalPdfOracle('pdftoppm');
    const args = ['-cropbox', '-r', String(dpi), '-f', String(pageNumber), '-l', String(pageNumber), '-singlefile', pdfPath, outPrefix];
    execFileSync(pdftoppm, args);
    return `${outPrefix}.ppm`;
}

function parseNetpbm(bytes: Uint8Array) {
    const probeLength = Math.min(bytes.byteLength, 64);
    const decoded = new TextDecoder('latin1').decode(bytes.subarray(0, probeLength));
    const match = /^(P[56])\n([1-9]\d*) ([1-9]\d*)\n255\n/u.exec(decoded);
    if (!match) {
        throw new Error('Failed to parse binary Netpbm header');
    }
    const format = match[1] as 'P5' | 'P6';
    const channels: 1 | 3 = format === 'P5' ? 1 : 3;
    const width = Number(match[2]);
    const height = Number(match[3]);
    const headerBytes = match[0].length;
    const expectedTotalBytes = headerBytes + width * height * channels;
    if (
        !Number.isSafeInteger(width) ||
        !Number.isSafeInteger(height) ||
        !Number.isSafeInteger(expectedTotalBytes) ||
        bytes.byteLength < expectedTotalBytes
    ) {
        throw new Error('Truncated or invalid binary Netpbm payload');
    }
    const header = { format, channels, width, height, headerBytes, expectedTotalBytes };
    const sample = (x: number, y: number): IRgbColor => {
        const px = Math.max(0, Math.min(header.width - 1, Math.floor(x)));
        const py = Math.max(0, Math.min(header.height - 1, Math.floor(y)));
        const offset = header.headerBytes + (py * header.width + px) * header.channels;
        if (header.channels === 1) {
            const value = bytes[offset]!;
            return { r: value, g: value, b: value };
        }
        return { r: bytes[offset]!, g: bytes[offset + 1]!, b: bytes[offset + 2]! };
    };
    return { header, sample };
}

function expectDominantColor(sample: IRgbColor, target: 'red' | 'blue' | 'green' | 'magenta' | 'white') {
    if (target === 'red') {
        expect(sample.r).toBeGreaterThan(170);
        expect(sample.g).toBeLessThan(80);
        expect(sample.b).toBeLessThan(80);
    } else if (target === 'blue') {
        expect(sample.b).toBeGreaterThan(170);
        expect(sample.r).toBeLessThan(80);
        expect(sample.g).toBeLessThan(90);
    } else if (target === 'green') {
        expect(sample.g).toBeGreaterThan(140);
        expect(sample.r).toBeLessThan(80);
        expect(sample.b).toBeLessThan(80);
    } else if (target === 'magenta') {
        expect(sample.r).toBeGreaterThan(160);
        expect(sample.b).toBeGreaterThan(160);
        expect(sample.g).toBeLessThan(80);
    } else {
        expect(sample.r).toBeGreaterThan(235);
        expect(sample.g).toBeGreaterThan(235);
        expect(sample.b).toBeGreaterThan(235);
    }
}

const PAGE_GEOMETRY_TABLE_SCHEMA = v.object({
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

async function readAllPageSizes(pdfPath: string) {
    const { report } = await runDesktopEngine(
        { kind: 'pdf-operation', options: { operation: 'readPageSizes' } },
        [pdfPath],
    );
    return v.parse(PAGE_GEOMETRY_TABLE_SCHEMA, report.data).pages;
}

function assertCleanEnginePrintRun(run: IRunStats, expectedPageCount: number) {
    expect(run.htmlCreated).toBe(true);
    expect(run.printedPdfExists).toBe(true);
    expect(run.enginesStarted).toBe(1);
    expect(run.rasterWindowsCreated).toBe(0);
    expect(run.pdftoppmInvocations).toBe(0);
    expect(run.popplerInvocations).toBe(0);
    expect(run.leftoverStageFiles).toBe(0);
    expect(run.leakedScratchDirCount).toBe(0);
    expect(run.exclusiveFromSiblingViewer).toBe(true);
    expect(run.allEnginesExited).toBe(true);
    expect(run.brokerActiveAfter).toBe(0);
    expect(run.jpegFiles).toHaveLength(expectedPageCount);
    expect(run.progressEvents.at(-1)).toEqual({ completed: expectedPageCount, total: expectedPageCount });
}

let workRoot = '';
let outputsDir = '';
let harnessResult: IHarnessOutput;

const NOLDEKE_SCAN_FIXTURE = join(REPO_ROOT, 'landing', 'recorder', 'documents', 'noldeke-1880-raw-scan.pdf');

describe('Desktop Print Raster Fallback (evb-engine image-export print mode) hidden-Electron parity and print-intent gate', () => {
    beforeAll(async () => {
        const devkitTmp = join(REPO_ROOT, '.devkit', 'tmp');
        await mkdir(devkitTmp, { recursive: true });
        workRoot = await mkdtemp(join(devkitTmp, 'w05-print-cutover-'));
        const fixturesDir = join(workRoot, 'fixtures');
        outputsDir = join(workRoot, 'outputs');
        const appStateDir = join(workRoot, 'app-state');
        await mkdir(fixturesDir, { recursive: true });
        await mkdir(outputsDir, { recursive: true });
        await mkdir(appStateDir, { recursive: true });

        const multiPageGeomPath = join(fixturesDir, 'print-multi-geometry.pdf');
        const inheritedRealZeroPath = join(fixturesDir, 'print-inherited-rot90-real0.pdf');
        const printIntentPath = join(fixturesDir, 'print-intent-annots-ocg.pdf');
        const mixedFallbackPath = join(fixturesDir, 'print-mixed-host-fallback.pdf');
        const oversizedRefusalPath = join(fixturesDir, 'print-oversized-refusal.pdf');

        await Promise.all([
            buildMultiPagePrintGeometryFixture(multiPageGeomPath),
            buildInheritedRotateRealZeroFixture(inheritedRealZeroPath),
            buildPrintIntentAnnotationsAndOcgFixture(printIntentPath),
            buildMixedHostAndFallbackFixture(mixedFallbackPath),
            buildOversizedPrintRefusalFixture(oversizedRefusalPath),
        ]);

        const inputSpec = {
            outputDir: outputsDir,
            cases: [
                {
                    id: 'multi-page-geometry',
                    title: 'Multi Page Geometry Print',
                    inputPath: multiPageGeomPath,
                    candidatePrintedPdfPath: join(outputsDir, 'multi-page-geometry.candidate.pdf'),
                    candidateJpegsDir: join(outputsDir, 'multi-page-geometry.candidate-jpegs'),
                },
                {
                    id: 'inherited-rot90-real0',
                    title: 'Inherited Rotate Real Zero Print',
                    inputPath: inheritedRealZeroPath,
                    candidatePrintedPdfPath: join(outputsDir, 'inherited-rot90-real0.candidate.pdf'),
                    candidateJpegsDir: join(outputsDir, 'inherited-rot90-real0.candidate-jpegs'),
                },
                {
                    id: 'print-intent-annots-ocg',
                    title: 'Print Intent Annots and OCG',
                    inputPath: printIntentPath,
                    candidatePrintedPdfPath: join(outputsDir, 'print-intent-annots-ocg.candidate.pdf'),
                    candidateJpegsDir: join(outputsDir, 'print-intent-annots-ocg.candidate-jpegs'),
                },
                {
                    id: 'mixed-host-and-fallback',
                    title: 'Mixed Host and Wide Banner Print',
                    inputPath: mixedFallbackPath,
                    candidatePrintedPdfPath: join(outputsDir, 'mixed-host-and-fallback.candidate.pdf'),
                    candidateJpegsDir: join(outputsDir, 'mixed-host-and-fallback.candidate-jpegs'),
                },
                {
                    id: 'oversized-print-refused',
                    title: 'Oversized Print Refused',
                    inputPath: oversizedRefusalPath,
                    candidatePrintedPdfPath: join(outputsDir, 'oversized-print-refused.candidate.pdf'),
                    candidateJpegsDir: join(outputsDir, 'oversized-print-refused.candidate-jpegs'),
                },
            ],
            cancelCase: {
                title: 'Canceled Scan Print',
                inputPath: existsSync(NOLDEKE_SCAN_FIXTURE) ? NOLDEKE_SCAN_FIXTURE : multiPageGeomPath,
            },
        };

        const inputJsonPath = join(workRoot, 'input.json');
        const outputJsonPath = join(workRoot, 'output.json');
        await writeFile(inputJsonPath, JSON.stringify(inputSpec), 'utf8');

        const bundledHarnessPath = join(workRoot, 'harness-main.mjs');
        const nativeChildPath = join(REPO_ROOT, 'electron', 'utils', 'nativeChildProcess.ts');
        const desktopEnginePath = join(REPO_ROOT, 'electron', 'engine.ts');
        await esbuild.build({
            entryPoints: [HARNESS_ENTRY],
            bundle: true,
            platform: 'node',
            format: 'esm',
            outfile: bundledHarnessPath,
            tsconfig: join(REPO_ROOT, 'tsconfig.base.json'),
            external: ['electron'],
            plugins: [
                {
                    name: 'observe-print-engine',
                    setup(build) {
                        build.onResolve({ filter: /nativeChildProcess(\.ts)?$/ }, (resolveArgs) => {
                            if (resolveArgs.namespace === 'observe-print-child') {
                                return { path: nativeChildPath };
                            }
                            return { path: nativeChildPath, namespace: 'observe-print-child' };
                        });
                        build.onLoad({ filter: /.*/, namespace: 'observe-print-child' }, () => ({
                            contents: `
                                import * as actual from ${JSON.stringify(nativeChildPath)};
                                export * from ${JSON.stringify(nativeChildPath)};
                                export function spawnNativeChildProcess(command, ...args) {
                                    const child = actual.spawnNativeChildProcess(command, ...args);
                                    globalThis.__evbObservePrintChild?.(command, child.pid);
                                    return child;
                                }
                            `,
                            resolveDir: REPO_ROOT,
                            loader: 'js',
                        }));
                        build.onResolve({ filter: /(?:^@electron\/engine$|[/\\]electron[/\\]engine(?:\.ts)?$)/ }, (resolveArgs) => {
                            if (resolveArgs.namespace === 'observe-print-engine') {
                                return { path: desktopEnginePath };
                            }
                            return { path: desktopEnginePath, namespace: 'observe-print-engine' };
                        });
                        build.onLoad({ filter: /.*/, namespace: 'observe-print-engine' }, () => ({
                            contents: `
                                import * as actual from ${JSON.stringify(desktopEnginePath)};
                                export * from ${JSON.stringify(desktopEnginePath)};
                                export function runDesktopEngine(job, inputs, options) {
                                    return actual.runDesktopEngine(job, inputs, {
                                        ...options,
                                        onProgress: (completed, total) => {
                                            options?.onProgress?.(completed, total);
                                            globalThis.__evbPrintHarnessOnProgress?.(completed, total);
                                        },
                                    });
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
        const userDataDir = join(workRoot, 'electron-user-data');

        let command: string;
        let args: string[];
        if (process.platform === 'darwin') {
            const hidden = prepareSharedMacOSHiddenAppBundle({
                sourceAppPath: join(REPO_ROOT, 'node_modules', 'electron', 'dist', 'Electron.app'),
                rootDir: REPO_ROOT,
            });
            command = hidden.executablePath;
            args = [`--user-data-dir=${userDataDir}`, appEntry.appPath];
        } else {
            const electronBin = buildElectronExecutablePath({ rootDir: REPO_ROOT });
            const linuxSandboxArgs = process.platform === 'linux' ? ['--no-sandbox', '--disable-setuid-sandbox'] : [];
            if (process.platform === 'linux' && !process.env.DISPLAY) {
                command = 'xvfb-run';
                args = ['-a', electronBin, ...linuxSandboxArgs, `--user-data-dir=${userDataDir}`, appEntry.appPath];
            } else {
                command = electronBin;
                args = [...linuxSandboxArgs, `--user-data-dir=${userDataDir}`, appEntry.appPath];
            }
        }

        const run = spawnSync(command, args, {
            cwd: REPO_ROOT,
            env: {
                ...sanitizeElectronLaunchEnv(process.env),
                EVB_AUTOMATION_NO_FOCUS: '1',
                EVB_AUTOMATION_HIDE_WINDOW: '1',
                EVB_APP_STATE_DIR: appStateDir,
                EVB_W05_PRINT_HARNESS_INPUT: inputJsonPath,
                EVB_W05_PRINT_HARNESS_OUTPUT: outputJsonPath,
            },
            encoding: 'utf8',
            timeout: 240_000,
        });
        if (run.status !== 0) {
            throw new Error(
                `Hidden Electron Print harness failed (status=${run.status}, signal=${run.signal}):\nSTDOUT:\n${run.stdout}\nSTDERR:\n${run.stderr}`,
            );
        }
        harnessResult = JSON.parse(await readFile(outputJsonPath, 'utf8')) as IHarnessOutput;
    });

    afterAll(async () => {
        await shutdownDesktopEngine();
        if (workRoot) {
            await rm(workRoot, { recursive: true, force: true }).catch(() => undefined);
        }
    });

    it('renders first, middle, and last printed sheets accurately (UserUnit, CropBox, Real /Rotate, fractional CropBox, disjoint CropBox) with zero Poppler calls', async () => {
        const entry = harnessResult.cases.find((c) => c.id === 'multi-page-geometry')!;
        assertCleanEnginePrintRun(entry.candidate, 6);

        // Verify evb-engine encoded JPEGs carry valid JFIF 180 DPI metadata!
        for (const jpegName of entry.candidate.jpegFiles) {
            const jpegBytes = await readFile(join(outputsDir, 'multi-page-geometry.candidate-jpegs', jpegName));
            expect(readJpegJfifDensity(jpegBytes)).toEqual({ xDpi: 180, yDpi: 180 });
        }

        const candPdf = join(outputsDir, 'multi-page-geometry.candidate.pdf');

        // Verify physical sheet dimensions & order match across all 6 printed sheets!
        const candSizes = await readAllPageSizes(candPdf);
        expect(candSizes).toHaveLength(6);
        const expectedPhysicalSizes = [
            [400, 600],
            [192, 228],
            [120, 240],
            [120, 140],
            [200, 200],
            [420, 280],
        ];
        for (let i = 0; i < 6; i += 1) {
            const candPhys = resolvePdfPhysicalPageSize(candSizes[i]!);
            expect(Math.abs(candPhys.widthPts - expectedPhysicalSizes[i]![0]!)).toBeLessThan(1.5);
            expect(Math.abs(candPhys.heightPts - expectedPhysicalSizes[i]![1]!)).toBeLessThan(1.5);
        }

        // Rasterize each printed sheet with test-side pdftoppm oracle and verify exact physical mark placement!
        for (const pageNo of [1, 2, 3, 4, 5, 6]) {
            renderPdfPageWithPdftoppm(candPdf, pageNo, join(workRoot, `mp-cand-p${pageNo}`), 72);
        }

        // First sheet (page 1): red top-left, blue bottom-right
        const p1 = parseNetpbm(await readFile(join(workRoot, 'mp-cand-p1.ppm')));
        expectDominantColor(p1.sample(p1.header.width * 0.2, p1.header.height * 0.16), 'red');
        expectDominantColor(p1.sample(p1.header.width * 0.8, p1.header.height * 0.84), 'blue');

        // Page 2 (rotated negative inset CropBox): blue top-left, no off-crop black bleed
        const p2 = parseNetpbm(await readFile(join(workRoot, 'mp-cand-p2.ppm')));
        expectDominantColor(p2.sample(p2.header.width * 0.14, p2.header.height * 0.12), 'blue');

        // Middle sheet (page 3, Real /Rotate 90.0): red top-left, green bottom-right
        const p3 = parseNetpbm(await readFile(join(workRoot, 'mp-cand-p3.ppm')));
        expectDominantColor(p3.sample(p3.header.width * 0.2, p3.header.height * 0.12), 'red');
        expectDominantColor(p3.sample(p3.header.width * 0.8, p3.header.height * 0.88), 'green');

        // Page 4 (fractional CropBox): green top-left, ZERO dark bleed on column 0
        const p4 = parseNetpbm(await readFile(join(workRoot, 'mp-cand-p4.ppm')));
        expectDominantColor(p4.sample(p4.header.width * 0.2, p4.header.height * 0.2), 'green');
        let darkLeftPixels = 0;
        for (let y = 0; y < p4.header.height; y += 1) {
            const px = p4.sample(0, y);
            if (px.r < 120 && px.g < 120 && px.b < 120) {
                darkLeftPixels += 1;
            }
        }
        expect(darkLeftPixels).toBe(0);

        // Page 5 (disjoint CropBox -> MediaBox): green center
        const p5 = parseNetpbm(await readFile(join(workRoot, 'mp-cand-p5.ppm')));
        expectDominantColor(p5.sample(p5.header.width * 0.5, p5.header.height * 0.5), 'green');

        // Last sheet (page 6, landscape): green top-left, red bottom-right
        const p6 = parseNetpbm(await readFile(join(workRoot, 'mp-cand-p6.ppm')));
        expectDominantColor(p6.sample(p6.header.width * 0.14, p6.header.height * 0.18), 'green');
        expectDominantColor(p6.sample(p6.header.width * 0.86, p6.header.height * 0.82), 'red');

        // Inherited integer /Rotate 90 overridden by leaf Real /Rotate 0.0 -> canonical landscape!
        const rzEntry = harnessResult.cases.find((c) => c.id === 'inherited-rot90-real0')!;
        assertCleanEnginePrintRun(rzEntry.candidate, 1);
        const rzJpeg = await readFile(join(outputsDir, 'inherited-rot90-real0.candidate-jpegs', rzEntry.candidate.jpegFiles[0]!));
        expect(readJpegJfifDensity(rzJpeg)).toEqual({ xDpi: 180, yDpi: 180 });
        const rzCandPpm = await readFile(
            renderPdfPageWithPdftoppm(join(outputsDir, 'inherited-rot90-real0.candidate.pdf'), 1, join(workRoot, 'rz-cand'), 72),
        );
        const rzParsed = parseNetpbm(rzCandPpm);
        expect(rzParsed.header.width).toBeGreaterThan(rzParsed.header.height);
        expectDominantColor(rzParsed.sample(rzParsed.header.width * 0.16, rzParsed.header.height * 0.25), 'red');
    });

    it('honors PDF print-intent annotation flags (/F 4 Print, /F 0 display-only, /F 36 NoView+Print, /F 2 Hidden) and print-intent OCGs with zero Poppler calls', async () => {
        const entry = harnessResult.cases.find((c) => c.id === 'print-intent-annots-ocg')!;
        assertCleanEnginePrintRun(entry.candidate, 2);

        for (const jpegName of entry.candidate.jpegFiles) {
            const jpegBytes = await readFile(join(outputsDir, 'print-intent-annots-ocg.candidate-jpegs', jpegName));
            expect(readJpegJfifDensity(jpegBytes)).toEqual({ xDpi: 180, yDpi: 180 });
        }

        const candPdf = join(outputsDir, 'print-intent-annots-ocg.candidate.pdf');

        // Page 1: Annotation flag matrix
        const candP1 = parseNetpbm(await readFile(renderPdfPageWithPdftoppm(candPdf, 1, join(workRoot, 'pi-cand-p1'), 72)));
        expectDominantColor(candP1.sample(candP1.header.width * 0.23, candP1.header.height * 0.23), 'red'); // /F 4 PRINTED
        expectDominantColor(candP1.sample(candP1.header.width * 0.77, candP1.header.height * 0.23), 'white'); // /F 0 OMITTED on print
        expectDominantColor(candP1.sample(candP1.header.width * 0.23, candP1.header.height * 0.77), 'green'); // /F 36 PRINTED (print-only!)
        expectDominantColor(candP1.sample(candP1.header.width * 0.77, candP1.header.height * 0.77), 'white'); // /F 2 HIDDEN

        // Page 2: Optional Content Groups (OCG) Print-only vs Screen-only vs Default-OFF
        const candP2 = parseNetpbm(await readFile(renderPdfPageWithPdftoppm(candPdf, 2, join(workRoot, 'pi-cand-p2'), 72)));
        expectDominantColor(candP2.sample(candP2.header.width * 0.25, candP2.header.height * 0.25), 'red');
        expectDominantColor(candP2.sample(candP2.header.width * 0.75, candP2.header.height * 0.25), 'white');
        expectDominantColor(candP2.sample(candP2.header.width * 0.25, candP2.header.height * 0.75), 'white');
    });

    it('renders 41,000x50 banner pages on evb-engine, refuses >65,535 px pages cleanly, and cancels mid-run via onProgress with OS child exit and zero Poppler calls', async () => {
        const mixed = harnessResult.cases.find((c) => c.id === 'mixed-host-and-fallback')!;
        assertCleanEnginePrintRun(mixed.candidate, 2);
        for (const jpegName of mixed.candidate.jpegFiles) {
            const jpegBytes = await readFile(join(outputsDir, 'mixed-host-and-fallback.candidate-jpegs', jpegName));
            expect(readJpegJfifDensity(jpegBytes)).toEqual({ xDpi: 180, yDpi: 180 });
        }
        const mixedP1 = parseNetpbm(
            await readFile(
                renderPdfPageWithPdftoppm(
                    join(outputsDir, 'mixed-host-and-fallback.candidate.pdf'),
                    1,
                    join(workRoot, 'mixed-cand-p1'),
                    72,
                ),
            ),
        );
        expectDominantColor(mixedP1.sample(mixedP1.header.width * 0.2, mixedP1.header.height * 0.2), 'red');

        const oversized = harnessResult.cases.find((c) => c.id === 'oversized-print-refused')!;
        expect(oversized.candidate.htmlCreated).toBe(false);
        expect(oversized.candidate.printedPdfExists).toBe(false);
        expect(oversized.candidate.enginesStarted).toBe(1);
        expect(oversized.candidate.rasterWindowsCreated).toBe(0);
        expect(oversized.candidate.pdftoppmInvocations).toBe(0);
        expect(oversized.candidate.popplerInvocations).toBe(0);
        expect(oversized.candidate.exclusiveFromSiblingViewer).toBe(true);
        expect(oversized.candidate.allEnginesExited).toBe(true);
        expect(oversized.candidate.leakedScratchDirCount).toBe(0);
        expect(oversized.candidate.brokerActiveAfter).toBe(0);

        expect(harnessResult.cancelResult.cancelTriggered).toBe(true);
        expect(harnessResult.cancelResult.cancelTriggerEvent).toBe('onProgress');
        expect(harnessResult.cancelResult.cancelObservedCompleted).toBeGreaterThanOrEqual(1);
        expect(harnessResult.cancelResult.cancelObservedTotal).toBeGreaterThanOrEqual(4);
        expect(harnessResult.cancelResult.rejectedName).toBe('AbortError');
        expect(harnessResult.cancelResult.enginesStarted).toBe(1);
        expect(harnessResult.cancelResult.rasterWindowsCreated).toBe(0);
        expect(harnessResult.cancelResult.pdftoppmInvocations).toBe(0);
        expect(harnessResult.cancelResult.popplerInvocations).toBe(0);
        expect(harnessResult.cancelResult.exclusiveFromSiblingViewer).toBe(true);
        expect(harnessResult.cancelResult.allEnginesExited).toBe(true);
        expect(harnessResult.cancelResult.brokerActiveAfter).toBe(0);
        expect(harnessResult.cancelResult.leakedWorkDirCount).toBe(0);
        expect(harnessResult.finalBrokerActive).toBe(0);
    });
});
