import { existsSync } from 'node:fs';
import { copyFile, mkdir, readdir, readFile, rm, stat, writeFile } from 'node:fs/promises';
import { basename, join } from 'node:path';
import { pathToFileURL } from 'node:url';
import { app, BrowserWindow } from 'electron';
import { shutdownDesktopEngine } from '@electron/engine';
import { initializeHostResourceProfile } from '@electron/resources/hostResourceProfile';
import { configureMainJobBroker, mainJobBroker } from '@electron/resources/jobBroker';
import { getAppTempDir } from '@electron/utils/appTempDir';
import { createRasterPrintHtmlPath } from '@electron/utils/printHandoff';
import { isRecordedProcessRunning, OWN_PROFILE, readProcessStartTime } from '@electron/utils/processIdentity';
import { countWorkingJobLeases } from '@tests/helpers/countWorkingJobLeases';

const POPPLER_BINARIES = new Set(['pdftoppm', 'pdfinfo', 'pdftotext', 'pdfimages']);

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

interface IRecordedEngine {
    pid: number;
    startTime: string | null;
    startTimeReady: Promise<void>;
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

async function countLeftoverStageFilesRecursive(dir: string): Promise<number> {
    let count = 0;
    let entries;
    try {
        entries = await readdir(dir, { withFileTypes: true });
    } catch {
        return 0;
    }
    for (const entry of entries) {
        const fullPath = join(dir, entry.name);
        if (entry.isDirectory()) {
            count += await countLeftoverStageFilesRecursive(fullPath);
        } else if (entry.name.endsWith('.ppm') || entry.name.endsWith('.pgm') || entry.name.endsWith('.bin')) {
            count += 1;
        }
    }
    return count;
}

async function listTrackedScratchDirs(): Promise<string[]> {
    const entries = await readdir(getAppTempDir()).catch(() => [] as string[]);
    return entries.filter((name) => name.startsWith('pdfExport-') || name.startsWith('engine-'));
}

declare global {
    var __evbObservePrintChild: ((command: string, pid?: number) => void) | undefined;
    var __evbPrintHarnessOnProgress: ((completed: number, total: number) => void) | undefined;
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
            app: { getGPUFeatureStatus: () => ({}) } as never,
            performanceMode: 'auto',
        }),
    );

    const inputPath = process.env.EVB_W05_PRINT_HARNESS_INPUT;
    const outputPath = process.env.EVB_W05_PRINT_HARNESS_OUTPUT;
    if (!inputPath || !outputPath) {
        throw new Error('Missing EVB_W05_PRINT_HARNESS_INPUT or EVB_W05_PRINT_HARNESS_OUTPUT');
    }
    const input = JSON.parse(await readFile(inputPath, 'utf8')) as IHarnessInput;
    await mkdir(input.outputDir, { recursive: true });

    // Keep an unrelated hidden sibling "viewer" window open on defaultSession throughout
    // to prove the native evb-engine child NEVER shares an OS PID with the viewer
    // and opens zero extra BrowserWindows during print rasterization.
    const siblingWindow = new BrowserWindow({
        show: false,
        focusable: false,
        webPreferences: { sandbox: true, contextIsolation: true, nodeIntegration: false },
    });
    await siblingWindow.loadURL('data:text/html,<!doctype html><title>sibling-viewer</title>');
    const siblingPid = siblingWindow.webContents.getOSProcessId();

    const activeEngines: IRecordedEngine[] = [];
    let activeCasePdftoppmInvocations = 0;
    let activeCasePopplerInvocations = 0;
    let activeCaseWindowsCreated = 0;
    let observingRasterWindows = false;
    let activeCaseProgressEvents: IProgressEvent[] = [];
    let cancelProgressObserver: ((completed: number, total: number) => void) | null = null;

    globalThis.__evbObservePrintChild = (command, pid) => {
        const binaryName = basename(command)
            .toLowerCase()
            .replace(/\.exe$/u, '');
        if (binaryName === 'pdftoppm') {
            activeCasePdftoppmInvocations += 1;
        }
        if (POPPLER_BINARIES.has(binaryName)) {
            activeCasePopplerInvocations += 1;
        }
        if (binaryName === 'evb-engine' && pid) {
            const entry: IRecordedEngine = {
                pid,
                startTime: null,
                startTimeReady: Promise.resolve(),
            };
            entry.startTimeReady = readProcessStartTime(pid)
                .then((startTime) => {
                    entry.startTime = startTime;
                })
                .catch(() => undefined);
            activeEngines.push(entry);
        }
    };

    globalThis.__evbPrintHarnessOnProgress = (completed, total) => {
        activeCaseProgressEvents.push({ completed, total });
        cancelProgressObserver?.(completed, total);
    };

    const onWindowCreated = () => {
        if (observingRasterWindows) {
            activeCaseWindowsCreated += 1;
        }
    };
    app.on('browser-window-created', onWindowCreated);

    const inspectEnginesAfterRun = async () => {
        await Promise.all(activeEngines.map((entry) => entry.startTimeReady));
        let allExited = true;
        let exclusive = true;
        for (const entry of activeEngines) {
            if (entry.pid === siblingPid) {
                exclusive = false;
            }
            if (await isRecordedProcessRunning(entry.pid, entry.startTime, OWN_PROFILE)) {
                allExited = false;
            }
        }
        return { allExited, exclusive };
    };

    const runSinglePrintFallback = async (spec: {
        title: string;
        inputPath: string;
        printedPdfPath: string;
        jpegsDir: string;
    }): Promise<IRunStats> => {
        activeEngines.length = 0;
        activeCasePdftoppmInvocations = 0;
        activeCasePopplerInvocations = 0;
        activeCaseWindowsCreated = 0;
        activeCaseProgressEvents = [];
        const scratchBefore = new Set(await listTrackedScratchDirs());
        const startedAt = performance.now();
        let surface: Awaited<ReturnType<typeof createRasterPrintHtmlPath>> = null;
        try {
            observingRasterWindows = true;
            try {
                surface = await createRasterPrintHtmlPath(spec.inputPath, spec.title);
            } finally {
                observingRasterWindows = false;
            }
            const durationMs = Math.round(performance.now() - startedAt);
            const jpegFiles: string[] = [];
            let totalJpegBytes = 0;
            let leftoverStageFiles = 0;

            const expectedWorkDirName = surface ? basename(surface.workDir) : null;
            const scratchAfter = await listTrackedScratchDirs();
            const leakedScratchDirCount = scratchAfter.filter(
                (name) => !scratchBefore.has(name) && name !== expectedWorkDirName,
            ).length;

            if (surface !== null) {
                await mkdir(spec.jpegsDir, { recursive: true });
                leftoverStageFiles = await countLeftoverStageFilesRecursive(surface.workDir);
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

            const { allExited, exclusive } = await inspectEnginesAfterRun();
            const printedPdfExists = existsSync(spec.printedPdfPath);
            const printedPdfSize = printedPdfExists ? (await stat(spec.printedPdfPath)).size : null;

            return {
                htmlCreated: surface !== null,
                printedPdfExists,
                printedPdfSize,
                jpegFiles,
                totalJpegBytes,
                leftoverStageFiles,
                leakedScratchDirCount,
                progressEvents: [...activeCaseProgressEvents],
                durationMs,
                enginesStarted: activeEngines.length,
                rasterWindowsCreated: activeCaseWindowsCreated,
                pdftoppmInvocations: activeCasePdftoppmInvocations,
                popplerInvocations: activeCasePopplerInvocations,
                exclusiveFromSiblingViewer: exclusive,
                allEnginesExited: allExited,
                brokerActiveAfter: countWorkingJobLeases(mainJobBroker.getSnapshot()),
            };
        } finally {
            if (surface !== null) {
                await rm(surface.workDir, { recursive: true, force: true }).catch(() => undefined);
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

        // Cancellation & OS child exit proof triggered deterministically via evb-engine onProgress.
        const scratchBeforeCancel = new Set(await listTrackedScratchDirs());

        activeEngines.length = 0;
        activeCasePdftoppmInvocations = 0;
        activeCasePopplerInvocations = 0;
        activeCaseWindowsCreated = 0;
        activeCaseProgressEvents = [];
        const cancelController = new AbortController();
        let cancelTriggered = false;
        let cancelTriggerEvent: string | null = null;
        let cancelObservedCompleted = 0;
        let cancelObservedTotal = 0;
        let cancelRejectedName: string | null = null;
        cancelProgressObserver = (completed, total) => {
            cancelObservedCompleted = Math.max(cancelObservedCompleted, completed);
            cancelObservedTotal = Math.max(cancelObservedTotal, total);
            if (completed > 0 && !cancelTriggered) {
                cancelTriggered = true;
                cancelTriggerEvent = 'onProgress';
                cancelController.abort(new DOMException('User canceled print raster mid-stream', 'AbortError'));
            }
        };
        observingRasterWindows = true;
        try {
            await createRasterPrintHtmlPath(input.cancelCase.inputPath, input.cancelCase.title, cancelController.signal);
        } catch (error) {
            cancelRejectedName = error instanceof Error ? error.name : String(error);
        } finally {
            observingRasterWindows = false;
            cancelProgressObserver = null;
        }

        const { allExited: cancelAllExited, exclusive: cancelExclusive } = await inspectEnginesAfterRun();
        const scratchAfterCancel = await listTrackedScratchDirs();
        const leakedWorkDirs = scratchAfterCancel.filter((name) => !scratchBeforeCancel.has(name));

        const cancelResult = {
            cancelTriggered,
            cancelTriggerEvent,
            cancelObservedCompleted,
            cancelObservedTotal,
            rejectedName: cancelRejectedName,
            enginesStarted: activeEngines.length,
            rasterWindowsCreated: activeCaseWindowsCreated,
            pdftoppmInvocations: activeCasePdftoppmInvocations,
            popplerInvocations: activeCasePopplerInvocations,
            exclusiveFromSiblingViewer: cancelExclusive,
            allEnginesExited: cancelAllExited,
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
        globalThis.__evbObservePrintChild = undefined;
        globalThis.__evbPrintHarnessOnProgress = undefined;
        app.off('browser-window-created', onWindowCreated);
        await shutdownDesktopEngine().catch(() => undefined);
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
