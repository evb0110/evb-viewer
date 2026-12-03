import {createHash} from 'node:crypto';
import {access, copyFile, mkdtemp, readFile, readdir, realpath, rm} from 'node:fs/promises';
import {tmpdir} from 'node:os';
import path from 'node:path';
import {setTimeout as delay} from 'node:timers/promises';
import {fileURLToPath} from 'node:url';
import {PDFDocument} from 'pdf-lib';
import puppeteer from 'puppeteer-core';
import type {Page} from 'puppeteer-core';
import {APP_LOG_FILE_NAME} from '@contracts/logRecord';
import type {IPageOpsMetadataSnapshot} from '@contracts/electronApiPageOps';
import type {IPdfBookmarkEntry} from '@contracts/pdfBookmarkEntry';
import {requirePageIndex, requirePageNumber} from '@contracts/pageNumbers';
import {
    assertNoPackagedRendererFailures,
    assertNoRetiredNativeToolRequests,
    stripRetiredNativeToolEnv,
} from '@scripts/release/assertNoPackagedRendererFailures';
import {startOwnedPackagedProcess} from '@scripts/release/runPackagedAutomation';
import type {IOwnedPackagedProcess} from '@scripts/release/runPackagedAutomation';
import {waitForPackagedCdpEndpoint, waitForPackagedRendererPage} from '@scripts/release/waitForPackagedCdpEndpoint';
import {findFreePort, isProcessAlive} from '@scripts/electron-run/electronRunProcessTree';
import {capturePackagedCorePdfFailureArtifacts} from '@tests/e2e/electron/helpers/capturePackagedCorePdfFailureArtifacts';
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
    openPdfInApp,
    saveViaWindowHandle,
    waitForPdfLoaded,
    waitForViewerInteractive,
} from '@tests/e2e/electron/helpers/viewerCore';
import {createCanonicalTextBoxWithPointer} from '@tests/e2e/electron/helpers/viewerAnnotations';
import {installPageEvaluationShims} from '@tests/e2e/electron/helpers/pageRuntime';
import {getWorkspaceToolbarSnapshot} from '@tests/e2e/electron/helpers/workspaceExpose';
import {readPdfAnnotationSummary, readPdfCatalogWithPdfjs} from '@tests/e2e/electron/helpers/fixtures';
import type {IE2EWindow} from '@tests/e2e/electron/helpers/e2EWindow';

const STARTUP_TIMEOUT_MS = 75_000;
const OPERATION_TIMEOUT_MS = 45_000;
const SHUTDOWN_TIMEOUT_MS = 8_000;
type TConnectedBrowser = Awaited<ReturnType<typeof puppeteer.connect>>;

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
    bookmarks: PACKAGED_SMOKE_BOOKMARKS.map((bookmark) => ({...bookmark})),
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

async function quitAppGracefully(page: Page | null) {
    if (!page) {
        return;
    }
    // Browser.close reaches Electron as a person's Quit, which asks each window
    // with unsaved work for a close decision that this hidden session never
    // answers. The automation hook requests the coordinated quit instead.
    await Promise.race([
        page
            .evaluate(() => {
                const quit = (window as {__quitForAutomation?: () => Promise<void>}).__quitForAutomation;
                if (typeof quit !== 'function') {
                    throw new Error('Packaged smoke session does not expose quit automation');
                }
                return quit();
            })
            .catch(() => {}),
        delay(SHUTDOWN_TIMEOUT_MS),
    ]);
}

async function assertPathAbsent(pathToCheck: string, description: string): Promise<void> {
    try {
        await access(pathToCheck);
    } catch (error) {
        if ((error as NodeJS.ErrnoException).code === 'ENOENT') {
            return;
        }
        throw error;
    }

    throw new Error(`Packaged smoke cleanup left ${description} at ${pathToCheck}`);
}

