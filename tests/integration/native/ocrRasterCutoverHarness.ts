import { existsSync } from 'node:fs';
import { copyFile, mkdir, readdir, readFile, rm, stat, writeFile } from 'node:fs/promises';
import { basename, join } from 'node:path';
import { app, BrowserWindow, MessageChannelMain } from 'electron';
import { requireDocumentRef } from '@contracts/documentRef';
import { parseDocumentRevisionToken } from '@contracts/documentRevision';
import type { IOcrSearchablePdfOptions } from '@contracts/electronApiOcr';
import { requirePageNumber } from '@contracts/pageNumbers';
import { requireEpochMs } from '@contracts/timestamps';
import { WORKER_BUNDLES_BY_ID } from '@electron-worker-bundles/electronWorkerBundles.js';
import { createOcrEngineHost } from '@electron/features/ocr/main/ocrEngineHostClient';
import { createOcrEnginePool } from '@electron/features/ocr/main/ocrEnginePool';
import { getOcrRuntimePolicy } from '@electron/features/ocr/main/ocrRuntimePolicy';
import { runOcrJob } from '@electron/features/ocr/pipeline/runOcrJob';
import type { IOcrPipelinePaths } from '@electron/features/ocr/pipeline/types';
import { resolveNativePageOpsPath } from '@electron/features/page-ops/public/nativePageOpsPath';
import { openPdfRasterJob, PDF_RASTER_HOST_ORIGIN, PdfRasterHostError } from '@electron/pdf/pdfRasterHost';
import { initializeHostResourceProfile } from '@electron/resources/hostResourceProfile';
import { configureMainJobBroker, mainJobBroker } from '@electron/resources/jobBroker';
import { isRecordedProcessRunning, OWN_PROFILE, readProcessStartTime } from '@electron/utils/processIdentity';

/** At an OCR job boundary, parked PageOps and qpdf lanes own only standalone memory charges. */
function countWorkingBrokerLeases(snapshot = mainJobBroker.getSnapshot()): number {
    if (snapshot.parked.attachedBytes !== 0) {
        throw new Error('A WASM worker is still attached to an active broker lease');
    }
    return snapshot.active - snapshot.parked.tokens;
}

interface IOcrCaseInput {
    id: string;
    inputPath: string;
    outputPath: string;
    resumedOutputPath?: string;
    sharedTempDir?: string;
    pages: Array<{ pageNumber: number; languages: string[] }>;
    options: IOcrSearchablePdfOptions;
}

interface IHarnessInput {
    repoRoot: string;
    outputDir: string;
    tessdataPath: string;
    cases: IOcrCaseInput[];
    cancelCase?: Pick<IOcrCaseInput, 'inputPath' | 'pages' | 'options'>;
    unprovenCase?: Pick<IOcrCaseInput, 'inputPath' | 'pages' | 'options'>;
}

interface IRecordedRasterWindow {
    pid: number;
    startTime: string | null;
}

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
    brokerWorkingLeasesAfter: number;
    brokerNativeProcessesAfter: number;
    peakMainRssKb: number;
}

declare global {
    var __evbOcrHarnessOnNativeToolCommand:
        | ((command: string, args: string[], options?: { commandLabel?: string }) => void)
        | undefined;
    var __evbOcrHarnessOnHostRenderPageStart: ((request: { page: number }) => void) | undefined;
    var __evbOcrHarnessOnHostRenderPageComplete: ((request: { page: number }) => void) | undefined;
    var __evbOcrHarnessOnHostRenderPageEnd: ((request: { page: number }) => void) | undefined;
}

if (process.platform === 'darwin') {
    app.setActivationPolicy?.('accessory');
}

app.on('window-all-closed', () => {
    // Hidden Electron harness stays alive across window teardowns.
});

async function countRasterHostScratchDirs(dir: string): Promise<number> {
    const entries = await readdir(dir).catch(() => []);
    return entries.filter((name) => name.startsWith('pdf-raster-host-') || name.startsWith('ocr-rust-raster-')).length;
}

