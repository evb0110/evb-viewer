import {execFileSync, spawnSync} from 'node:child_process';
import {existsSync} from 'node:fs';
import {copyFile, mkdir, mkdtemp, readFile, rm, writeFile} from 'node:fs/promises';
import {join} from 'node:path';
import {createCanvas} from '@napi-rs/canvas';
import esbuild from 'esbuild';
import {PDFDocument, PDFName, PDFNumber, PDFString} from 'pdf-lib';
import * as pdfjsLib from 'pdfjs-dist/legacy/build/pdf.mjs';
import {afterAll, beforeAll, describe, expect, it} from 'vitest';
import {readPdfjsPageText} from '@pdf-core/pdfjsPageText';
import {resolveNativePageOpsPath} from '@electron/features/page-ops/public/nativePageOpsPath';
import {createPdfjsNodeDocumentOptions} from '@electron/features/search/pdfjsPageTexts';
import {resolveExternalPdfOracle} from '@tests/helpers/externalPdfOracle';
import {
    buildElectronExecutablePath,
    prepareAutomationAppEntry,
    prepareSharedMacOSHiddenAppBundle,
    sanitizeElectronLaunchEnv,
} from '@scripts/electron-run/electronRunLaunchConfig';

const REPO_ROOT = join(import.meta.dirname, '..', '..', '..');
const HARNESS_ENTRY = join(REPO_ROOT, 'tests', 'integration', 'native', 'ocrRasterCutoverHarness.ts');
const TESSDATA_DIR = join(REPO_ROOT, 'resources', 'tesseract', 'tessdata');
const GREEK_SCAN_PNG = join(REPO_ROOT, 'tests', 'fixtures', 'electron', 'greek-sublanguage', 'ell-registry-200ppi.png');
const NOLDEKE_SCAN_PDF = join(REPO_ROOT, 'landing', 'recorder', 'documents', 'noldeke-1880-raw-scan.pdf');

interface IOcrRunStats {
    success: boolean;
    outcome: string | null;
    errors: string[];
    diagnosticCodes: string[];
    outputExists: boolean;
    outputSize: number | null;
    durationMs: number;
    rasterWindowsCreated: number;
    pdftoppmInvocations: number;
    exclusiveFromSiblingViewer: boolean;
    allRasterRenderersExited: boolean;
    leakedRasterHostDirs: number;
    brokerActiveAfter: number;
    brokerNativeProcessesAfter: number;
    peakMainRssKb: number;
}

