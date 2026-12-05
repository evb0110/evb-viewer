import {existsSync, readdirSync} from 'node:fs';
import {copyFile, mkdir, readdir, readFile, rm, stat, writeFile} from 'node:fs/promises';
import {basename, dirname, join} from 'node:path';
import {pathToFileURL} from 'node:url';
import {app, BrowserWindow, type Session} from 'electron';
import {PDF_RASTER_HOST_ORIGIN} from '@electron/pdf/pdfRasterHost';
import {initializeHostResourceProfile} from '@electron/resources/hostResourceProfile';
import {configureMainJobBroker, mainJobBroker} from '@electron/resources/jobBroker';
import {countWorkingJobLeases} from '@tests/helpers/countWorkingJobLeases';
import {getAppTempDir} from '@electron/utils/appTempDir';
import {createRasterPrintHtmlPath} from '@electron/utils/printHandoff';
import {isRecordedProcessRunning, OWN_PROFILE, readProcessStartTime} from '@electron/utils/processIdentity';

interface IPrintCaseInput {
    id: string;
    title: string;
    inputPath: string;
    candidatePrintedPdfPath: string;
    candidateJpegsDir: string;
}

interface IHarnessInput {
    outputDir: string;
    cases: IPrintCaseInput[];
    cancelCase: {
        title: string;
        inputPath: string;
    };
}

interface IRecordedRasterWindow {
    pid: number;
    startTime: string | null;
}

interface IRunStats {
    htmlCreated: boolean;
    printedPdfExists: boolean;
    printedPdfSize: number | null;
    jpegFiles: string[];
    totalJpegBytes: number;
    leftoverPpmCount: number;
    observedRasterDownloads: number;
    maxPriorPpmBetweenPages: number;
    durationMs: number;
    rasterWindowsCreated: number;
    pdftoppmInvocations: number;
    exclusiveFromSiblingViewer: boolean;
    allRasterRenderersExited: boolean;
    brokerActiveAfter: number;
}

function findExportWorkDirAncestor(filePath: string) {
    let current = dirname(filePath);
    for (let depth = 0; depth < 6; depth += 1) {
        if (basename(current).startsWith('pdfExport-')) {
            return current;
        }
        const parent = dirname(current);
        if (parent === current) {
            break;
        }
        current = parent;
    }
    return dirname(dirname(filePath));
}

function countPnmFilesRecursiveSync(dir: string, excludePath?: string): number {
    let count = 0;
    let entries;
    try {
        entries = readdirSync(dir, {withFileTypes: true});
    } catch {
        return 0;
    }
    for (const entry of entries) {
        const fullPath = join(dir, entry.name);
        if (entry.isDirectory()) {
            count += countPnmFilesRecursiveSync(fullPath, excludePath);
        } else if (fullPath !== excludePath && (entry.name.endsWith('.ppm') || entry.name.endsWith('.pgm'))) {
            count += 1;
        }
    }
    return count;
}

async function countPnmFilesRecursive(dir: string): Promise<number> {
    let count = 0;
    let entries;
    try {
        entries = await readdir(dir, {withFileTypes: true});
    } catch {
        return 0;
    }
    for (const entry of entries) {
        const fullPath = join(dir, entry.name);
        if (entry.isDirectory()) {
            count += await countPnmFilesRecursive(fullPath);
        } else if (entry.name.endsWith('.ppm') || entry.name.endsWith('.pgm')) {
            count += 1;
        }
    }
    return count;
}

declare global {
    var __evbPrintHarnessOnNativeToolCommand:
        | ((command: string, args: string[], options?: {commandLabel?: string}) => void)
        | undefined;
}

if (process.platform === 'darwin') {
    app.setActivationPolicy?.('accessory');
}

app.on('window-all-closed', () => {
    // Hidden Electron harness stays alive across window teardowns.
});

async function printHtmlFileToPdf(htmlPath: string, outputPdfPath: string) {
    const win = new BrowserWindow({
        show: false,
        focusable: false,
        width: 1280,
        height: 1600,
        paintWhenInitiallyHidden: true,
        backgroundColor: '#ffffff',
        webPreferences: {
            sandbox: true,
            contextIsolation: true,
            nodeIntegration: false,
            backgroundThrottling: false,
        },
    });
    try {
        await win.loadURL(pathToFileURL(htmlPath).toString());
        await win.webContents.executeJavaScript(
            `Promise.all(Array.from(document.images).map((img) => img.complete && img.naturalWidth > 0 ? Promise.resolve(true) : img.decode().then(() => true)))`,
            true,
        );
        const pdfData = await win.webContents.printToPDF({
            printBackground: true,
            preferCSSPageSize: true,
        });
        await writeFile(outputPdfPath, pdfData);
    } finally {
        if (!win.isDestroyed()) {
            win.destroy();
        }
    }
}