async function runHarness() {
    await app.whenReady();

    configureMainJobBroker(
        initializeHostResourceProfile({
            app: { getGPUFeatureStatus: () => ({}) } as never,
            performanceMode: 'auto',
        }),
    );

    const inputPath = process.env.EVB_W05_OCR_HARNESS_INPUT;
    const outputPath = process.env.EVB_W05_OCR_HARNESS_OUTPUT;
    if (!inputPath || !outputPath) {
        throw new Error('Missing EVB_W05_OCR_HARNESS_INPUT or EVB_W05_OCR_HARNESS_OUTPUT');
    }
    const input = JSON.parse(await readFile(inputPath, 'utf8')) as IHarnessInput;
    await mkdir(input.outputDir, { recursive: true });

    const pdfPageOpsBinary = resolveNativePageOpsPath();
    if (!pdfPageOpsBinary) {
        throw new Error('evb-pdf-page-ops is unavailable in hidden-Electron OCR harness');
    }

    const distElectronDir = join(input.repoRoot, 'dist-electron');
    const engineHost = createOcrEngineHost({
        hostPath: join(distElectronDir, WORKER_BUNDLES_BY_ID['ocr-engine-host'].fileName),
        workerPath: join(distElectronDir, WORKER_BUNDLES_BY_ID['ocr-engine'].fileName),
        workerData: {
            engineDir: join(input.repoRoot, 'public', 'wasm'),
            tessdataDir: input.tessdataPath,
        },
    });
    const enginePool = createOcrEnginePool({
        broker: mainJobBroker,
        size: () => getOcrRuntimePolicy().globalPageSlots,
        tessdataDir: input.tessdataPath,
        startLane: (laneOptions) => engineHost.startLane(laneOptions),
    });

    // Keep an unrelated hidden sibling "viewer" window open on defaultSession throughout
    // to prove OCR's hidden raster renderer NEVER shares an OS PID with the viewer.
    const siblingWindow = new BrowserWindow({
        show: false,
        focusable: false,
        webPreferences: { sandbox: true, contextIsolation: true, nodeIntegration: false },
    });
    await siblingWindow.loadURL('data:text/html,<!doctype html><title>sibling-viewer</title>');
    const siblingPid = siblingWindow.webContents.getOSProcessId();

    const activeCaseWindows: IRecordedRasterWindow[] = [];
    let activeCasePdftoppmInvocations = 0;
    globalThis.__evbOcrHarnessOnNativeToolCommand = (command, _args, options) => {
        const binaryName = basename(command)
            .toLowerCase()
            .replace(/\.exe$/u, '');
        if (binaryName === 'pdftoppm' || options?.commandLabel?.startsWith('pdftoppm')) {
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
                const entry: IRecordedRasterWindow = { pid, startTime: null };
                activeCaseWindows.push(entry);
                void readProcessStartTime(pid)
                    .then((startTime) => {
                        entry.startTime = startTime;
                    })
                    .catch(() => undefined);
            } catch {
                // Window may already be destroyed.
            }
        });
    };
    app.on('browser-window-created', onWindowCreated);

    const makePipelinePaths = (tempDir: string): IOcrPipelinePaths => ({
        tessdataPath: input.tessdataPath,
        pdfPageOpsBinary,
        tempDir,
    });

    const runSingleOcr = async (spec: {
        id: string;
        inputPath: string;
        outputPath: string;
        tempDir: string;
        pages: Array<{ pageNumber: number; languages: string[] }>;
        options: IOcrSearchablePdfOptions;
    }): Promise<IOcrRunStats> => {
        await mkdir(spec.tempDir, { recursive: true });
        activeCaseWindows.length = 0;
        activeCasePdftoppmInvocations = 0;
        const startedAt = performance.now();
        const result = await runOcrJob({
            jobId: `w05ocr-candidate-${spec.id}`,
            sourcePdfPath: spec.inputPath,
            documentRevision: {
                version: 1,
                documentRef: spec.inputPath,
                authority: 'electron-working-copy',
                token: parseDocumentRevisionToken(`rev-w05ocr-${spec.id}`)!,
                contentRevision: 1,
                mintedAt: 1,
            } as Parameters<typeof runOcrJob>[0]['documentRevision'],
            pages: spec.pages.map((page) => ({
                pageNumber: requirePageNumber(page.pageNumber),
                languages: page.languages,
            })),
            options: spec.options,
            paths: makePipelinePaths(spec.tempDir),
            signal: new AbortController().signal,
            publish: () => undefined,
            log: () => undefined,
            engineChargesBroker: true,
            runEngine: (request, signal) => enginePool.run(request, signal, `ocr:w05ocr-candidate-${spec.id}`),
            prepareLanguageModels: async () => undefined,
            prepareEarlyPrintModels: async () => undefined,
        });
        const durationMs = Math.round(performance.now() - startedAt);
        if (result.success) {
            await copyFile(result.pdfPath, spec.outputPath);
            await rm(result.pdfPath, { force: true }).catch(() => undefined);
        }
        const outputExists = existsSync(spec.outputPath);
        const outputSize = outputExists ? (await stat(spec.outputPath)).size : null;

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
        const snap = mainJobBroker.getSnapshot();
        return {
            success: result.success,
            outcome: result.success ? 'succeeded' : (result.outcome ?? 'failed'),
            errors: result.errors,
            diagnosticCodes: (result.diagnostics ?? []).map((d) => d.code),
            outputExists,
            outputSize,
            durationMs,
            rasterWindowsCreated: activeCaseWindows.length,
            pdftoppmInvocations: activeCasePdftoppmInvocations,
            exclusiveFromSiblingViewer: exclusive,
            allRasterRenderersExited: allExited,
            leakedRasterHostDirs: await countRasterHostScratchDirs(spec.tempDir),
            brokerWorkingLeasesAfter: countWorkingBrokerLeases(snap),
            brokerNativeProcessesAfter: snap.used.nativeProcesses,
            peakMainRssKb: Math.round(process.memoryUsage().rss / 1024),
        };
    };

    try {
        const caseResults: Array<{
            id: string;
            candidate: IOcrRunStats;
            resumed?: IOcrRunStats;
        }> = [];

        for (const item of input.cases) {
            const candidateTempDir = item.sharedTempDir ?? join(input.outputDir, `tmp-${item.id}-candidate`);
            const candidate = await runSingleOcr({
                id: item.id,
                inputPath: item.inputPath,
                outputPath: item.outputPath,
                tempDir: candidateTempDir,
                pages: item.pages,
                options: item.options,
            });
            let resumed: IOcrRunStats | undefined;
            if (item.resumedOutputPath) {
                resumed = await runSingleOcr({
                    id: item.id,
                    inputPath: item.inputPath,
                    outputPath: item.resumedOutputPath,
                    tempDir: candidateTempDir,
                    pages: item.pages,
                    options: item.options,
                });
            }
            caseResults.push({
                id: item.id,
                candidate,
                ...(resumed === undefined ? {} : { resumed }),
            });
        }

        // Drain idle OCR engine workers before checking the raster cancellation lease.
        enginePool.terminate();
        engineHost.shutdown();
        await new Promise((resolveDelay) => setTimeout(resolveDelay, 150));

        let cancelResult:
            | {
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
                  brokerWorkingLeasesAfter: number;
              }
            | undefined;

        if (input.cancelCase !== undefined) {
            // Mid-rasterization cancellation & K1 exit proof: wait until page 1 finishes
            // rendering & staging on pdfRasterHost, observe the actual MessagePortMain
            // `{type: 'render'}` frame dispatch for page 2 (after source witness verification),
            // and abort immediately after dispatch so cancellation interrupts active renderer work.
            const cancelTempDir = join(input.outputDir, 'tmp-cancel');
            await mkdir(cancelTempDir, { recursive: true });
            activeCaseWindows.length = 0;
            activeCasePdftoppmInvocations = 0;
            const cancelController = new AbortController();
            let cancelTriggered = false;
            let completedPagesBeforeCancel = 0;
            let completedPagesTotal = 0;
            let activeRenderPage: number | null = null;
            let inFlightRenderPage: number | null = null;
            let abortedActiveRenderPage: number | null = null;
            let cancelRejectedName: string | null = null;
            globalThis.__evbOcrHarnessOnHostRenderPageComplete = () => {
                completedPagesTotal += 1;
                if (!cancelTriggered) {
                    completedPagesBeforeCancel += 1;
                }
            };
            globalThis.__evbOcrHarnessOnHostRenderPageStart = (request) => {
                activeRenderPage = request.page;
            };
            globalThis.__evbOcrHarnessOnHostRenderPageEnd = (request) => {
                if (activeRenderPage === request.page) {
                    activeRenderPage = null;
                }
            };
            const probeChannel = new MessageChannelMain();
            const messagePortProto = Object.getPrototypeOf(probeChannel.port1) as { postMessage: (message: unknown, ...rest: unknown[]) => void };
            probeChannel.port1.close();
            probeChannel.port2.close();
            const originalPortPostMessage = messagePortProto.postMessage;
            messagePortProto.postMessage = function (message: unknown, ...rest: unknown[]) {
                const result = originalPortPostMessage.call(this, message, ...rest);
                if (
                    !cancelTriggered &&
                    completedPagesBeforeCancel >= 1 &&
                    typeof message === 'object' &&
                    message !== null &&
                    (message as { type?: unknown }).type === 'render'
                ) {
                    const dispatchedPage = (message as { page?: unknown }).page;
                    if (typeof dispatchedPage === 'number') {
                        cancelTriggered = true;
                        inFlightRenderPage = dispatchedPage;
                        abortedActiveRenderPage = activeRenderPage ?? dispatchedPage;
                        cancelController.abort(new DOMException('User canceled OCR mid-raster', 'AbortError'));
                    }
                }
                return result;
            };
            try {
                await runOcrJob({
                    jobId: 'w05ocr-cancel',
                    sourcePdfPath: input.cancelCase.inputPath,
                    documentRevision: {
                        version: 1,
                        documentRef: input.cancelCase.inputPath,
                        authority: 'electron-working-copy',
                        token: parseDocumentRevisionToken('rev-w05ocr-cancel')!,
                        contentRevision: 1,
                        mintedAt: 1,
                    } as Parameters<typeof runOcrJob>[0]['documentRevision'],
                    pages: input.cancelCase.pages.map((page) => ({
                        pageNumber: requirePageNumber(page.pageNumber),
                        languages: page.languages,
                    })),
                    options: input.cancelCase.options,
                    paths: makePipelinePaths(cancelTempDir),
                    signal: cancelController.signal,
                    publish: () => undefined,
                    log: () => undefined,
                    engineChargesBroker: true,
                    runEngine: async () => {
                        throw new Error('Engine should not run after mid-raster cancellation');
                    },
                    prepareLanguageModels: async () => undefined,
                    prepareEarlyPrintModels: async () => undefined,
                });
            } catch (error) {
                cancelRejectedName = error instanceof Error ? error.name : String(error);
            } finally {
                messagePortProto.postMessage = originalPortPostMessage;
                globalThis.__evbOcrHarnessOnHostRenderPageStart = undefined;
                globalThis.__evbOcrHarnessOnHostRenderPageComplete = undefined;
                globalThis.__evbOcrHarnessOnHostRenderPageEnd = undefined;
            }
            let cancelAllExited = true;
            for (const entry of activeCaseWindows) {
                if (await isRecordedProcessRunning(entry.pid, entry.startTime, OWN_PROFILE)) {
                    cancelAllExited = false;
                }
            }
            cancelResult = {
                cancelTriggered,
                completedPagesBeforeCancel,
                completedPagesTotal,
                inFlightRenderPage,
                abortedActiveRenderPage,
                rejectedName: cancelRejectedName,
                rasterWindowsCreated: activeCaseWindows.length,
                pdftoppmInvocations: activeCasePdftoppmInvocations,
                allRasterRenderersExited: cancelAllExited,
                leakedRasterHostDirs: await countRasterHostScratchDirs(cancelTempDir),
                brokerWorkingLeasesAfter: countWorkingBrokerLeases(),
            };
        }

        let unprovenResult;
        if (input.unprovenCase !== undefined) {
            const spec = input.unprovenCase;
            const tempDir = join(input.outputDir, 'tmp-unproven');
            await mkdir(tempDir, { recursive: true });
            activeCaseWindows.length = 0;
            let opened = 0;
            let engineInputs = 0;
            let queuedFollowUp = false;
            let published = false;
            let code: string | undefined;
            try {
                const result = await runOcrJob({
                    jobId: 'w05ocr-unproven',
                    sourcePdfPath: spec.inputPath,
                    documentRevision: {
                        version: 1,
                        documentRef: requireDocumentRef(spec.inputPath),
                        authority: 'electron-working-copy',
                        token: parseDocumentRevisionToken('rev-w05ocr-unproven')!,
                        contentRevision: 1,
                        mintedAt: requireEpochMs(1),
                    },
                    pages: spec.pages.map((page) => ({
                        pageNumber: requirePageNumber(page.pageNumber),
                        languages: page.languages,
                    })),
                    options: spec.options,
                    paths: makePipelinePaths(tempDir),
                    signal: new AbortController().signal,
                    publish: () => undefined,
                    log: (_level, message, detail) => {
                        if (message === 'OCR raster batch enqueued' && detail?.firstPage === 3) {
                            queuedFollowUp = true;
                        }
                    },
                    engineChargesBroker: true,
                    runEngine: async () => {
                        engineInputs += 1;
                        throw new Error('Unproven raster reached recognition');
                    },
                    prepareLanguageModels: async () => undefined,
                    prepareEarlyPrintModels: async () => undefined,
                    openRasterJob: async (options) => {
                        opened += 1;
                        return openPdfRasterJob({
                            ...options,
                            graceExitMs: 25,
                            sigtermWaitMs: 25,
                            sigkillWaitMs: 25,
                            processOps: {
                                // Real Electron destroys the window. Withhold OS exit proof
                                // so the real host must retain its staging and broker lease.
                                isRecordedProcessRunning: async () => true,
                                killPid: () => undefined,
                            },
                        });
                    },
                });
                published = result.success;
            } catch (error) {
                if (!(error instanceof PdfRasterHostError)) {
                    throw error;
                }
                code = error.code;
            }

            const retainedPnms = (await readdir(tempDir, { recursive: true })).filter((file) => file.endsWith('.ppm')).length;
            const actualExit = await Promise.all(
                activeCaseWindows.map(async ({ pid, startTime }) => !(await isRecordedProcessRunning(pid, startTime, OWN_PROFILE))),
            );
            unprovenResult = {
                code,
                opened,
                windows: activeCaseWindows.length,
                queuedFollowUp,
                engineInputs,
                published,
                retainedPnms,
                retainedWorkingLeases: countWorkingBrokerLeases(),
                actualExit: actualExit.every(Boolean),
            };
        }

        await writeFile(
            outputPath,
            JSON.stringify(
                {
                    ok: true,
                    siblingPid,
                    cases: caseResults,
                    ...(cancelResult === undefined ? {} : { cancelResult }),
                    ...(unprovenResult === undefined ? {} : { unprovenResult }),
                    finalBrokerWorkingLeases: countWorkingBrokerLeases(),
                },
                null,
                2,
            ),
            'utf8',
        );
    } finally {
        globalThis.__evbOcrHarnessOnNativeToolCommand = undefined;
        globalThis.__evbOcrHarnessOnHostRenderPageStart = undefined;
        globalThis.__evbOcrHarnessOnHostRenderPageComplete = undefined;
        globalThis.__evbOcrHarnessOnHostRenderPageEnd = undefined;
        app.off('browser-window-created', onWindowCreated);
        enginePool.terminate();
        engineHost.shutdown();
        if (!siblingWindow.isDestroyed()) {
            siblingWindow.destroy();
        }
    }
    app.exit(0);
}

runHarness().catch((error) => {
    console.error('[ocrRasterCutoverHarness] FATAL:', error);
    app.exit(1);
});