interface IHarnessOutput {
    ok: boolean;
    siblingPid: number;
    finalBrokerActive: number;
    cases: Array<{
        id: string;
        candidate: IOcrRunStats;
        resumed?: IOcrRunStats;
    }>;
    cancelResult?: {
        cancelTriggered: boolean;
        completedPagesBeforeCancel: number;
        completedPagesTotal: number;
        inFlightRenderPage: number | null;
        abortedActiveRenderPage: number | null;
        rejectedName: string | null;
        rasterWindowsCreated: number;
        pdftoppmInvocations: number;
        allRasterRenderersExited: boolean;
        leakedRasterHostDirs: number;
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

function renderScannedTextPng(
    widthPx: number,
    heightPx: number,
    lines: readonly string[],
    options: {fontSizePx?: number; startY?: number; lineHeightPx?: number; rotateDrawDeg?: number} = {},
) {
    const canvas = createCanvas(widthPx, heightPx);
    const ctx = canvas.getContext('2d');
    ctx.fillStyle = '#ffffff';
    ctx.fillRect(0, 0, widthPx, heightPx);
    const fontSize = options.fontSizePx ?? 56;
    const lineHeight = options.lineHeightPx ?? Math.round(fontSize * 1.6);
    ctx.save();
    if (options.rotateDrawDeg === -90) {
        // Draw upright text rotated -90° in raw coordinates so a PDF /Rotate 90 makes it upright!
        ctx.translate(0, heightPx);
        ctx.rotate(-Math.PI / 2);
    }
    ctx.fillStyle = '#111111';
    ctx.font = `bold ${fontSize}px sans-serif`;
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
    page1.drawImage(engImg, {x: 0, y: 0, width: 550, height: 300});

    // Page 2: Real Greek scanned registry image (`ell-registry-200ppi.png`)!
    const greekImg = await pdf.embedPng(await readFile(GREEK_SCAN_PNG));
    const page2 = pdf.addPage([greekImg.width * 0.36, greekImg.height * 0.36]);
    page2.drawImage(greekImg, {x: 0, y: 0, width: page2.getWidth(), height: page2.getHeight()});

    await writeFile(outputPath, await pdf.save({useObjectStreams: false}));
}

async function buildGeometryOcrFixture(outputPath: string) {
    const pdf = await PDFDocument.create();

    // Page 1: /UserUnit 2 (300x150 raw => 600x300 physical pts).
    // OCR must pass physical DPI (NOT dpi * 2!) to pdfRasterHost so UserUnit is applied once!
    {
        const page = pdf.addPage([300, 150]);
        page.node.set(PDFName.of('UserUnit'), PDFNumber.of(2));
        const scan = await pdf.embedPng(
            renderScannedTextPng(1800, 900, ['USERUNIT TWO OCR TEST', 'PHYSICAL GRID MATCH']),
        );
        page.drawImage(scan, {x: 0, y: 0, width: 300, height: 150});
    }

    // Page 2: Negative MediaBox [-100,-50,200,250], inset fractional CropBox [-64.5,-14.5,163.5,177.5] (228x192), /Rotate 90.
    // Upright view is 192x228 pts. Text is pre-rotated -90 deg in raw coords so /Rotate 90 turns it upright!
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
        page.drawImage(scan, {x: -64.5, y: -14.5, width: 228, height: 192});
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
        page.drawImage(scan, {x: 0, y: 0, width: 220, height: 300});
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

/**
 * Builds a scanned page with a base raster image AND a visible image-stamp
 * annotation with an `/AP /N` Form XObject appearance stream painting rasterized
 * text (no native PDF text operators, so supersession schedules OCR cleanly),
 * PLUS a hidden (`F=2`) image-stamp annotation. Proves `annotations: 'enable'`
 * paints the visible annotation appearance for Tesseract while omitting hidden
 * annotations.
 */
async function buildAnnotatedScanFixture(outputPath: string) {
    const pdf = await PDFDocument.create();
    const page = pdf.addPage([550, 320]);

    const baseScan = await pdf.embedPng(renderScannedTextPng(1650, 960, ['BASE SCANNED DOCUMENT'], {startY: 160}));
    page.drawImage(baseScan, {x: 0, y: 0, width: 550, height: 320});

    // Visible image-stamp annotation (/AP /N Form XObject painting a raster PNG of "STAMPED ANNOTATION")
    const visibleStampImg = await pdf.embedPng(
        renderScannedTextPng(1260, 210, ['STAMPED ANNOTATION'], {fontSizePx: 72, startY: 135}),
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
            AP: {N: visibleAp},
            Contents: PDFString.of('Visible OCR stamp'),
        }),
    );

    // Hidden image-stamp annotation (F=2 => Hidden flag) MUST NOT be painted!
    const hiddenStampImg = await pdf.embedPng(
        renderScannedTextPng(1080, 180, ['SECRET HIDDEN'], {fontSizePx: 72, startY: 120}),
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
            AP: {N: hiddenAp},
        }),
    );

    page.node.set(PDFName.of('Annots'), pdf.context.obj([visibleAnnot, hiddenAnnot]));
    await writeFile(outputPath, await pdf.save({useObjectStreams: false}));
}

/**
 * Builds a 2-page fixture with one normal scanned English page and one oversized
 * page (2400x2400 pt => 10,000x10,000 px = 100 MP at 300 DPI, exceeding OCR's
 * 45 MP cap) so page 2 fails with its diagnostic while page 1 succeeds and merges
 * with ZERO `pdftoppm` invocations.
 */
