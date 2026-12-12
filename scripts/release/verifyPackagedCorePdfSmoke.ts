import { createHash } from 'node:crypto';
import { access, copyFile, mkdtemp, readFile, readdir, realpath, rm, writeFile } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import path from 'node:path';
import { setTimeout as delay } from 'node:timers/promises';
import { fileURLToPath } from 'node:url';
import { GlobalFonts } from '@napi-rs/canvas';
import { PDFDocument } from 'pdf-lib';
import puppeteer from 'puppeteer-core';
import type { Page } from 'puppeteer-core';
import { APP_LOG_FILE_NAME } from '@contracts/logRecord';
import { PACKAGED_STARTUP_READY_MARKER } from '@contracts/packagedStartupReadyMarker';
import type { IPageOpsMetadataSnapshot } from '@contracts/electronApiPageOps';
import type { IPdfBookmarkEntry } from '@contracts/pdfBookmarkEntry';
import { requirePageIndex, requirePageNumber } from '@contracts/pageNumbers';
import { isErrnoException } from '@contracts/runtimeGuards';
import type { TWorkerBundleId } from '@electron-worker-bundles/electronWorkerBundles.js';
import {
    assertNoPackagedRendererFailures,
    assertNoRetiredNativeToolRequests,
    stripRetiredNativeToolEnv,
} from '@scripts/release/assertNoPackagedRendererFailures';
import { startOwnedPackagedProcess } from '@scripts/release/runPackagedAutomation';
import type { IOwnedPackagedProcess } from '@scripts/release/runPackagedAutomation';
import { waitForPackagedCdpEndpoint, waitForPackagedRendererPage } from '@scripts/release/waitForPackagedCdpEndpoint';
import { findFreePort, isProcessAlive } from '@scripts/electron-run/electronRunProcessTree';
import { capturePackagedCorePdfFailureArtifacts } from '@tests/e2e/electron/helpers/capturePackagedCorePdfFailureArtifacts';
import {
    assertOcrPdfSemanticOutput,
    getActiveWorkspaceWorkingCopyPath,
    readDocumentBytes,
    runOcrSearchablePdf,
    rotatePages,
} from '@tests/e2e/electron/helpers/electronApiHelpers';
import {
    clickVisibleToolbarButton,
    openAnnotationsTab,
    openDjvuInApp,
    openPdfInApp,
    saveViaWindowHandle,
    waitForPdfLoaded,
    waitForViewerInteractive,
} from '@tests/e2e/electron/helpers/viewerCore';
import { createCanonicalTextBoxWithPointer } from '@tests/e2e/electron/helpers/viewerAnnotations';
import { installPageEvaluationShims } from '@tests/e2e/electron/helpers/pageRuntime';
import { getWorkspaceToolbarSnapshot } from '@tests/e2e/electron/helpers/workspaceExpose';
import {
    buildNonEmbeddedCjkSearchFixtureBytes,
    NON_EMBEDDED_CJK_SEARCH_FIXTURE_QUERY,
    readPdfAnnotationSummary,
    readPdfCatalogWithPdfjs,
} from '@tests/e2e/electron/helpers/fixtures';
import { readHybridScannedFolioWordCounts, writeHybridScannedFolioFixturePdf } from '@tests/helpers/ocrOutputFixtures';
import type { IE2EWindow } from '@tests/e2e/electron/helpers/e2EWindow';

const STARTUP_TIMEOUT_MS = 75_000;
const OPERATION_TIMEOUT_MS = 45_000;
const SHUTDOWN_TIMEOUT_MS = 8_000;
type TConnectedBrowser = Awaited<ReturnType<typeof puppeteer.connect>>;

/**
 * One semantic operation below per packaged worker bundle, each started from
 * app.asar.unpacked by the packaged main process. Keyed by every bundle id, so
 * a new bundle does not type-check until this smoke covers it or says why not.
 * Each covered entry was checked by removing that bundle from a local package
 * and watching this smoke fail.
 */
