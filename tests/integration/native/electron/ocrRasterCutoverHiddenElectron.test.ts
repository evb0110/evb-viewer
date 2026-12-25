import { execFileSync, spawnSync } from 'node:child_process';
import { createHash } from 'node:crypto';
import { existsSync } from 'node:fs';
import { mkdir, mkdtemp, readFile, rm, writeFile } from 'node:fs/promises';
import { join } from 'node:path';
import { GlobalFonts, createCanvas } from '@napi-rs/canvas';
import esbuild from 'esbuild';
import { PDFDocument, PDFName, PDFNumber, PDFString } from 'pdf-lib';
import * as pdfjsLib from 'pdfjs-dist/legacy/build/pdf.mjs';
import { afterAll, beforeAll, describe, expect, it } from 'vitest';
import { readPdfPageText } from '@pdf-core/pdfPageText';
import { createPdfjsNodeDocumentOptions } from '@tests/helpers/pdfjsNodeOracleOptions';
import { resolveExternalPdfOracle } from '@tests/helpers/externalPdfOracle';
import {
    buildElectronExecutablePath,
    prepareAutomationAppEntry,
    prepareSharedMacOSHiddenAppBundle,
    sanitizeElectronLaunchEnv,
} from '@scripts/electron-run/electronRunLaunchConfig';

const REPO_ROOT = join(import.meta.dirname, '..', '..', '..', '..');
const OCR_CUTOVER_FONT_FAMILY = 'EvbOcrCutoverSans';
GlobalFonts.registerFromPath(
    join(REPO_ROOT, 'scripts', 'fixtures', 'ocr-language-fonts', 'NotoSans-Regular.ttf'),
    OCR_CUTOVER_FONT_FAMILY,
);
const HARNESS_ENTRY = join(REPO_ROOT, 'tests', 'integration', 'native', 'ocrRasterCutoverHarness.ts');
const TESSDATA_DIR = join(REPO_ROOT, 'resources', 'tesseract', 'tessdata');
const GREEK_SCAN_PNG = join(REPO_ROOT, 'tests', 'fixtures', 'electron', 'greek-sublanguage', 'ell-registry-200ppi.png');
const NOLDEKE_SCAN_PDF = join(REPO_ROOT, 'landing', 'recorder', 'documents', 'noldeke-1880-raw-scan.pdf');
const PACKAGED_OCR_SMOKE_PDF = join(REPO_ROOT, 'tests', 'fixtures', 'release', 'packaged-core-ocr-smoke.pdf');

interface IOcrRunStats {
    success: boolean;
    outcome: string | null;
    resultSha256: string | null;
    errors: string[];
    diagnosticCodes: string[];
    outputExists: boolean;
    outputSize: number | null;
    durationMs: number;
    enginesStarted: number;
    rasterWindowsCreated: number;
    pdftoppmInvocations: number;
    exclusiveFromSiblingViewer: boolean;
    allEnginesExited: boolean;
    leakedTempFiles: number;
    brokerActiveAfter: number;
    progressPhases: string[];
    peakMainRssKb: number;
}

interface IHarnessOutput {
    ok: boolean;
    siblingPid: number;
    finalBrokerActive: number;
    cases: Array<{
        id: string;
        candidate: IOcrRunStats;
    }>;
    cancelResult?: {
        cancelTriggered: boolean;
        rejectedName: string | null;
        outputExists: boolean;
        leakedTempFiles: number;
        enginesStarted: number;
        rasterWindowsCreated: number;
        pdftoppmInvocations: number;
        allEnginesExited: boolean;
        brokerActiveAfter: number;
    };
}

interface IPopplerWordBox {
    text: string;
    xMin: number;
    yMin: number;
    xMax: number;
    yMax: number;
}

function checkWithExternalQpdf(filePath: string) {
    const probe = spawnSync('qpdf', ['--version'], { stdio: 'ignore' });
    if (probe.error !== undefined || probe.status !== 0) {
        return;
    }
    const check = spawnSync('qpdf', ['--check', filePath], { encoding: 'utf8' });
    expect(check.status, check.stderr + check.stdout).toBe(0);
}