async function buildMixedValidAndOversizedFixture(outputPath: string) {
    const pdf = await PDFDocument.create();
    const page1 = pdf.addPage([550, 300]);
    const scan1 = await pdf.embedPng(renderScannedTextPng(1650, 900, ['SIBLING PAGE SURVIVES', 'OVERSIZED REFUSAL']));
    page1.drawImage(scan1, {x: 0, y: 0, width: 550, height: 300});

    const page2 = pdf.addPage([2400, 2400]);
    const scan2 = await pdf.embedPng(renderScannedTextPng(200, 200, ['GIANT']));
    page2.drawImage(scan2, {x: 0, y: 0, width: 2400, height: 2400});

    await writeFile(outputPath, await pdf.save({useObjectStreams: false}));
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
            const result = await readPdfjsPageText(page as unknown as Parameters<typeof readPdfjsPageText>[0], {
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

async function executeHiddenElectronOcrHarness(
    workRootDir: string,
    inputSpec: {
        repoRoot: string;
        outputDir: string;
        tessdataPath: string;
        cases: unknown[];
        cancelCase?: unknown;
    },
): Promise<IHarnessOutput> {
    if (!existsSync(join(REPO_ROOT, 'dist-electron', 'pdf-raster', 'entry.js'))) {
        execFileSync(process.platform === 'win32' ? 'pnpm.cmd' : 'pnpm', ['run', 'build:electron'], {
            cwd: REPO_ROOT,
            stdio: 'inherit',
        });
    }

    const appStateDir = join(workRootDir, 'app-state');
    await mkdir(appStateDir, {recursive: true});

    const inputJsonPath = join(workRootDir, 'input.json');
    const outputJsonPath = join(workRootDir, 'output.json');
    await writeFile(inputJsonPath, JSON.stringify(inputSpec), 'utf8');

    const bundledHarnessPath = join(workRootDir, 'harness-main.mjs');
    const runNativeToolCommandPath = join(REPO_ROOT, 'electron', 'native-tools', 'runNativeToolCommand.ts');
    const pdfRasterHostPath = join(REPO_ROOT, 'electron', 'pdf', 'pdfRasterHost.ts');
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
                name: 'observe-ocr-pdftoppm',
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
                                globalThis.__evbOcrHarnessOnNativeToolCommand?.(command, args, options);
                                return actual.runNativeToolCommand(command, args, options);
                            }
                        `,
                        resolveDir: REPO_ROOT,
                        loader: 'js',
                    }));
                },
            },
            {
                name: 'observe-ocr-pdf-raster-host',
                setup(build) {
                    build.onResolve({filter: /pdfRasterHost(\.ts)?$/}, (resolveArgs) => {
                        if (resolveArgs.namespace === 'observe-pdf-raster-host') {
                            return {path: pdfRasterHostPath};
                        }
                        return {path: pdfRasterHostPath, namespace: 'observe-pdf-raster-host'};
                    });
                    build.onLoad({filter: /.*/, namespace: 'observe-pdf-raster-host'}, () => ({
                        contents: `
                            import * as actual from ${JSON.stringify(pdfRasterHostPath)};
                            export * from ${JSON.stringify(pdfRasterHostPath)};
                            export async function openPdfRasterJob(options) {
                                const job = await actual.openPdfRasterJob(options);
                                const originalRenderPage = job.renderPage.bind(job);
                                return {
                                    ...job,
                                    renderPage: async (request) => {
                                        const renderPromise = originalRenderPage(request);
                                        globalThis.__evbOcrHarnessOnHostRenderPageStart?.(request);
                                        try {
                                            const result = await renderPromise;
                                            globalThis.__evbOcrHarnessOnHostRenderPageComplete?.(request, result);
                                            return result;
                                        } finally {
                                            globalThis.__evbOcrHarnessOnHostRenderPageEnd?.(request);
                                        }
                                    },
                                };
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
    const builtPdfTextWorker = join(REPO_ROOT, 'dist-electron', 'pdf-text-worker.js');
    if (existsSync(builtPdfTextWorker)) {
        await copyFile(builtPdfTextWorker, join(workRootDir, 'pdf-text-worker.js'));
    }
    const userDataDir = join(workRootDir, 'electron-user-data');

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
        const electronBin = buildElectronExecutablePath({rootDir: REPO_ROOT});
        if (process.platform === 'linux' && !process.env.DISPLAY) {
            command = 'xvfb-run';
            args = ['-a', electronBin, '--no-sandbox', '--disable-setuid-sandbox', `--user-data-dir=${userDataDir}`, appEntry.appPath];
        } else {
            command = electronBin;
            args = [`--user-data-dir=${userDataDir}`, appEntry.appPath];
        }
    }

    const pageOpsPath = resolveNativePageOpsPath();
    const run = spawnSync(command, args, {
        cwd: REPO_ROOT,
        env: {
            ...sanitizeElectronLaunchEnv(process.env),
            EVB_AUTOMATION_NO_FOCUS: '1',
            EVB_AUTOMATION_HIDE_WINDOW: '1',
            EVB_APP_STATE_DIR: appStateDir,
            ...(pageOpsPath ? {EVB_PDF_PAGE_OPS_PATH: pageOpsPath} : {}),
            EVB_W05_OCR_HARNESS_INPUT: inputJsonPath,
            EVB_W05_OCR_HARNESS_OUTPUT: outputJsonPath,
        },
        encoding: 'utf8',
        timeout: 240_000,
    });
    if (run.status !== 0) {
        throw new Error(
            `Hidden Electron OCR harness failed (status=${run.status}, signal=${run.signal}):\nSTDOUT:\n${run.stdout}\nSTDERR:\n${run.stderr}`,
        );
    }
    return JSON.parse(await readFile(outputJsonPath, 'utf8')) as IHarnessOutput;
}

let workRoot = '';
let outputsDir = '';
let harnessResult: IHarnessOutput;

describe('W05-raster Cutover 2 (Desktop OCR) hidden-Electron verification and pdftoppm parity', () => {
    beforeAll(async () => {
        const devkitTmp = join(REPO_ROOT, '.devkit', 'tmp');
        await mkdir(devkitTmp, {recursive: true});
        workRoot = await mkdtemp(join(devkitTmp, 'w05-ocr-cutover-'));
        const fixturesDir = join(workRoot, 'fixtures');
        outputsDir = join(workRoot, 'outputs');
        await mkdir(fixturesDir, {recursive: true});
        await mkdir(outputsDir, {recursive: true});

        const multilingualFixture = join(fixturesDir, 'ocr-multilingual-scan.pdf');
        const geometryFixture = join(fixturesDir, 'ocr-geometry-userunit-rotate-crop.pdf');
        const annotatedFixture = join(fixturesDir, 'ocr-annotated-scan.pdf');
        const mixedOversizedFixture = join(fixturesDir, 'ocr-mixed-valid-oversized.pdf');
        await Promise.all([
            buildMultilingualScannedFixture(multilingualFixture),
            buildGeometryOcrFixture(geometryFixture),
            buildAnnotatedScanFixture(annotatedFixture),
            buildMixedValidAndOversizedFixture(mixedOversizedFixture),
        ]);

        harnessResult = await executeHiddenElectronOcrHarness(workRoot, {
            repoRoot: REPO_ROOT,
            outputDir: outputsDir,
            tessdataPath: TESSDATA_DIR,
            cases: [
                {
                    id: 'multilingual-scan',
                    inputPath: multilingualFixture,
                    outputPath: join(outputsDir, 'multilingual-scan.candidate.pdf'),
                    pages: [
                        {pageNumber: 1, languages: ['eng']},
                        {pageNumber: 2, languages: ['ell']},
                    ],
                    options: {renderDpi: 150, supersessionPolicy: 'replace-all', replaceAllAcknowledged: true},
                },
                {
                    id: 'geometry-userunit-rotate-crop',
                    inputPath: geometryFixture,
                    outputPath: join(outputsDir, 'geometry.candidate.pdf'),
                    pages: [
                        {pageNumber: 1, languages: ['eng']},
                        {pageNumber: 2, languages: ['eng']},
                        {pageNumber: 3, languages: ['eng']},
                    ],
                    options: {renderDpi: 150, supersessionPolicy: 'replace-all', replaceAllAcknowledged: true},
                },
                {
                    id: 'annotated-scan',
                    inputPath: annotatedFixture,
                    sharedTempDir: join(workRoot, 'shared-checkpoint-temp'),
                    outputPath: join(outputsDir, 'annotated.candidate.pdf'),
                    resumedOutputPath: join(outputsDir, 'annotated.resumed.pdf'),
                    pages: [{pageNumber: 1, languages: ['eng']}],
                    options: {renderDpi: 150, supersessionPolicy: 'replace-all', replaceAllAcknowledged: true},
                },
                {
                    id: 'mixed-valid-and-oversized',
                    inputPath: mixedOversizedFixture,
                    outputPath: join(outputsDir, 'mixed-valid-oversized.candidate.pdf'),
                    pages: [
                        {pageNumber: 1, languages: ['eng']},
                        {pageNumber: 2, languages: ['eng']},
                    ],
                    options: {renderDpi: 300, supersessionPolicy: 'replace-all', replaceAllAcknowledged: true},
                },
            ],
            cancelCase: {
                inputPath: NOLDEKE_SCAN_PDF,
                pages: [
                    {pageNumber: 1, languages: ['deu']},
                    {pageNumber: 2, languages: ['deu']},
                    {pageNumber: 3, languages: ['deu']},
                    {pageNumber: 4, languages: ['deu']},
                ],
                options: {renderDpi: 300, supersessionPolicy: 'replace-all', replaceAllAcknowledged: true},
            },
        });
        if (process.env.EVB_W05_OCR_DUMP_METRICS) {
            await writeFile(process.env.EVB_W05_OCR_DUMP_METRICS, JSON.stringify(harnessResult, null, 2), 'utf8');
        }
    });

    afterAll(async () => {
        if (workRoot) {
            await rm(workRoot, {recursive: true, force: true}).catch(() => undefined);
        }
    });

    it('recognizes English and Greek (ell-registry) scans with selectable coordinates and zero pdftoppm invocations', async () => {
        // 1. Multilingual English + Greek scan
        const multi = harnessResult.cases.find((c) => c.id === 'multilingual-scan')!;
        expect(multi.candidate.success).toBe(true);
        expect(multi.candidate.rasterWindowsCreated).toBeGreaterThanOrEqual(1);
        expect(multi.candidate.pdftoppmInvocations).toBe(0);
        expect(multi.candidate.exclusiveFromSiblingViewer).toBe(true);
        expect(multi.candidate.allRasterRenderersExited).toBe(true);
        expect(multi.candidate.leakedRasterHostDirs).toBe(0);
        expect(multi.candidate.brokerNativeProcessesAfter).toBe(0);

        const multiCandPdf = join(outputsDir, 'multilingual-scan.candidate.pdf');

        // Page 1 (English) via BOTH pdftotext and pdfjsPageText!
        const p1CandText = extractPdftotext(multiCandPdf, 1);
        const p1CandPdfjs = await extractPdfjsCatalogText(multiCandPdf, 1);
        expect(p1CandText).toContain('EVB VIEWER DESKTOP OCR');
        expect(p1CandText).toContain('PDF RASTER HOST PARITY CHECK');
        expect(p1CandText).toContain('ALPHA BRAVO CHARLIE 2026');
        expect(p1CandPdfjs).toContain('EVB VIEWER DESKTOP OCR');

        // Verify selectable word bounding boxes lie within the 550x300 pt page bounds!
        const p1CandBoxes = extractPdftotextBboxWords(multiCandPdf, 1);
        expect(p1CandBoxes.length).toBeGreaterThanOrEqual(8);
        const candAlpha = p1CandBoxes.find((w) => w.text.toUpperCase() === 'ALPHA');
        expect(candAlpha).toBeDefined();
        expect(candAlpha!.xMin).toBeGreaterThan(10);
        expect(candAlpha!.xMax).toBeLessThan(200);
        expect(candAlpha!.yMin).toBeGreaterThan(80);
        expect(candAlpha!.yMax).toBeLessThan(260);

        // Page 2 (Real Greek scan)
        const p2CandText = extractPdftotext(multiCandPdf, 2);
        expect(p2CandText.trim().length).toBeGreaterThan(20);
        expect(normalizeWords(p2CandText).length).toBeGreaterThanOrEqual(5);
    });

    it('preserves UserUnit=2, rotated negative/fractional CropBox, Real /Rotate 90.0, visible annotation appearance, and D26 oversized page refusal with 0 pdftoppm calls', async () => {
        // 1. UserUnit=2 + rotated fractional CropBox + Real /Rotate 90.0
        const geom = harnessResult.cases.find((c) => c.id === 'geometry-userunit-rotate-crop')!;
        expect(geom.candidate.success).toBe(true);
        expect(geom.candidate.rasterWindowsCreated).toBeGreaterThanOrEqual(1);
        expect(geom.candidate.pdftoppmInvocations).toBe(0);
        expect(geom.candidate.exclusiveFromSiblingViewer).toBe(true);
        expect(geom.candidate.allRasterRenderersExited).toBe(true);
        expect(geom.candidate.leakedRasterHostDirs).toBe(0);

        const geomCandPdf = join(outputsDir, 'geometry.candidate.pdf');

        // Page 1: UserUnit=2
        const g1Cand = extractPdftotext(geomCandPdf, 1);
        expect(g1Cand).toContain('USERUNIT');
        expect(g1Cand).toContain('PHYSICAL');
        const g1CandBoxes = extractPdftotextBboxWords(geomCandPdf, 1);
        const candPhysical = g1CandBoxes.find((w) => w.text.toUpperCase() === 'PHYSICAL');
        expect(candPhysical).toBeDefined();
        expect(candPhysical!.xMin).toBeGreaterThan(5);
        expect(candPhysical!.xMax).toBeLessThan(350);

        // Page 2: Rotated 90 + negative MediaBox + inset fractional CropBox
        const g2Cand = extractPdftotext(geomCandPdf, 2);
        expect(g2Cand).toContain('ROTATED');
        expect(g2Cand).toContain('CROPBOX');

        // Page 3: Real /Rotate 90.0 (PDF.js honors Real /Rotate 90.0 natively!)
        const g3Cand = extractPdftotext(geomCandPdf, 3);
        expect(g3Cand).toContain('REAL');
        expect(g3Cand).toContain('ROTATE');
        expect(g3Cand).toContain('NINETY');

        // 2. Visible annotation appearance stream MUST be recognized (`annotations: 'enable'`), hidden F=2 MUST NOT!
        const annot = harnessResult.cases.find((c) => c.id === 'annotated-scan')!;
        expect(annot.candidate.success).toBe(true);
        expect(annot.candidate.rasterWindowsCreated).toBeGreaterThanOrEqual(1);
        expect(annot.candidate.pdftoppmInvocations).toBe(0);
        expect(annot.candidate.allRasterRenderersExited).toBe(true);
        expect(annot.candidate.leakedRasterHostDirs).toBe(0);

        const annotCandPdf = join(outputsDir, 'annotated.candidate.pdf');
        const annotCandText = extractPdftotext(annotCandPdf, 1);
        expect(annotCandText).toContain('BASE SCANNED DOCUMENT');
        expect(annotCandText).toContain('STAMPED ANNOTATION');
        expect(annotCandText).not.toContain('SECRET HIDDEN');

        // 3. Mixed valid + >45 MP oversized page: page 2 fails with diagnostic while page 1 finishes & merges, ZERO pdftoppm calls!
        const mixed = harnessResult.cases.find((c) => c.id === 'mixed-valid-and-oversized')!;
        expect(mixed.candidate.success).toBe(true);
        expect(mixed.candidate.rasterWindowsCreated).toBeGreaterThanOrEqual(1);
        expect(mixed.candidate.pdftoppmInvocations).toBe(0);
        expect(mixed.candidate.allRasterRenderersExited).toBe(true);
        expect(mixed.candidate.leakedRasterHostDirs).toBe(0);
        expect(mixed.candidate.errors).toEqual([expect.stringMatching(/Page 2:.*10000x10000.*exceeds limits/u)]);
        const mixedCandText = extractPdftotext(join(outputsDir, 'mixed-valid-oversized.candidate.pdf'), 1);
        expect(mixedCandText).toContain('SIBLING PAGE SURVIVES');
        expect(mixedCandText).toContain('OVERSIZED REFUSAL');
    });

    it('resumes from v10 pdfRasterHost checkpoints without re-rendering and cleans up cleanly on mid-raster cancellation (K1)', () => {
        const annot = harnessResult.cases.find((c) => c.id === 'annotated-scan')!;
        expect(annot.candidate.success).toBe(true);
        expect(annot.candidate.rasterWindowsCreated).toBeGreaterThanOrEqual(1);
        expect(annot.candidate.pdftoppmInvocations).toBe(0);
        // Candidate resume against the SAME sharedTempDir MUST reuse candidate's own checkpoints!
        expect(annot.resumed!.success).toBe(true);
        expect(annot.resumed!.rasterWindowsCreated).toBe(0);
        expect(annot.resumed!.pdftoppmInvocations).toBe(0);

        // Mid-raster cancellation during observed in-flight page 2 render (after page 1 completed & staged)
        // + K1 renderer exit + zero leaked broker leases + zero leaked scratch dirs!
        const cancelResult = harnessResult.cancelResult!;
        expect(cancelResult.cancelTriggered).toBe(true);
        expect(cancelResult.completedPagesBeforeCancel).toBe(1);
        expect(cancelResult.inFlightRenderPage).toBe(2);
        expect(cancelResult.abortedActiveRenderPage).toBe(2);
        expect(cancelResult.completedPagesTotal).toBe(1);
        expect(cancelResult.rejectedName).toBe('AbortError');
        expect(cancelResult.rasterWindowsCreated).toBeGreaterThanOrEqual(1);
        expect(cancelResult.pdftoppmInvocations).toBe(0);
        expect(cancelResult.allRasterRenderersExited).toBe(true);
        expect(cancelResult.leakedRasterHostDirs).toBe(0);
        expect(cancelResult.brokerActiveAfter).toBe(0);
        expect(harnessResult.finalBrokerActive).toBe(0);
    });
});

describe('W05-raster Cutover 2 (Desktop OCR) German early-print recognition (noldeke-1880-raw-scan.pdf)', () => {
    let noldekeWorkRoot = '';
    let noldekeOutputsDir = '';
    let noldekeResult: IHarnessOutput;

    beforeAll(async () => {
        const devkitTmp = join(REPO_ROOT, '.devkit', 'tmp');
        await mkdir(devkitTmp, {recursive: true});
        noldekeWorkRoot = await mkdtemp(join(devkitTmp, 'w05-ocr-noldeke-'));
        noldekeOutputsDir = join(noldekeWorkRoot, 'outputs');
        await mkdir(noldekeOutputsDir, {recursive: true});

        noldekeResult = await executeHiddenElectronOcrHarness(noldekeWorkRoot, {
            repoRoot: REPO_ROOT,
            outputDir: noldekeOutputsDir,
            tessdataPath: TESSDATA_DIR,
            cases: [
                {
                    id: 'noldeke-1880-deu',
                    inputPath: NOLDEKE_SCAN_PDF,
                    outputPath: join(noldekeOutputsDir, 'noldeke-1880.candidate.pdf'),
                    pages: [{pageNumber: 1, languages: ['deu']}],
                    options: {renderDpi: 150, supersessionPolicy: 'replace-all', replaceAllAcknowledged: true},
                },
            ],
        });
        if (process.env.EVB_W05_OCR_DUMP_METRICS) {
            const existing = existsSync(process.env.EVB_W05_OCR_DUMP_METRICS)
                ? (JSON.parse(await readFile(process.env.EVB_W05_OCR_DUMP_METRICS, 'utf8')) as IHarnessOutput)
                : null;
            const merged = existing
                ? {
                      ...existing,
                      cases: [...existing.cases, ...noldekeResult.cases],
                  }
                : noldekeResult;
            await writeFile(process.env.EVB_W05_OCR_DUMP_METRICS, JSON.stringify(merged, null, 2), 'utf8');
        }
    });

    afterAll(async () => {
        if (noldekeWorkRoot) {
            await rm(noldekeWorkRoot, {recursive: true, force: true}).catch(() => undefined);
        }
    });

    it('recognizes German early-print text on noldeke-1880-raw-scan.pdf page 1 with zero pdftoppm invocations', async () => {
        const noldeke = noldekeResult.cases.find((c) => c.id === 'noldeke-1880-deu')!;
        expect(noldeke.candidate.success).toBe(true);
        expect(noldeke.candidate.errors).toEqual([]);
        expect(noldeke.candidate.rasterWindowsCreated).toBeGreaterThanOrEqual(1);
        expect(noldeke.candidate.pdftoppmInvocations).toBe(0);
        expect(noldeke.candidate.exclusiveFromSiblingViewer).toBe(true);
        expect(noldeke.candidate.allRasterRenderersExited).toBe(true);
        expect(noldeke.candidate.leakedRasterHostDirs).toBe(0);
        expect(noldeke.candidate.brokerNativeProcessesAfter).toBe(0);
        expect(noldekeResult.finalBrokerActive).toBe(0);

        const noldekeCandPdf = join(noldekeOutputsDir, 'noldeke-1880.candidate.pdf');
        const candText = extractPdftotext(noldekeCandPdf, 1);
        const candPdfjsText = await extractPdfjsCatalogText(noldekeCandPdf, 1);

        expect(normalizeWords(candText).length).toBeGreaterThanOrEqual(20);
        expect(candPdfjsText.trim().length).toBeGreaterThan(20);
    });
});