const PACKAGED_WORKER_ROLE_OPERATIONS = {
    // Shared utility-process host foundation; feature slices (Scan Cleanup,
    // DjVu, Search, PageOps, QPDF, PDF Combine, and Image Encode) wire onto it.
    'desktop-engine-host': null,
    'pdf-search': 'native search finds the Latin fixture text',
    'pdf-text': 'search extracts Latin and multi-script page text via evb-pdf-page-ops.wasm, and hybrid OCR probes existing text',
    'pdf-page-ops': 'document open and metadata-preserving page rotation',
    'pdf-image-combine-staged-host': 'PNG image export',
    // Parallel assembly runs only for 5+ page combines under a multi-token
    // lease (DjVu to PDF conversion, Scan Cleanup apply). DjVu conversion needs
    // a .pdf Save destination, and this session answers every Save dialog with
    // the PNG export path.
    'pdf-image-combine-prepare': null,
    'djvu-engine': 'a five-page DjVu opens for viewing',
    'ocr-engine-host': 'OCR of the scanned and hybrid fixtures',
    'ocr-engine': 'OCR of the scanned and hybrid fixtures',
    'scan-cleanup-engine': 'Scan Cleanup page detection and preview',
    // The threaded engine runs only for single-page Scan Cleanup apply runs;
    // this smoke stops at detection and preview.
    'scan-cleanup-engine-threads-controller': null,
    'scan-cleanup-engine-thread': null,
} as const satisfies Record<TWorkerBundleId, string | null>;

const PACKAGED_SMOKE_BOOKMARKS: IPdfBookmarkEntry[] = [
    {
        title: 'First page',
        pageIndex: requirePageIndex(0),
        namedDest: null,
        bold: false,
        italic: false,
        color: null,
        items: [],
    },
    {
        title: 'Second page',
        pageIndex: requirePageIndex(1),
        namedDest: null,
        bold: false,
        italic: false,
        color: null,
        items: [],
    },
];

const PACKAGED_SMOKE_METADATA: IPageOpsMetadataSnapshot = {
    pageLabels: null,
    pageLabelRanges: [
        {
            startPage: 1,
            style: 'r',
            prefix: 'front-',
            startNumber: 1,
        },
        {
            startPage: 2,
            style: 'D',
            prefix: 'body-',
            startNumber: 1,
        },
    ],
    bookmarks: PACKAGED_SMOKE_BOOKMARKS.map((bookmark) => ({ ...bookmark })),
    untitledBookmarkLabel: 'Untitled',
};

function sha256(bytes: Uint8Array) {
    return createHash('sha256').update(bytes).digest('hex');
}

async function assertNoPageOperationResidue(workingCopyPath: string) {
    const directoryPath = path.dirname(workingCopyPath);
    const fileName = path.basename(workingCopyPath);
    const residue = (await readdir(directoryPath)).filter(
        (name) =>
            name.startsWith(`.${fileName}.evb-tmp-`) ||
            name.startsWith(`.${fileName}.bak-`) ||
            (name.startsWith(`.${fileName}.`) && name.endsWith('.tmp')) ||
            name.startsWith('journal'),
    );
    if (residue.length > 0) {
        throw new Error(`Packaged smoke page operation left transaction residue: ${residue.join(', ')}`);
    }
}

function parseExecutablePath(args: string[]) {
    const index = args.indexOf('--executable');
    const executablePath = index >= 0 ? args[index + 1] : undefined;
    if (!executablePath) {
        throw new Error('Usage: verifyPackagedCorePdfSmoke.ts --executable <packaged-executable>');
    }
    return path.resolve(executablePath);
}

// Two text pages whose page labels and outline were written by pdf-page-ops.
const PACKAGED_SMOKE_FIXTURE = path.resolve(
    path.dirname(fileURLToPath(import.meta.url)),
    '../../tests/fixtures/release/packaged-core-smoke.pdf',
);
const PACKAGED_OCR_SMOKE_FIXTURE = path.resolve(
    path.dirname(fileURLToPath(import.meta.url)),
    '../../tests/fixtures/release/packaged-core-ocr-smoke.pdf',
);
const PACKAGED_MULTISCRIPT_SMOKE_FIXTURE = path.resolve(
    path.dirname(fileURLToPath(import.meta.url)),
    '../../tests/fixtures/browser/search/foreign-rtl.pdf',
);
const PACKAGED_MULTISCRIPT_SMOKE_QUERY = 'הַקְדְשָה';
const PACKAGED_DJVU_SMOKE_FIXTURE = path.resolve(
    path.dirname(fileURLToPath(import.meta.url)),
    '../../tests/fixtures/djvu/sources/browser-tiff-5-pages.djvu',
);
// The hybrid fixture's scanned body text is drawn in this face, as the OCR output contract draws it.
const OCR_FIXTURE_FONT = path.resolve(
    path.dirname(fileURLToPath(import.meta.url)),
    '../../scripts/fixtures/ocr-language-fonts/NotoSans-Regular.ttf',
);
// Lines the packaged main process or workers log when text extraction,
// existing-text / painted-text probing, or packaged WASM loading fails.
const TEXT_PROBE_FAILURE_PATTERN =
    /Existing-text probe failed|Painted-text box probe failed|WASM integrity check failed|evb-pdf-page-ops\.wasm was not found|Rust viewer (?:document|page geometry|text|structure) query (?:returned unsupported|is unsupported)|PDF\.js asset|PDF\.js snapshot|pdfjsAssetRoot/u;