async function sha256File(filePath: string) {
    return createHash('sha256')
        .update(await readFile(filePath))
        .digest('hex');
}

function renderPdfFirstPagePpm(pdfPath: string) {
    return execFileSync(resolveExternalPdfOracle('pdftoppm'), ['-r', '72', '-f', '1', '-l', '1', '-singlefile', pdfPath]);
}

function renderScannedTextPng(
    widthPx: number,
    heightPx: number,
    lines: readonly string[],
    options: { fontSizePx?: number; startY?: number; lineHeightPx?: number; rotateDrawDeg?: number } = {},
) {
    const canvas = createCanvas(widthPx, heightPx);
    const ctx = canvas.getContext('2d');
    ctx.fillStyle = '#ffffff';
    ctx.fillRect(0, 0, widthPx, heightPx);
    const fontSize = options.fontSizePx ?? 56;
    const lineHeight = options.lineHeightPx ?? Math.round(fontSize * 1.6);
    ctx.save();
    if (options.rotateDrawDeg === -90) {
        // Draw upright text rotated -90° in raw coordinates so a PDF /Rotate 90 makes it upright.
        ctx.translate(0, heightPx);
        ctx.rotate(-Math.PI / 2);
    }
    ctx.fillStyle = '#111111';
    ctx.font = `${fontSize}px ${OCR_CUTOVER_FONT_FAMILY}`;
    const startY = options.startY ?? Math.round(fontSize * 1.8);
    for (const [index, line] of lines.entries()) {
        ctx.fillText(line, 80, startY + index * lineHeight);
    }
    ctx.restore();
    return canvas.toBuffer('image/png');
}

async function buildMultilingualScannedFixture(outputPath: string) {
    const pdf = await PDFDocument.create();

    // Page 1: Scanned English page (pure raster image, no text layer).
    const engImg = await pdf.embedPng(
        renderScannedTextPng(1650, 900, ['EVB VIEWER DESKTOP OCR', 'PDF RASTER HOST PARITY CHECK', 'ALPHA BRAVO CHARLIE 2026']),
    );
    const page1 = pdf.addPage([550, 300]);
    page1.drawImage(engImg, { x: 0, y: 0, width: 550, height: 300 });

    // Page 2: Real Greek scanned registry image (`ell-registry-200ppi.png`).
    const greekImg = await pdf.embedPng(await readFile(GREEK_SCAN_PNG));
    const page2 = pdf.addPage([greekImg.width * 0.36, greekImg.height * 0.36]);
    page2.drawImage(greekImg, { x: 0, y: 0, width: page2.getWidth(), height: page2.getHeight() });

    await writeFile(outputPath, await pdf.save({ useObjectStreams: false }));
}