async function run() {
    const executablePath = parseExecutablePath(process.argv.slice(2));
    // The owner claims each empty root and keeps the profile, logs and launch copy inside it.
    const workDirectory = await mkdtemp(path.join(tmpdir(), 'evb-packaged-core-smoke-'));
    const fixtureDirectory = await mkdtemp(path.join(tmpdir(), 'evb-packaged-core-fixtures-'));
    const isolatedPathDirectory = await mkdtemp(path.join(tmpdir(), 'evb-packaged-core-path-'));
    const fixturePath = path.join(fixtureDirectory, 'packaged-core-smoke.pdf');
    const ocrFixturePath = path.join(fixtureDirectory, 'packaged-core-ocr-smoke.pdf');
    const exportedImagePath = path.join(fixtureDirectory, 'packaged-core-export.png');
    const cdpPort = await findFreePort();
    await copyFile(PACKAGED_SMOKE_FIXTURE, fixturePath);
    await copyFile(PACKAGED_OCR_SMOKE_FIXTURE, ocrFixturePath);

    // The owned launch is detached from this terminal, so an interrupt has to stop it here.
    const starting = startOwnedPackagedProcess({
        executablePath,
        workDirectory,
        args: ['--no-sandbox', '--disable-setuid-sandbox', `--remote-debugging-port=${cdpPort}`],
        sessionName: 'packaged-core-pdf-smoke',
        env: {
            ...stripRetiredNativeToolEnv(process.env, {shadowDirRoot: isolatedPathDirectory}),
            ELECTRON_FILE_LOG_LEVEL: 'debug',
            EVB_E2E_SAVE_DIALOG_PATH: exportedImagePath,
            EVB_ENABLE_RENDERER_FILE_OPEN_HELPER: '1',
        },
        stdio: ['ignore', 'pipe', 'pipe'],
    });
    const stopOnSignal = (signal: NodeJS.Signals) => {
        void starting
            .then((owned) => owned.stop())
            .catch((error) => console.error(error))
            .finally(() => process.exit(signal === 'SIGINT' ? 130 : 143));
    };
    process.on('SIGINT', stopOnSignal);
    process.on('SIGTERM', stopOnSignal);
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

    let owned: IOwnedPackagedProcess | null = null;
    let browser: TConnectedBrowser | null = null;
    let page: Page | null = null;
    let primaryError: Error | null = null;
    const cleanupErrors: Error[] = [];
    const recordCleanupError = (error: unknown): void => {
        cleanupErrors.push(error instanceof Error ? error : new Error(String(error)));
    };
    try {
        owned = await starting;
        const {child} = owned;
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

        await installPageEvaluationShims(page);
        await openPdfInApp(page, fixturePath, STARTUP_TIMEOUT_MS);
        await waitForPdfLoaded(page, STARTUP_TIMEOUT_MS);
        await waitForViewerInteractive(page, STARTUP_TIMEOUT_MS);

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

        const workingCopyPath = await getActiveWorkspaceWorkingCopyPath(page);
        const rotateResult = await rotatePages(page, workingCopyPath, [1], 2, 90, PACKAGED_SMOKE_METADATA);
        if (!rotateResult.success) {
            throw new Error('Packaged smoke page rotation failed');
        }
        const rotatedBytes = await readDocumentBytes(page, workingCopyPath);
        const rotatedDocument = await PDFDocument.load(rotatedBytes, {updateMetadata: false});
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
        const qpdfValidation = await page.evaluate(
            async ({pdfPath}) => {
                const api = (window as IE2EWindow).electronAPI;
                if (!api?.documentPdf?.validatePdfPath) {
                    throw new Error('electronAPI.documentPdf.validatePdfPath is unavailable');
                }
                return api.documentPdf.validatePdfPath(pdfPath);
            },
            {pdfPath: workingCopyPath},
        );
        if (!qpdfValidation.isValid || qpdfValidation.tool !== 'qpdf') {
            throw new Error(`Packaged smoke qpdf WASM validation failed: ${JSON.stringify(qpdfValidation)}`);
        }

        const searchResult = await page.evaluate(
            async ({pdfPath}) => {
                const api = (window as IE2EWindow).electronAPI;
                if (!api?.search?.run) {
                    throw new Error('electronAPI.search.run is unavailable');
                }
                return api.search.run(pdfPath, 'searchable text');
            },
            {pdfPath: workingCopyPath},
        );
        if (
            searchResult.results.length < 1 ||
            !searchResult.results.some((entry) => entry.excerpt.match.toLowerCase() === 'searchable text')
        ) {
            throw new Error(`Packaged smoke search did not return the expected fixture match: ${JSON.stringify(searchResult.results)}`);
        }

        const exportResult = await page.evaluate(
            async ({pdfPath, pageNumber}) => {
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

        await openPdfInApp(page, ocrFixturePath, STARTUP_TIMEOUT_MS);
        await waitForPdfLoaded(page, STARTUP_TIMEOUT_MS);
        await waitForViewerInteractive(page, STARTUP_TIMEOUT_MS);
        const ocrSourcePath = await getActiveWorkspaceWorkingCopyPath(page);
        const ocr = await runOcrSearchablePdf(page, ocrSourcePath, `packaged-core-${Date.now()}`, 'Harbor lantern signal');
        if (!ocr.success || !ocr.pdfPath) {
            throw new Error(`Packaged smoke OCR failed: ${ocr.errors.join('; ')}`);
        }
        await assertOcrPdfSemanticOutput(ocr.pdfPath, 'lantern');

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
            {timeout: STARTUP_TIMEOUT_MS},
        );

        // Give errors queued by the final renderer operation a chance to reach
        // CDP before deciding that the packaged journey passed.
        await delay(250);
        collectDeprecations('\n');
        assertNoPackagedRendererFailures([...rendererFailures, ...mainProcessDeprecations]);
        const appLogContents = await readFile(path.join(owned.logDirectory, APP_LOG_FILE_NAME), 'utf8').catch(() => '');
        assertNoRetiredNativeToolRequests([appLogContents, mainProcessStderrChunks.join('')]);

        console.log(
            'Packaged core-PDF smoke passed: OCR, open, annotation save, metadata-preserving rotate, source isolation, search, image export, and scan-cleanup preview.',
        );
    } catch (error) {
        primaryError = error instanceof Error ? error : new Error(String(error));
        try {
            await capturePackagedCorePdfFailureArtifacts(browser, error);
        } catch (captureError) {
            recordCleanupError(captureError);
        }
    } finally {
        await quitAppGracefully(page);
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
        process.off('SIGINT', stopOnSignal);
        process.off('SIGTERM', stopOnSignal);
        if (launchStopped) {
            for (const directory of [workDirectory, fixtureDirectory, isolatedPathDirectory]) {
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
        } else {
            console.error(
                `Packaged smoke launch did not stop; preserving ${workDirectory}, ${fixtureDirectory}, and ${isolatedPathDirectory}`,
            );
        }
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