export function assertNoPackagedTextProbeFailures(sources: readonly string[]) {
    const failures = sources.flatMap((text) => text.split(/\r?\n/u)).filter((line) => TEXT_PROBE_FAILURE_PATTERN.test(line));
    if (failures.length > 0) {
        throw new Error(`Packaged smoke logged text-probe or WASM failures:\n${failures.join('\n')}`);
    }
}

async function waitForSaveEnabled(page: Page) {
    const deadline = Date.now() + OPERATION_TIMEOUT_MS;
    while (Date.now() < deadline) {
        const snapshot = await getWorkspaceToolbarSnapshot(page);
        if (snapshot?.canSave === true && snapshot.isAnySaving !== true) {
            return;
        }
        await delay(100);
    }
    throw new Error('Packaged smoke Save action did not become enabled');
}

async function waitForSavedAnnotation(filePath: string, timeoutMs: number) {
    const deadline = Date.now() + timeoutMs;
    let summary = await readPdfAnnotationSummary(filePath);

    while (Date.now() < deadline) {
        if ((summary.bySubtype.FreeText ?? 0) > 0) {
            return summary;
        }
        await delay(150);
        summary = await readPdfAnnotationSummary(filePath);
    }

    throw new Error(`Packaged smoke annotation was not persisted to the source PDF: ${JSON.stringify(summary)}`);
}

async function waitForProcessExit(pid: number, timeoutMs: number) {
    const deadline = Date.now() + timeoutMs;
    while (Date.now() < deadline) {
        if (!isProcessAlive(pid)) {
            return true;
        }
        await delay(100);
    }
    return !isProcessAlive(pid);
}

export function assertPackagedStartupReadyMarker(appLogContents: string, appLogPath: string): void {
    if (!appLogContents.includes(PACKAGED_STARTUP_READY_MARKER)) {
        throw new Error(`Packaged smoke did not record ${PACKAGED_STARTUP_READY_MARKER} in ${appLogPath}`);
    }
}

export async function quitAppGracefully(
    page: { evaluate: (fn: () => Promise<void>) => Promise<unknown> } | null,
    exited?: Promise<unknown>,
) {
    if (!page) {
        return;
    }
    // Browser.close reaches Electron as a person's Quit, which asks each window
    // with unsaved work for a close decision that this hidden session never
    // answers. The automation hook requests the coordinated quit instead.
    const timeoutController = new AbortController();
    const shutdownTimeout = delay(SHUTDOWN_TIMEOUT_MS, undefined, {
        ref: false,
        signal: timeoutController.signal,
    }).catch(() => {});
    try {
        const racers: Promise<unknown>[] = [
            page
                .evaluate(() => {
                    const quit = (window as { __quitForAutomation?: () => Promise<void> }).__quitForAutomation;
                    if (typeof quit !== 'function') {
                        throw new Error('Packaged smoke session does not expose quit automation');
                    }
                    return quit();
                })
                .catch(() => {}),
            shutdownTimeout,
        ];
        if (exited) {
            racers.push(exited.catch(() => {}));
        }
        await Promise.race(racers);
    } finally {
        timeoutController.abort();
    }
}

async function assertPathAbsent(pathToCheck: string, description: string): Promise<void> {
    try {
        await access(pathToCheck);
    } catch (error) {
        if (isErrnoException(error) && error.code === 'ENOENT') {
            return;
        }
        throw error;
    }

    throw new Error(`Packaged smoke cleanup left ${description} at ${pathToCheck}`);
}

export interface IPackagedSmokePhaseSnapshot {
    phase: string;
    elapsedSeconds: string;
}

export class PackagedSmokePhaseTracker {
    private currentPhase = 'initializing';
    private phaseStartedAt: number;
    private readonly now: () => number;
    private readonly log: (line: string) => void;

    constructor(options: { now?: () => number; log?: (line: string) => void } = {}) {
        this.now = options.now ?? (() => Date.now());
        this.log = options.log ?? ((line) => console.log(line));
        this.phaseStartedAt = this.now();
    }