async function buildGeometryOcrFixture(outputPath: string) {
    const pdf = await PDFDocument.create();

    // Page 1: /UserUnit 2 (300x150 raw => 600x300 physical pts).
    // OCR must apply UserUnit once when rasterizing at physical DPI.
    {
        const page = pdf.addPage([300, 150]);
        page.node.set(PDFName.of('UserUnit'), PDFNumber.of(2));
        const scan = await pdf.embedPng(
            renderScannedTextPng(1800, 900, ['USERUNIT TWO OCR TEST', 'PHYSICAL GRID MATCH']),
        );
        page.drawImage(scan, { x: 0, y: 0, width: 300, height: 150 });
    }

    // Page 2: Negative MediaBox [-100,-50,200,250], inset fractional CropBox [-64.5,-14.5,163.5,177.5] (228x192), /Rotate 90.
    // Upright view is 192x228 pts. Text is pre-rotated -90 deg in raw coords so /Rotate 90 turns it upright.
    {
        const page = pdf.addPage([300, 300]);
        page.setMediaBox(-100, -50, 300, 300);
        page.setCropBox(-64.5, -14.5, 228, 192);
        page.node.set(PDFName.of('Rotate'), PDFNumber.of(90));
        const scan = await pdf.embedPng(
            renderScannedTextPng(1140, 960, ['ROTATED', 'CROPBOX', 'OCR NINE'], {
                fontSizePx: 72,
                startY: 180,
                lineHeightPx: 140,
                rotateDrawDeg: -90,
            }),
        );
        page.drawImage(scan, { x: -64.5, y: -14.5, width: 228, height: 192 });
    }

    // Page 3: Real /Rotate 90.0 (placeholder 4500 patched in-place) on MediaBox [0,0,220,300].
    {
        const page = pdf.addPage([220, 300]);
        page.node.set(PDFName.of('Rotate'), PDFNumber.of(4500));
        const scan = await pdf.embedPng(
            renderScannedTextPng(1100, 1500, ['REAL ROTATE', 'NINETY POINT'], {
                fontSizePx: 76,
                startY: 220,
                lineHeightPx: 150,
                rotateDrawDeg: -90,
            }),
        );
        page.drawImage(scan, { x: 0, y: 0, width: 220, height: 300 });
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

/**
 * Builds a scanned page with a base raster image AND a visible image-stamp
 * annotation with an `/AP /N` Form XObject appearance stream painting rasterized
 * text (no native PDF text operators, so supersession schedules OCR cleanly),
 * PLUS a hidden (`F=2`) image-stamp annotation. Proves display-intent rendering
 * paints the visible annotation appearance for OCR while omitting hidden
 * annotations.
 */
async function buildAnnotatedScanFixture(outputPath: string) {
    const pdf = await PDFDocument.create();
    const page = pdf.addPage([550, 320]);

    const baseScan = await pdf.embedPng(renderScannedTextPng(1650, 960, ['BASE SCANNED DOCUMENT'], { startY: 160 }));
    page.drawImage(baseScan, { x: 0, y: 0, width: 550, height: 320 });

    // Visible image-stamp annotation (/AP /N Form XObject painting a raster PNG of "STAMPED ANNOTATION")
    const visibleStampImg = await pdf.embedPng(
        renderScannedTextPng(1260, 210, ['STAMPED ANNOTATION'], { fontSizePx: 72, startY: 135 }),
    );
    const visibleAp = pdf.context.register(
        pdf.context.stream('q 420 0 0 70 0 0 cm /Im1 Do Q', {
            Type: PDFName.of('XObject'),
            Subtype: PDFName.of('Form'),
            BBox: [0, 0, 420, 70],
            Resources: pdf.context.obj({
                XObject: pdf.context.obj({
                    Im1: visibleStampImg.ref,
                }),
            }),
        }),
    );
    const visibleAnnot = pdf.context.register(
        pdf.context.obj({
            Type: PDFName.of('Annot'),
            Subtype: PDFName.of('Stamp'),
            Rect: [40, 80, 460, 150],
            F: 4, // Print + visible
            AP: { N: visibleAp },
            Contents: PDFString.of('Visible OCR stamp'),
        }),
    );

    // Hidden image-stamp annotation (F=2 => Hidden flag) MUST NOT be painted.
    const hiddenStampImg = await pdf.embedPng(
        renderScannedTextPng(1080, 180, ['SECRET HIDDEN'], { fontSizePx: 72, startY: 120 }),
    );
    const hiddenAp = pdf.context.register(
        pdf.context.stream('q 360 0 0 60 0 0 cm /Im2 Do Q', {
            Type: PDFName.of('XObject'),
            Subtype: PDFName.of('Form'),
            BBox: [0, 0, 360, 60],
            Resources: pdf.context.obj({
                XObject: pdf.context.obj({
                    Im2: hiddenStampImg.ref,
                }),
            }),
        }),
    );
    const hiddenAnnot = pdf.context.register(
        pdf.context.obj({
            Type: PDFName.of('Annot'),
            Subtype: PDFName.of('Stamp'),
            Rect: [40, 10, 400, 70],
            F: 2, // Hidden
            AP: { N: hiddenAp },
        }),
    );

    page.node.set(PDFName.of('Annots'), pdf.context.obj([visibleAnnot, hiddenAnnot]));
    await writeFile(outputPath, await pdf.save({ useObjectStreams: false }));
}

/**
 * Builds a 2-page fixture with one normal scanned English page and one oversized
 * page (500,000x500,000 pt, which exceeds OCR's 45 MP cap even at 1 DPI and so
 * cannot be scaled down) so page 2 fails per-page cleanly while page 1 succeeds
 * and writes with ZERO `pdftoppm` invocations.
 */
async function buildMixedValidAndOversizedFixture(outputPath: string) {
    const pdf = await PDFDocument.create();
    const page1 = pdf.addPage([550, 300]);
    const scan1 = await pdf.embedPng(renderScannedTextPng(1650, 900, ['SIBLING PAGE SURVIVES', 'OVERSIZED REFUSAL']));
    page1.drawImage(scan1, { x: 0, y: 0, width: 550, height: 300 });

    const page2 = pdf.addPage([500_000, 500_000]);
    const scan2 = await pdf.embedPng(renderScannedTextPng(200, 200, ['GIANT']));
    page2.drawImage(scan2, { x: 0, y: 0, width: 500_000, height: 500_000 });

    await writeFile(outputPath, await pdf.save({ useObjectStreams: false }));
}

function extractPdftotext(pdfPath: string, pageNumber?: number) {
    const pdftotext = resolveExternalPdfOracle('pdftotext');
    const args = [
        ...(pageNumber === undefined ? [] : ['-f', String(pageNumber), '-l', String(pageNumber)]),
        pdfPath,
        '-',
    ];
    return execFileSync(pdftotext, args, {
        encoding: 'utf8',
    });
}

function extractPdftotextBboxWords(pdfPath: string, pageNumber: number): IPopplerWordBox[] {
    const pdftotext = resolveExternalPdfOracle('pdftotext');
    const xml = execFileSync(pdftotext, ['-bbox', '-f', String(pageNumber), '-l', String(pageNumber), pdfPath, '-'], {
        encoding: 'utf8',
    });
    const words: IPopplerWordBox[] = [];
    for (const match of xml.matchAll(/<word xMin="([^"]+)" yMin="([^"]+)" xMax="([^"]+)" yMax="([^"]+)">([^<]*)<\/word>/gu)) {
        words.push({
            xMin: Number(match[1]),
            yMin: Number(match[2]),
            xMax: Number(match[3]),
            yMax: Number(match[4]),
            text: (match[5] ?? '').replace(/&amp;/gu, '&').replace(/&lt;/gu, '<').replace(/&gt;/gu, '>'),
        });
    }
    return words;
}

async function extractPdfjsCatalogText(pdfPath: string, pageNumber: number) {
    const loadingTask = pdfjsLib.getDocument({
        url: pdfPath,
        disableAutoFetch: true,
        disableStream: true,
        ...createPdfjsNodeDocumentOptions(),
    });
    try {
        const doc = await loadingTask.promise;
        const page = await doc.getPage(pageNumber);
        try {
            const result = await readPdfPageText(page as unknown as Parameters<typeof readPdfPageText>[0], {
                purpose: 'catalog',
            });
            return result.status === 'available' ? result.text : '';
        } finally {
            page.cleanup();
        }
    } finally {
        await loadingTask.destroy();
    }
}

function normalizeWords(text: string) {
    return text
        .toLowerCase()
        .replace(/[^\p{L}\p{N}]+/gu, ' ')
        .trim()
        .split(/\s+/u)
        .filter(Boolean);
}

interface IPreparedOcrHarness {
    workRoot: string;
    outputsDir: string;
    appPath: string;
    command: string;
    baseArgs: string[];
    multilingualFixture: string;
    geometryFixture: string;
    annotatedFixture: string;
    mixedOversizedFixture: string;
}

let preparedOcrHarness: IPreparedOcrHarness | null = null;

async function ensureOcrHarnessPrepared(): Promise<IPreparedOcrHarness> {
    if (preparedOcrHarness) {
        return preparedOcrHarness;
    }
    const devkitTmp = join(REPO_ROOT, '.devkit', 'tmp');
    await mkdir(devkitTmp, { recursive: true });
    const workRootDir = await mkdtemp(join(devkitTmp, 'w05-ocr-cutover-'));
    const fixturesDir = join(workRootDir, 'fixtures');
    const outputsDir = join(workRootDir, 'outputs');
    await Promise.all([mkdir(fixturesDir, { recursive: true }), mkdir(outputsDir, { recursive: true })]);

    const multilingualFixture = join(fixturesDir, 'ocr-multilingual-scan.pdf');
    const geometryFixture = join(fixturesDir, 'ocr-geometry-userunit-rotate-crop.pdf');
    const annotatedFixture = join(fixturesDir, 'ocr-annotated-scan.pdf');
    const mixedOversizedFixture = join(fixturesDir, 'ocr-mixed-valid-oversized.pdf');

    const bundledHarnessPath = join(workRootDir, 'harness-main.mjs');
    const nativeChildPath = join(REPO_ROOT, 'electron', 'utils', 'nativeChildProcess.ts');
    await Promise.all([
        buildMultilingualScannedFixture(multilingualFixture),
        buildGeometryOcrFixture(geometryFixture),
        buildAnnotatedScanFixture(annotatedFixture),
        buildMixedValidAndOversizedFixture(mixedOversizedFixture),
        esbuild.build({
            entryPoints: [HARNESS_ENTRY],
            bundle: true,
            platform: 'node',
            format: 'esm',
            outfile: bundledHarnessPath,
            tsconfig: join(REPO_ROOT, 'tsconfig.base.json'),
            external: ['electron'],
            plugins: [
                {
                    name: 'observe-ocr-child',
                    setup(build) {
                        build.onResolve({ filter: /nativeChildProcess(\.ts)?$/ }, (resolveArgs) => {
                            if (resolveArgs.namespace === 'observe-child') {
                                return { path: nativeChildPath };
                            }
                            return { path: nativeChildPath, namespace: 'observe-child' };
                        });
                        build.onLoad({ filter: /.*/, namespace: 'observe-child' }, () => ({
                            contents: `
                                import * as actual from ${JSON.stringify(nativeChildPath)};
                                export * from ${JSON.stringify(nativeChildPath)};
                                export function spawnNativeChildProcess(command, ...args) {
                                    const child = actual.spawnNativeChildProcess(command, ...args);
                                    globalThis.__evbObserveOcrChild?.(command, child.pid);
                                    return child;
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
        }),
    ]);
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

    preparedOcrHarness = {
        workRoot: workRootDir,
        outputsDir,
        appPath: appEntry.appPath,
        command,
        baseArgs,
        multilingualFixture,
        geometryFixture,
        annotatedFixture,
        mixedOversizedFixture,
    };
    return preparedOcrHarness;
}

async function runOcrHarnessSlice(sliceName: string, inputSpec: Record<string, unknown>): Promise<IHarnessOutput> {
    const prep = await ensureOcrHarnessPrepared();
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
            EVB_W05_OCR_HARNESS_INPUT: inputJsonPath,
            EVB_W05_OCR_HARNESS_OUTPUT: outputJsonPath,
        },
        encoding: 'utf8',
        timeout: 240_000,
    });
    if (run.status !== 0) {
        throw new Error(
            `Hidden Electron OCR harness (${sliceName}) failed (status=${run.status}, signal=${run.signal}):\nSTDOUT:\n${run.stdout}\nSTDERR:\n${run.stderr}`,
        );
    }
    const result = JSON.parse(await readFile(outputJsonPath, 'utf8')) as IHarnessOutput;
    if (process.env.EVB_W05_OCR_DUMP_METRICS) {
        const existing = existsSync(process.env.EVB_W05_OCR_DUMP_METRICS)
            ? (JSON.parse(await readFile(process.env.EVB_W05_OCR_DUMP_METRICS, 'utf8')) as IHarnessOutput)
            : null;
        const merged = existing
            ? {
                  ...existing,
                  cases: [...existing.cases, ...result.cases],
                  ...(result.cancelResult ? { cancelResult: result.cancelResult } : {}),
              }
            : result;
        await writeFile(process.env.EVB_W05_OCR_DUMP_METRICS, JSON.stringify(merged, null, 2), 'utf8');
    }
    return result;
}

function assertCleanEngineRun(run: IOcrRunStats) {
    expect(run.success).toBe(true);
    expect(run.outputExists).toBe(true);
    expect(run.enginesStarted).toBe(1);
    expect(run.rasterWindowsCreated).toBe(0);
    expect(run.pdftoppmInvocations).toBe(0);
    expect(run.exclusiveFromSiblingViewer).toBe(true);
    expect(run.allEnginesExited).toBe(true);
    expect(run.leakedTempFiles).toBe(0);
    expect(run.brokerActiveAfter).toBe(0);
}

beforeAll(async () => {
    await ensureOcrHarnessPrepared();
});

afterAll(async () => {
    if (preparedOcrHarness?.workRoot) {
        await rm(preparedOcrHarness.workRoot, { recursive: true, force: true }).catch(() => undefined);
    }
});

describe('Desktop OCR (evb-engine) multilingual English and Greek recognition', () => {
    let sliceResult: IHarnessOutput;

    beforeAll(async () => {
        const prep = await ensureOcrHarnessPrepared();
        sliceResult = await runOcrHarnessSlice('multilingual', {
            outputDir: prep.outputsDir,
            tessdataPath: TESSDATA_DIR,
            cases: [
                {
                    id: 'native-scan',
                    inputPath: PACKAGED_OCR_SMOKE_PDF,
                    outputPath: join(prep.outputsDir, 'native-scan.candidate.pdf'),
                    pages: [{ pageNumber: 1, languages: ['eng'] }],
                    options: { renderDpi: 144, supersessionPolicy: 'replace-all', replaceAllAcknowledged: true },
                },
                {
                    id: 'multilingual-scan',
                    inputPath: prep.multilingualFixture,
                    outputPath: join(prep.outputsDir, 'multilingual-scan.candidate.pdf'),
                    pages: [
                        { pageNumber: 1, languages: ['eng'] },
                        { pageNumber: 2, languages: ['ell'] },
                    ],
                    options: { renderDpi: 150, supersessionPolicy: 'replace-all', replaceAllAcknowledged: true },
                },
            ],
        });
    });

    it('recognizes a lossless scan at source DPI in evb-engine without opening a raster window or altering scan pixels', async () => {
        const scan = sliceResult.cases.find((entry) => entry.id === 'native-scan')!.candidate;
        expect(scan.errors).toEqual([]);
        assertCleanEngineRun(scan);
        expect(sliceResult.finalBrokerActive).toBe(0);
        const output = join(preparedOcrHarness!.outputsDir, 'native-scan.candidate.pdf');
        checkWithExternalQpdf(output);
        expect(scan.resultSha256).toBe(await sha256File(output));
        expect(extractPdftotext(output, 1)).toContain('Harbor lantern signal');
        expect(await extractPdfjsCatalogText(output, 1)).toContain('Harbor lantern signal');
        expect(renderPdfFirstPagePpm(output).equals(renderPdfFirstPagePpm(PACKAGED_OCR_SMOKE_PDF))).toBe(true);
    });

    it('recognizes English and Greek (ell-registry) scans with selectable coordinates and zero pdftoppm invocations', async () => {
        const multi = sliceResult.cases.find((c) => c.id === 'multilingual-scan')!;
        expect(multi.candidate.errors).toEqual([]);
        assertCleanEngineRun(multi.candidate);

        const multiCandPdf = join(preparedOcrHarness!.outputsDir, 'multilingual-scan.candidate.pdf');
        checkWithExternalQpdf(multiCandPdf);

        const p1CandText = extractPdftotext(multiCandPdf, 1);
        const p1CandPdfjs = await extractPdfjsCatalogText(multiCandPdf, 1);
        expect(p1CandText).toContain('EVB VIEWER DESKTOP OCR');
        expect(p1CandText).toContain('PDF RASTER HOST PARITY CHECK');
        expect(p1CandText).toContain('ALPHA BRAVO CHARLIE 2026');
        expect(p1CandPdfjs).toContain('EVB VIEWER DESKTOP OCR');

        const p1CandBoxes = extractPdftotextBboxWords(multiCandPdf, 1);
        expect(p1CandBoxes.length).toBeGreaterThanOrEqual(8);
        const candAlpha = p1CandBoxes.find((w) => w.text.toUpperCase() === 'ALPHA');
        expect(candAlpha).toBeDefined();
        expect(candAlpha!.xMin).toBeGreaterThan(10);
        expect(candAlpha!.xMax).toBeLessThan(200);
        // Line 3 baseline is at 281 px / 3 = 93.7 pt; cap overshoot on C/O/2/6 reaches ~79.7 pt.
        expect(candAlpha!.yMin).toBeGreaterThan(75);
        expect(candAlpha!.yMax).toBeLessThan(260);

        const p2CandText = extractPdftotext(multiCandPdf, 2);
        expect(p2CandText.trim().length).toBeGreaterThan(20);
        expect(normalizeWords(p2CandText).length).toBeGreaterThanOrEqual(5);
    });
});

describe('Desktop OCR (evb-engine) annotations, page geometry, and oversized page isolation', () => {
    let sliceResult: IHarnessOutput;

    beforeAll(async () => {
        const prep = await ensureOcrHarnessPrepared();
        sliceResult = await runOcrHarnessSlice('geometry-annotated-oversized', {
            outputDir: prep.outputsDir,
            tessdataPath: TESSDATA_DIR,
            cases: [
                {
                    id: 'annotated-scan',
                    inputPath: prep.annotatedFixture,
                    outputPath: join(prep.outputsDir, 'annotated.candidate.pdf'),
                    pages: [{ pageNumber: 1, languages: ['eng'] }],
                    options: { renderDpi: 150, supersessionPolicy: 'replace-all', replaceAllAcknowledged: true },
                },
                {
                    id: 'geometry-scan',
                    inputPath: prep.geometryFixture,
                    outputPath: join(prep.outputsDir, 'geometry.candidate.pdf'),
                    pages: [1, 2, 3].map((pageNumber) => ({ pageNumber, languages: ['eng'] })),
                    options: { renderDpi: 150, supersessionPolicy: 'replace-all', replaceAllAcknowledged: true },
                },
                {
                    id: 'mixed-oversized',
                    inputPath: prep.mixedOversizedFixture,
                    outputPath: join(prep.outputsDir, 'mixed-oversized.candidate.pdf'),
                    pages: [1, 2].map((pageNumber) => ({ pageNumber, languages: ['eng'] })),
                    options: { renderDpi: 300, supersessionPolicy: 'replace-all', replaceAllAcknowledged: true },
                },
            ],
        });
    });

    it('recognizes visible stamp annotations while excluding hidden annotations and preserving scan pixels', () => {
        const annot = sliceResult.cases.find((c) => c.id === 'annotated-scan')!.candidate;
        expect(annot.errors).toEqual([]);
        assertCleanEngineRun(annot);
        expect(sliceResult.finalBrokerActive).toBe(0);

        const annotCandPdf = join(preparedOcrHarness!.outputsDir, 'annotated.candidate.pdf');
        checkWithExternalQpdf(annotCandPdf);
        const annotCandText = extractPdftotext(annotCandPdf, 1);
        expect(annotCandText).toContain('BASE SCANNED DOCUMENT');
        expect(annotCandText).toContain('STAMPED ANNOTATION');
        expect(annotCandText).not.toContain('SECRET HIDDEN');
        expect(renderPdfFirstPagePpm(annotCandPdf).equals(renderPdfFirstPagePpm(preparedOcrHarness!.annotatedFixture))).toBe(true);
    });

    it('recognizes UserUnit, negative MediaBox with fractional CropBox, integer Rotate, and Real /Rotate 90.0 scans', async () => {
        const geom = sliceResult.cases.find((c) => c.id === 'geometry-scan')!.candidate;
        expect(geom.errors).toEqual([]);
        assertCleanEngineRun(geom);

        const geomPdf = join(preparedOcrHarness!.outputsDir, 'geometry.candidate.pdf');
        checkWithExternalQpdf(geomPdf);

        const page1Text = extractPdftotext(geomPdf, 1);
        expect(page1Text).toContain('USERUNIT TWO OCR TEST');
        expect(page1Text).toContain('PHYSICAL GRID MATCH');
        expect(await extractPdfjsCatalogText(geomPdf, 1)).toContain('USERUNIT TWO OCR TEST');

        const page2Text = extractPdftotext(geomPdf, 2);
        expect(page2Text).toContain('ROTATED');
        expect(page2Text).toContain('CROPBOX');
        expect(page2Text).toContain('OCR NINE');

        const page3Text = extractPdftotext(geomPdf, 3);
        expect(page3Text).toContain('REAL ROTATE');
        expect(page3Text).toContain('NINETY POINT');
    });

    it('isolates an oversized page beyond the 45 MP raster cap while still writing its valid sibling page', () => {
        const mixed = sliceResult.cases.find((c) => c.id === 'mixed-oversized')!.candidate;
        assertCleanEngineRun(mixed);
        expect(mixed.errors.some((error) => /Page 2:.*exceeds limits/iu.test(error))).toBe(true);

        const mixedPdf = join(preparedOcrHarness!.outputsDir, 'mixed-oversized.candidate.pdf');
        checkWithExternalQpdf(mixedPdf);
        const page1Text = extractPdftotext(mixedPdf, 1);
        expect(page1Text).toContain('SIBLING PAGE SURVIVES');
        expect(page1Text).toContain('OVERSIZED REFUSAL');
    });
});

describe('Desktop OCR (evb-engine) mid-job cancellation cleanup', () => {
    it('cancels mid-recognition cleanly with engine OS exit, zero leaked staging files, and zero broker leases', async () => {
        const prep = await ensureOcrHarnessPrepared();
        const result = await runOcrHarnessSlice('cancel-k1', {
            outputDir: prep.outputsDir,
            tessdataPath: TESSDATA_DIR,
            cases: [],
            cancelCase: {
                inputPath: NOLDEKE_SCAN_PDF,
                outputPath: join(prep.outputsDir, 'noldeke-canceled.pdf'),
                pages: [1, 2, 3, 4].map((pageNumber) => ({ pageNumber, languages: ['deu'] })),
                options: { renderDpi: 150, supersessionPolicy: 'replace-all', replaceAllAcknowledged: true },
            },
        });
        expect(result.cancelResult).toEqual({
            cancelTriggered: true,
            rejectedName: 'AbortError',
            outputExists: false,
            leakedTempFiles: 0,
            enginesStarted: 1,
            rasterWindowsCreated: 0,
            pdftoppmInvocations: 0,
            allEnginesExited: true,
            brokerActiveAfter: 0,
        });
        expect(result.finalBrokerActive).toBe(0);
    });
});

describe('Desktop OCR (evb-engine) German early-print recognition (noldeke-1880-raw-scan.pdf)', () => {
    let noldekeResult: IHarnessOutput;

    beforeAll(async () => {
        const prep = await ensureOcrHarnessPrepared();
        noldekeResult = await runOcrHarnessSlice('noldeke-deu', {
            outputDir: prep.outputsDir,
            tessdataPath: TESSDATA_DIR,
            cases: [
                {
                    id: 'noldeke-1880-deu',
                    inputPath: NOLDEKE_SCAN_PDF,
                    outputPath: join(prep.outputsDir, 'noldeke-1880.candidate.pdf'),
                    pages: [{ pageNumber: 1, languages: ['deu'] }],
                    options: { renderDpi: 150, supersessionPolicy: 'replace-all', replaceAllAcknowledged: true },
                },
            ],
        });
    });

    it('recognizes German early-print text on noldeke-1880-raw-scan.pdf page 1 with zero pdftoppm invocations', async () => {
        const noldeke = noldekeResult.cases.find((c) => c.id === 'noldeke-1880-deu')!;
        expect(noldeke.candidate.errors).toEqual([]);
        assertCleanEngineRun(noldeke.candidate);
        expect(noldekeResult.finalBrokerActive).toBe(0);

        const noldekeCandPdf = join(preparedOcrHarness!.outputsDir, 'noldeke-1880.candidate.pdf');
        checkWithExternalQpdf(noldekeCandPdf);
        const candText = extractPdftotext(noldekeCandPdf, 1);
        const candPdfjsText = await extractPdfjsCatalogText(noldekeCandPdf, 1);

        expect(normalizeWords(candText).length).toBeGreaterThanOrEqual(20);
        expect(candPdfjsText.trim().length).toBeGreaterThan(20);
    });
});