async function runHarness() {
    await app.whenReady();

    configureMainJobBroker(
        initializeHostResourceProfile({
            app: {getGPUFeatureStatus: () => ({})} as never,
            performanceMode: 'auto',
        }),
    );

    const inputPath = process.env.EVB_W05_PRINT_HARNESS_INPUT;
    const outputPath = process.env.EVB_W05_PRINT_HARNESS_OUTPUT;
    if (!inputPath || !outputPath) {
        throw new Error('Missing EVB_W05_PRINT_HARNESS_INPUT or EVB_W05_PRINT_HARNESS_OUTPUT');
    }
    const input = JSON.parse(await readFile(inputPath, 'utf8')) as IHarnessInput;
    await mkdir(input.outputDir, {recursive: true});

    // Keep an unrelated hidden sibling "viewer" window open on defaultSession throughout
    // to prove the print raster renderer NEVER shares a renderer OS PID with the viewer.
    const siblingWindow = new BrowserWindow({
        show: false,
        focusable: false,
        webPreferences: {sandbox: true, contextIsolation: true, nodeIntegration: false},
    });
    await siblingWindow.loadURL('data:text/html,<!doctype html><title>sibling-viewer</title>');
    const siblingPid = siblingWindow.webContents.getOSProcessId();

    const activeCaseWindows: IRecordedRasterWindow[] = [];
    const observedDownloadSessions = new WeakSet<Session>();
    let activeCasePdftoppmInvocations = 0;
    let activeCaseObservedDownloads = 0;
    let activeCaseMaxPriorPpmBetweenPages = 0;
    globalThis.__evbPrintHarnessOnNativeToolCommand = (command, _args, options) => {
        const binaryName = basename(command)
            .toLowerCase()
            .replace(/\.exe$/u, '');
        if (binaryName === 'pdftoppm' || options?.commandLabel === 'pdftoppm(print-raster)') {
            activeCasePdftoppmInvocations += 1;
        }
    };
    const onWindowCreated = (_event: Electron.Event, win: BrowserWindow) => {
        win.webContents.on('did-finish-load', () => {
            try {
                if (win.isDestroyed()) {
                    return;
                }
                const url = win.webContents.getURL();
                if (!url.startsWith(`${PDF_RASTER_HOST_ORIGIN}/`)) {
                    return;
                }
                const pid = win.webContents.getOSProcessId();
                const entry: IRecordedRasterWindow = {pid, startTime: null};
                activeCaseWindows.push(entry);
                void readProcessStartTime(pid)
                    .then((startTime) => {
                        entry.startTime = startTime;
                    })
                    .catch(() => undefined);

                const rasterSession = win.webContents.session;
                if (!observedDownloadSessions.has(rasterSession)) {
                    observedDownloadSessions.add(rasterSession);
                    rasterSession.on('will-download', (_dlEvent, item) => {
                        activeCaseObservedDownloads += 1;
                        const savePath = item.getSavePath();
                        if (savePath) {
                            const scanRoot = findExportWorkDirAncestor(savePath);
                            const priorPpmCount = countPnmFilesRecursiveSync(scanRoot, savePath);
                            activeCaseMaxPriorPpmBetweenPages = Math.max(activeCaseMaxPriorPpmBetweenPages, priorPpmCount);
                        }
                    });
                }
            } catch {
                // Window may already be destroyed.
            }
        });
    };
    app.on('browser-window-created', onWindowCreated);

    const runSinglePrintFallback = async (spec: {
        title: string;
        inputPath: string;
        printedPdfPath: string;
        jpegsDir: string;
    }): Promise<IRunStats> => {
        activeCaseWindows.length = 0;
        activeCasePdftoppmInvocations = 0;
        activeCaseObservedDownloads = 0;
        activeCaseMaxPriorPpmBetweenPages = 0;
        const startedAt = performance.now();
        let surface: Awaited<ReturnType<typeof createRasterPrintHtmlPath>> = null;
        try {
            surface = await createRasterPrintHtmlPath(spec.inputPath, spec.title);
            const durationMs = Math.round(performance.now() - startedAt);
            const jpegFiles: string[] = [];
            let totalJpegBytes = 0;
            let leftoverPpmCount = 0;

            if (surface !== null) {
                await mkdir(spec.jpegsDir, {recursive: true});
                leftoverPpmCount = await countPnmFilesRecursive(surface.workDir);
                const entries = (await readdir(surface.workDir)).sort();
                for (const name of entries) {
                    if (/\.(?:jpe?g)$/iu.test(name)) {
                        const srcPath = join(surface.workDir, name);
                        const dstPath = join(spec.jpegsDir, name);
                        await copyFile(srcPath, dstPath);
                        totalJpegBytes += (await stat(srcPath)).size;
                        jpegFiles.push(name);
                    }
                }
                await printHtmlFileToPdf(surface.htmlPath, spec.printedPdfPath);
            }

            let allExited = true;
            let exclusive = true;
            for (const entry of activeCaseWindows) {
                if (entry.pid === siblingPid) {
                    exclusive = false;
                }
                if (await isRecordedProcessRunning(entry.pid, entry.startTime, OWN_PROFILE)) {
                    allExited = false;
                }
            }

            const printedPdfExists = existsSync(spec.printedPdfPath);
            const printedPdfSize = printedPdfExists ? (await stat(spec.printedPdfPath)).size : null;

            return {
                htmlCreated: surface !== null,
                printedPdfExists,
                printedPdfSize,
                jpegFiles,
                totalJpegBytes,
                leftoverPpmCount,
                observedRasterDownloads: activeCaseObservedDownloads,
                maxPriorPpmBetweenPages: activeCaseMaxPriorPpmBetweenPages,
                durationMs,
                rasterWindowsCreated: activeCaseWindows.length,
                pdftoppmInvocations: activeCasePdftoppmInvocations,
                exclusiveFromSiblingViewer: exclusive,
                allRasterRenderersExited: allExited,
                brokerActiveAfter: countWorkingJobLeases(mainJobBroker.getSnapshot()),
            };
        } finally {
            if (surface !== null) {
                await rm(surface.workDir, {recursive: true, force: true}).catch(() => undefined);
            }
        }
    };

    try {
        const caseResults: Array<{
            id: string;
            candidate: IRunStats;
        }> = [];

        for (const item of input.cases) {
            const candidate = await runSinglePrintFallback({
                title: item.title,
                inputPath: item.inputPath,
                printedPdfPath: item.candidatePrintedPdfPath,
                jpegsDir: item.candidateJpegsDir,
            });
            caseResults.push({
                id: item.id,
                candidate,
            });
        }

        // Cancellation & K1 exit proof triggered deterministically on observed active page download!
        const tempDirBeforeCancel = await readdir(getAppTempDir()).catch(() => [] as string[]);
        const exportDirsBefore = new Set(tempDirBeforeCancel.filter((name) => name.startsWith('pdfExport-')));

        activeCaseWindows.length = 0;
        activeCasePdftoppmInvocations = 0;
        activeCaseObservedDownloads = 0;
        activeCaseMaxPriorPpmBetweenPages = 0;
        const cancelController = new AbortController();
        const cancelAttachedSessions = new WeakSet<Session>();
        let cancelTriggered = false;
        let cancelTriggerEvent: string | null = null;
        let cancelObservedDownloads = 0;
        let cancelRejectedName: string | null = null;
        const cancelTriggerListener = (_event: Electron.Event, win: BrowserWindow) => {
            win.webContents.on('did-finish-load', () => {
                try {
                    if (win.isDestroyed() || !win.webContents.getURL().startsWith(`${PDF_RASTER_HOST_ORIGIN}/`)) {
                        return;
                    }
                    const rasterSession = win.webContents.session;
                    if (cancelAttachedSessions.has(rasterSession)) {
                        return;
                    }
                    cancelAttachedSessions.add(rasterSession);
                    rasterSession.on('will-download', () => {
                        cancelObservedDownloads += 1;
                        if (!cancelTriggered) {
                            cancelTriggered = true;
                            cancelTriggerEvent = 'will-download';
                            cancelController.abort(new DOMException('User canceled print raster mid-download', 'AbortError'));
                        }
                    });
                } catch {
                    // Window may already be destroyed.
                }
            });
        };
        app.on('browser-window-created', cancelTriggerListener);
        try {
            await createRasterPrintHtmlPath(input.cancelCase.inputPath, input.cancelCase.title, cancelController.signal);
        } catch (error) {
            cancelRejectedName = error instanceof Error ? error.name : String(error);
        } finally {
            app.off('browser-window-created', cancelTriggerListener);
        }

        let cancelAllExited = true;
        for (const entry of activeCaseWindows) {
            if (await isRecordedProcessRunning(entry.pid, entry.startTime, OWN_PROFILE)) {
                cancelAllExited = false;
            }
        }
        const tempDirAfterCancel = await readdir(getAppTempDir()).catch(() => [] as string[]);
        const leakedWorkDirs = tempDirAfterCancel.filter((name) => name.startsWith('pdfExport-') && !exportDirsBefore.has(name));

        const cancelResult = {
            cancelTriggered,
            cancelTriggerEvent,
            cancelObservedDownloads,
            rejectedName: cancelRejectedName,
            rasterWindowsCreated: activeCaseWindows.length,
            pdftoppmInvocations: activeCasePdftoppmInvocations,
            allRasterRenderersExited: cancelAllExited,
            brokerActiveAfter: countWorkingJobLeases(mainJobBroker.getSnapshot()),
            leakedWorkDirCount: leakedWorkDirs.length,
        };

        await writeFile(
            outputPath,
            JSON.stringify(
                {
                    ok: true,
                    siblingPid,
                    cases: caseResults,
                    cancelResult,
                    finalBrokerActive: countWorkingJobLeases(mainJobBroker.getSnapshot()),
                },
                null,
                2,
            ),
            'utf8',
        );
    } finally {
        globalThis.__evbPrintHarnessOnNativeToolCommand = undefined;
        app.off('browser-window-created', onWindowCreated);
        if (!siblingWindow.isDestroyed()) {
            siblingWindow.destroy();
        }
    }
    app.exit(0);
}

runHarness().catch((error) => {
    console.error('[printRasterFallbackHarness] FATAL:', error);
    app.exit(1);
});