    setPhase(phase: string): void {
        this.currentPhase = phase;
        this.phaseStartedAt = this.now();
        this.log(`[packaged-smoke] [phase] ${phase}`);
    }

    snapshot(): IPackagedSmokePhaseSnapshot {
        const elapsedMs = Math.max(0, this.now() - this.phaseStartedAt);
        return {
            phase: this.currentPhase,
            elapsedSeconds: (elapsedMs / 1000).toFixed(1),
        };
    }

    formatSignalMessage(signal: NodeJS.Signals): string {
        const { phase, elapsedSeconds } = this.snapshot();
        return `[packaged-smoke] [signal ${signal}] active phase: ${phase} (${elapsedSeconds}s)`;
    }

    annotateError(error: unknown): Error {
        const baseError = error instanceof Error ? error : new Error(String(error));
        const { phase, elapsedSeconds } = this.snapshot();
        const phaseNote = `[phase: ${phase}, elapsed: ${elapsedSeconds}s]`;
        if (baseError.message.includes(phaseNote)) {
            return baseError;
        }
        const annotated = new Error(`${baseError.message} ${phaseNote}`, { cause: baseError });
        annotated.name = baseError.name;
        if (baseError.stack) {
            annotated.stack = baseError.stack.replace(baseError.message, annotated.message);
        }
        return annotated;
    }
}

async function run() {
    const phaseTracker = new PackagedSmokePhaseTracker();
    let starting: Promise<IOwnedPackagedProcess> | null = null;
    const stopOnSignal = (signal: NodeJS.Signals) => {
        console.error(phaseTracker.formatSignalMessage(signal));
        const pendingStop = starting ? starting.then((active) => active.stop()) : Promise.resolve();
        void pendingStop.catch((error) => console.error(error)).finally(() => process.exit(signal === 'SIGINT' ? 130 : 143));
    };
    process.on('SIGINT', stopOnSignal);
    process.on('SIGTERM', stopOnSignal);

    let workDirectory: string | null = null;
    let fixtureDirectory: string | null = null;
    let isolatedPathDirectory: string | null = null;
    let owned: IOwnedPackagedProcess | null = null;
    let browser: TConnectedBrowser | null = null;
    let page: Page | null = null;
    let primaryError: Error | null = null;
    const cleanupErrors: Error[] = [];
    const recordCleanupError = (error: unknown): void => {
        cleanupErrors.push(error instanceof Error ? error : new Error(String(error)));
    };

    try {
        phaseTracker.setPhase('prepare fixtures');
        const executablePath = parseExecutablePath(process.argv.slice(2));
        // The owner claims each empty root and keeps the profile, logs and launch copy inside it.
        workDirectory = await mkdtemp(path.join(tmpdir(), 'evb-packaged-core-smoke-'));
        fixtureDirectory = await mkdtemp(path.join(tmpdir(), 'evb-packaged-core-fixtures-'));
        isolatedPathDirectory = await mkdtemp(path.join(tmpdir(), 'evb-packaged-core-path-'));
        const fixturePath = path.join(fixtureDirectory, 'packaged-core-smoke.pdf');
        const ocrFixturePath = path.join(fixtureDirectory, 'packaged-core-ocr-smoke.pdf');
        const exportedImagePath = path.join(fixtureDirectory, 'packaged-core-export.png');
        const multiscriptFixturePath = path.join(fixtureDirectory, 'packaged-core-multiscript-search.pdf');
        const cjkFixturePath = path.join(fixtureDirectory, 'packaged-core-cjk-search.pdf');
        const hybridOcrFixturePath = path.join(fixtureDirectory, 'packaged-core-hybrid-ocr.pdf');
        const djvuFixturePath = path.join(fixtureDirectory, 'packaged-core-five-pages.djvu');
        const cdpPort = await findFreePort();
        await copyFile(PACKAGED_SMOKE_FIXTURE, fixturePath);
        await copyFile(PACKAGED_OCR_SMOKE_FIXTURE, ocrFixturePath);
        await copyFile(PACKAGED_MULTISCRIPT_SMOKE_FIXTURE, multiscriptFixturePath);
        await writeFile(cjkFixturePath, await buildNonEmbeddedCjkSearchFixtureBytes());
        await copyFile(PACKAGED_DJVU_SMOKE_FIXTURE, djvuFixturePath);
        if (!GlobalFonts.registerFromPath(OCR_FIXTURE_FONT, 'EvbOcrJourneySans')) {
            throw new Error(`Packaged smoke could not register the OCR fixture font ${OCR_FIXTURE_FONT}`);
        }
        await writeHybridScannedFolioFixturePdf(hybridOcrFixturePath);

        // The owned launch is detached from this terminal, so an interrupt has to stop it here.
        phaseTracker.setPhase('launch packaged app');
        starting = startOwnedPackagedProcess({
            executablePath,
            workDirectory,
            args: ['--no-sandbox', '--disable-setuid-sandbox', `--remote-debugging-port=${cdpPort}`],
            sessionName: 'packaged-core-pdf-smoke',
            // Finder and desktop launchers start the app in /. Windows keeps the
            // runner's empty task-owned directory, which holds no app files either.
            ...(process.platform === 'win32' ? {} : { cwd: '/' }),
            env: {
                ...stripRetiredNativeToolEnv(process.env, { shadowDirRoot: isolatedPathDirectory }),
                ELECTRON_FILE_LOG_LEVEL: 'debug',
                EVB_E2E_SAVE_DIALOG_PATH: exportedImagePath,
                EVB_ENABLE_RENDERER_FILE_OPEN_HELPER: '1',
                EVB_STARTUP_TRACE: '1',
            },
            stdio: ['ignore', 'pipe', 'pipe'],
        });
        // Node prints a deprecation on the main process's stderr, once per launch.
        // Only a packaged app serves its renderer from app.asar, where a stat call
        // raised DEP0180 on every start.
        const mainProcessDeprecations: string[] = [];
        const mainProcessStderrChunks: string[] = [];
        let stderrPartialLine = '';
        const collectDeprecations = (text: string) => {
            mainProcessStderrChunks.push(text);
            const lines = `${stderrPartialLine}${text}`.split(/\r?\n/u);
            stderrPartialLine = lines.pop() ?? '';
            for (const line of lines) {
                if (line.includes('DeprecationWarning')) {
                    mainProcessDeprecations.push(`[packaged-main:stderr] ${line.trim()}`);
                }
            }
        };

        owned = await starting;
        const { child } = owned;
        child.stdout?.pipe(process.stdout);
        child.stderr?.pipe(process.stderr);
        child.stderr?.on('data', (chunk: Buffer) => collectDeprecations(chunk.toString('utf8')));
        const browserWSEndpoint = await waitForPackagedCdpEndpoint(cdpPort, STARTUP_TIMEOUT_MS, 'Packaged Electron');
        browser = await puppeteer.connect({
            browserWSEndpoint,
            defaultViewport: null,
            protocolTimeout: 420_000,
        });
        // CDP answers before the main process has created its BrowserWindow, so a
        // single pages() snapshot taken right after connect can be empty.
        page = await waitForPackagedRendererPage(browser, STARTUP_TIMEOUT_MS, 'Packaged Electron');
        const rendererFailures: string[] = [];
        page.on('console', (message) => {
            const renderedMessage = `[packaged-renderer:${message.type()}] ${message.text()}`;
            if (message.type() === 'error') {
                rendererFailures.push(renderedMessage);
                console.error(renderedMessage);
            } else if (message.type() === 'warn') {
                console.warn(renderedMessage);
            }
        });
        page.on('pageerror', (error) => {
            const errorDetails = error instanceof Error ? (error.stack ?? error.message) : String(error);
            const renderedError = `[packaged-renderer:pageerror] ${errorDetails}`;
            rendererFailures.push(renderedError);
            console.error(renderedError);
        });

        phaseTracker.setPhase('open core PDF and wait for interactive viewer');
        await installPageEvaluationShims(page);
        await openPdfInApp(page, fixturePath, STARTUP_TIMEOUT_MS);
        await waitForPdfLoaded(page, STARTUP_TIMEOUT_MS);
        await waitForViewerInteractive(page, STARTUP_TIMEOUT_MS);

        phaseTracker.setPhase('create and save annotation');
        await openAnnotationsTab(page, OPERATION_TIMEOUT_MS);
        const annotationText = `Packaged smoke annotation ${Date.now()}`;
        await createCanonicalTextBoxWithPointer(page, annotationText, {
            x: 0.4,
            y: 0.3,
        });
        await page.keyboard.press('Escape');
        await waitForSaveEnabled(page);
        await saveViaWindowHandle(page, OPERATION_TIMEOUT_MS);
        await waitForSavedAnnotation(fixturePath, OPERATION_TIMEOUT_MS);
        const originalHashBeforeRotation = sha256(await readFile(fixturePath));

        phaseTracker.setPhase('rotate pages and verify metadata');
        const workingCopyPath = await getActiveWorkspaceWorkingCopyPath(page);
        const rotateResult = await rotatePages(page, workingCopyPath, [1], 2, 90, PACKAGED_SMOKE_METADATA);
        if (!rotateResult.success) {
            throw new Error('Packaged smoke page rotation failed');
        }
        const rotatedBytes = await readDocumentBytes(page, workingCopyPath);
        const rotatedDocument = await PDFDocument.load(rotatedBytes, { updateMetadata: false });
        if (rotatedDocument.getPage(0).getRotation().angle !== 90) {
            throw new Error('Packaged smoke page rotation was not persisted to PDF bytes');
        }
        const rotatedCatalog = await readPdfCatalogWithPdfjs(rotatedBytes);
        const expectedPageLabels = ['front-i', 'body-1'];
        if (JSON.stringify(rotatedCatalog.pageLabels) !== JSON.stringify(expectedPageLabels)) {
            throw new Error(`Packaged smoke page labels changed during rotation: ${JSON.stringify(rotatedCatalog.pageLabels)}`);
        }
        const expectedBookmarks = PACKAGED_SMOKE_BOOKMARKS.map((bookmark) => ({
            title: bookmark.title,
            pageIndex: bookmark.pageIndex,
            items: [],
        }));
        if (JSON.stringify(rotatedCatalog.bookmarks) !== JSON.stringify(expectedBookmarks)) {
            throw new Error(`Packaged smoke bookmarks changed during rotation: ${JSON.stringify(rotatedCatalog.bookmarks)}`);
        }
        if (sha256(await readFile(fixturePath)) !== originalHashBeforeRotation) {
            throw new Error('Packaged smoke rotation changed the original PDF before Save');
        }
        await assertNoPageOperationResidue(workingCopyPath);

        // Exercise a full qpdf --check validation via the packaged evb-qpdf.wasm worker.
        phaseTracker.setPhase('validate PDF with qpdf WASM');
        const qpdfValidation = await page.evaluate(
            async ({ pdfPath }) => {
                const api = (window as IE2EWindow).electronAPI;
                if (!api?.documentPdf?.validatePdfPath) {
                    throw new Error('electronAPI.documentPdf.validatePdfPath is unavailable');
                }
                return api.documentPdf.validatePdfPath(pdfPath);
            },
            { pdfPath: workingCopyPath },
        );
        if (!qpdfValidation.isValid || qpdfValidation.tool !== 'qpdf') {
            throw new Error(`Packaged smoke qpdf WASM validation failed: ${JSON.stringify(qpdfValidation)}`);
        }

        phaseTracker.setPhase('search Latin text');
        const searchResult = await page.evaluate(
            async ({ pdfPath }) => {
                const api = (window as IE2EWindow).electronAPI;
                if (!api?.search?.run) {
                    throw new Error('electronAPI.search.run is unavailable');
                }
                return api.search.run(pdfPath, 'searchable text');
            },
            { pdfPath: workingCopyPath },
        );
        if (
            searchResult.results.length < 1 ||
            !searchResult.results.some((entry) => entry.excerpt.match.toLowerCase() === 'searchable text')
        ) {
            throw new Error(`Packaged smoke search did not return the expected fixture match: ${JSON.stringify(searchResult.results)}`);
        }

        // Separate fixtures exercise embedded ToUnicode and predefined UniGB mapping without ToUnicode.
        for (const [label, searchPath, query] of [
            ['Hebrew', multiscriptFixturePath, PACKAGED_MULTISCRIPT_SMOKE_QUERY],
            ['UniGB', cjkFixturePath, NON_EMBEDDED_CJK_SEARCH_FIXTURE_QUERY],
        ] as const) {
            phaseTracker.setPhase(`open and search ${label} PDF`);
            await openPdfInApp(page, searchPath, STARTUP_TIMEOUT_MS);
            await waitForPdfLoaded(page, STARTUP_TIMEOUT_MS);
            await waitForViewerInteractive(page, STARTUP_TIMEOUT_MS);
            const searchWorkingCopyPath = await getActiveWorkspaceWorkingCopyPath(page);
            const fixtureMatches = await page.evaluate(
                async ({ pdfPath, query }) => {
                    const api = (window as IE2EWindow).electronAPI;
                    if (!api?.search?.run) {
                        throw new Error('electronAPI.search.run is unavailable');
                    }
                    return api.search.run(pdfPath, query);
                },
                { pdfPath: searchWorkingCopyPath, query },
            );
            if (!fixtureMatches.results.some((entry) => entry.pageNumber === 2 && entry.excerpt.match.replace(/\s+/gu, '') === query)) {
                throw new Error(`Packaged smoke ${label} search found no page-2 match: ${JSON.stringify(fixtureMatches.results)}`);
            }
        }

        phaseTracker.setPhase('export PDF page to PNG');
        const exportResult = await page.evaluate(
            async ({ pdfPath, pageNumber }) => {
                const api = (window as IE2EWindow).electronAPI;
                if (!api?.imageExport?.exportPdfToImages) {
                    throw new Error('electronAPI.imageExport.exportPdfToImages is unavailable');
                }
                return api.imageExport.exportPdfToImages(pdfPath, [pageNumber]);
            },
            {
                pdfPath: workingCopyPath,
                pageNumber: requirePageNumber(1),
            },
        );
        const exportedPath = exportResult.outputPaths?.[0];
        if (!exportResult.success || !exportedPath) {
            throw new Error(`Packaged smoke image export failed: ${JSON.stringify(exportResult)}`);
        }
        const exportedBytes = await readFile(exportedPath);
        const pngMagic = [0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a];
        if (exportedBytes.byteLength <= 100 || !pngMagic.every((byte, index) => exportedBytes[index] === byte)) {
            throw new Error(`Packaged smoke image export did not produce a valid PNG at ${exportedPath}`);
        }

        phaseTracker.setPhase('open DjVu fixture');
        await openDjvuInApp(page, djvuFixturePath, STARTUP_TIMEOUT_MS);
        const djvuToolbar = await getWorkspaceToolbarSnapshot(page);
        if (djvuToolbar?.totalPages !== 5) {
            throw new Error(`Packaged smoke DjVu viewing did not report 5 pages: ${JSON.stringify(djvuToolbar)}`);
        }

        phaseTracker.setPhase('open and OCR scanned PDF');
        await openPdfInApp(page, ocrFixturePath, STARTUP_TIMEOUT_MS);
        await waitForPdfLoaded(page, STARTUP_TIMEOUT_MS);
        await waitForViewerInteractive(page, STARTUP_TIMEOUT_MS);
        const ocrSourcePath = await getActiveWorkspaceWorkingCopyPath(page);
        const ocr = await runOcrSearchablePdf(page, ocrSourcePath, `packaged-core-${Date.now()}`, 'Harbor lantern signal');
        if (!ocr.success || !ocr.pdfPath) {
            throw new Error(`Packaged smoke OCR failed: ${ocr.errors.join('; ')}`);
        }
        await assertOcrPdfSemanticOutput(ocr.pdfPath, 'lantern');

        // Run scan-cleanup detection and preview against the 1-page scanned PDF
        // while it is active so the worker, UI surface, and preview rendering
        // run without paying the 3-page hybrid fixture raster cost.
        phaseTracker.setPhase('run scan-cleanup detection and preview');
        await clickVisibleToolbarButton(page, 'Scan cleanup');
        await page.waitForSelector('.scan-cleanup-surface', {
            timeout: OPERATION_TIMEOUT_MS,
            visible: true,
        });
        await page.waitForFunction(
            () =>
                document.querySelector('.scan-cleanup-surface')?.getAttribute('data-detection-status') === 'completed' &&
                [...document.querySelectorAll<HTMLImageElement>('.preview-pane img.preview-pixel')].some(
                    (img) => img.complete && img.naturalWidth > 0,
                ),
            { timeout: STARTUP_TIMEOUT_MS },
        );

        // Hybrid pages keep their painted folio and footnote. The OCR job first
        // probes that existing text through the pdf-text worker backed by the
        // packaged evb-pdf-page-ops.wasm module; any module or probe failure
        // surfaces as a completion message and would duplicate or drop the
        // painted text.
        phaseTracker.setPhase('open and OCR hybrid PDF');
        await openPdfInApp(page, hybridOcrFixturePath, STARTUP_TIMEOUT_MS);
        await waitForPdfLoaded(page, STARTUP_TIMEOUT_MS);
        await waitForViewerInteractive(page, STARTUP_TIMEOUT_MS);
        const hybridSourcePath = await getActiveWorkspaceWorkingCopyPath(page);
        const hybridOcr = await runOcrSearchablePdf(page, hybridSourcePath, `packaged-core-hybrid-${Date.now()}`, 'lantern', ['eng'], {
            pageNumbers: [1, 2, 3],
            options: { renderDpi: 200, supersessionPolicy: 'replace-all', replaceAllAcknowledged: true },
        });
        if (!hybridOcr.success || !hybridOcr.pdfPath) {
            throw new Error(`Packaged smoke hybrid OCR failed: ${hybridOcr.errors.join('; ')}`);
        }
        if (hybridOcr.errors.length > 0) {
            throw new Error(`Packaged smoke hybrid OCR reported warnings: ${hybridOcr.errors.join('; ')}`);
        }
        const hybridWords = await readHybridScannedFolioWordCounts(hybridOcr.pdfPath);
        if (Object.values(hybridWords.counts).some((count) => count !== 1)) {
            throw new Error(
                `Packaged smoke hybrid OCR did not keep painted text exactly once: ${JSON.stringify(hybridWords.counts)} ${JSON.stringify(hybridWords.pages)}`,
            );
        }

        // Give errors queued by the final renderer operation a chance to reach
        // CDP before deciding that the packaged journey passed.
        phaseTracker.setPhase('verify renderer and main logs');
        await delay(250);
        collectDeprecations('\n');
        assertNoPackagedRendererFailures([...rendererFailures, ...mainProcessDeprecations]);
        const appLogPath = path.join(owned.logDirectory, APP_LOG_FILE_NAME);
        const appLogContents = await readFile(appLogPath, 'utf8').catch(() => '');
        assertPackagedStartupReadyMarker(appLogContents, appLogPath);
        assertNoRetiredNativeToolRequests([appLogContents, mainProcessStderrChunks.join('')]);
        assertNoPackagedTextProbeFailures([appLogContents, mainProcessStderrChunks.join('')]);

        console.log(
            'Packaged core-PDF smoke passed: OCR, hybrid OCR, open, annotation save, metadata-preserving rotate, source isolation, ' +
                'search, multi-script search, image export, DjVu viewing, and scan-cleanup preview.',
        );
        for (const [role, operation] of Object.entries(PACKAGED_WORKER_ROLE_OPERATIONS)) {
            console.log(`  worker ${role}: ${operation ?? 'not exercised by this single-session smoke'}`);
        }
    } catch (error) {
        primaryError = phaseTracker.annotateError(error);
        try {
            await capturePackagedCorePdfFailureArtifacts(browser, primaryError);
        } catch (captureError) {
            recordCleanupError(captureError);
        }
    } finally {
        phaseTracker.setPhase('teardown');
        await quitAppGracefully(page, owned?.exited);
        let launchStopped = true;
        if (owned) {
            // A quit normally exits the app by itself. The owner stops anything left
            // and removes the launch copy and the records it wrote under ~/Library.
            if (typeof owned.child.pid === 'number') {
                await waitForProcessExit(owned.child.pid, 5_000);
            }
            try {
                await owned.stop();
            } catch (error) {
                launchStopped = false;
                recordCleanupError(error);
            }
        }
        await browser?.disconnect().catch(() => {});
        const directories = [workDirectory, fixtureDirectory, isolatedPathDirectory].filter((directory) => directory !== null);
        if (launchStopped) {
            for (const directory of directories) {
                try {
                    await rm(directory, {
                        force: true,
                        maxRetries: 10,
                        recursive: true,
                        retryDelay: 200,
                    });
                    await assertPathAbsent(directory, 'temporary smoke directory');
                } catch (error) {
                    console.warn(`Packaged smoke cleanup left temporary files at ${directory}:`, error);
                }
            }
        } else if (directories.length > 0) {
            console.error(`Packaged smoke launch did not stop; preserving ${directories.join(', ')}`);
        }
        process.off('SIGINT', stopOnSignal);
        process.off('SIGTERM', stopOnSignal);
    }

    const [firstCleanupError] = cleanupErrors;
    if (firstCleanupError && primaryError) {
        console.error('Packaged smoke cleanup failed after the primary failure:', firstCleanupError);
    }
    if (primaryError) {
        throw primaryError;
    }
    if (firstCleanupError) {
        throw firstCleanupError;
    }
}

const canonicalEntryPath = process.argv[1] === undefined ? null : await realpath(path.resolve(process.argv[1])).catch(() => null);
const canonicalModulePath = await realpath(fileURLToPath(import.meta.url));
const isDirectInvocation = canonicalEntryPath !== null && canonicalEntryPath === canonicalModulePath;

if (isDirectInvocation) {
    await run();
}
