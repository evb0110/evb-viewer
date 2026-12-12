import { existsSync } from 'node:fs';
import { mkdir, readFile, stat, writeFile } from 'node:fs/promises';
import { basename } from 'node:path';
import { app, BrowserWindow } from 'electron';
import type { IPdfOptimizeOptions, IPdfOptimizeProgress, TPdfOptimizePreset } from '@contracts/electronApiDocuments';
import { requireRequestId } from '@contracts/shared';
import { optimizePdfToFile } from '@electron/features/documents/main/pdfOptimization';
import { PDF_RASTER_HOST_ORIGIN } from '@electron/pdf/pdfRasterHost';
import { initializeHostResourceProfile } from '@electron/resources/hostResourceProfile';
import { configureMainJobBroker, mainJobBroker } from '@electron/resources/jobBroker';
import { countWorkingJobLeases } from '@tests/helpers/countWorkingJobLeases';
import { isRecordedProcessRunning, OWN_PROFILE, readProcessStartTime } from '@electron/utils/processIdentity';

interface IOptimizeCaseInput {
    id: string;
    inputPath: string;
    outputPath: string;
    preset: Exclude<TPdfOptimizePreset, 'lossless'>;
    settings?: IPdfOptimizeOptions['settings'];
    /** The append-extent pilot arm; unset follows `EVB_OPTIMIZE_APPEND_EXTENTS`. */
    appendExtents?: 'off' | 'pilot' | 'simulate-clone-miss';
}

interface IHarnessInput {
    outputDir: string;
    cases: IOptimizeCaseInput[];
    cancelCase?: {
        inputPath: string;
        outputPath: string;
        preset: Exclude<TPdfOptimizePreset, 'lossless'>;
    };
}

interface IRecordedRasterWindow {
    pid: number;
    startTime: string | null;
}

interface IRunStats {
    outcome: string;
    originalBytes: number | null;
    optimizedBytes: number | null;
    optimizedPages: number | null;
    pageCount: number | null;
    outputExists: boolean;
    outputSize: number | null;
    durationMs: number;
    rasterWindowsCreated: number;
    pdftoppmInvocations: number;
    exclusiveFromSiblingViewer: boolean;
    allRasterRenderersExited: boolean;
    brokerActiveAfter: number;
    progressPhases: string[];
}

declare global {
    var __evbOptimizeHarnessOnNativeToolCommand:
        | ((command: string, args: string[], options?: { commandLabel?: string }) => void)
        | undefined;
}

if (process.platform === 'darwin') {
    app.setActivationPolicy?.('accessory');
}

app.on('window-all-closed', () => {
    // Hidden Electron harness stays alive across window teardowns.
});

async function runHarness() {
    await app.whenReady();

    configureMainJobBroker(
        initializeHostResourceProfile({
            app: { getGPUFeatureStatus: () => ({}) } as never,
            performanceMode: 'auto',
        }),
    );

    const inputPath = process.env.EVB_W05_OPT_HARNESS_INPUT;
    const outputPath = process.env.EVB_W05_OPT_HARNESS_OUTPUT;
    if (!inputPath || !outputPath) {
        throw new Error('Missing EVB_W05_OPT_HARNESS_INPUT or EVB_W05_OPT_HARNESS_OUTPUT');
    }
    const input = JSON.parse(await readFile(inputPath, 'utf8')) as IHarnessInput;
    await mkdir(input.outputDir, { recursive: true });

    // Keep an unrelated hidden sibling "viewer" window open on defaultSession throughout
    // to prove Optimize's hidden raster renderer NEVER shares a renderer OS PID with the viewer.
    const siblingWindow = new BrowserWindow({
        show: false,
        focusable: false,
        webPreferences: { sandbox: true, contextIsolation: true, nodeIntegration: false },
    });
    await siblingWindow.loadURL('data:text/html,<!doctype html><title>sibling-viewer</title>');
    const siblingPid = siblingWindow.webContents.getOSProcessId();

    const activeCaseWindows: IRecordedRasterWindow[] = [];
    let activeCasePdftoppmInvocations = 0;
    globalThis.__evbOptimizeHarnessOnNativeToolCommand = (command, _args, options) => {
        const binaryName = basename(command)
            .toLowerCase()
            .replace(/\.exe$/u, '');
        if (binaryName === 'pdftoppm' || options?.commandLabel === 'pdftoppm(pdf-optimize)') {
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

    const runSingleOptimize = async (spec: IOptimizeCaseInput): Promise<IRunStats> => {
        activeCaseWindows.length = 0;
        activeCasePdftoppmInvocations = 0;
        const phases: string[] = [];
        const onProgress = (progress: IPdfOptimizeProgress) => {
            if (phases.at(-1) !== progress.phase) {
                phases.push(progress.phase);
            }
        };
        const startedAt = performance.now();
        const result = await optimizePdfToFile(
            spec.inputPath,
            spec.outputPath,
            {
                preset: spec.preset,
                ...(spec.settings ? { settings: spec.settings } : {}),
            },
            {
                requestId: requireRequestId(`w05opt-candidate-${spec.id}`),
                onProgress,
                ...(spec.appendExtents ? { appendExtents: spec.appendExtents } : {}),
            },
        );
        const durationMs = Math.round(performance.now() - startedAt);
        const outputExists = existsSync(spec.outputPath);
        const outputSize = outputExists ? (await stat(spec.outputPath)).size : null;

        let allExited = true;
        let exclusive = true;
        for (const entry of activeCaseWindows) {
            if (entry.pid === siblingPid) {
                exclusive = false;
            }
            const running = await isRecordedProcessRunning(entry.pid, entry.startTime, OWN_PROFILE);
            if (running) {
                allExited = false;
            }
        }

        return {
            outcome: result.outcome,
            originalBytes: result.originalBytes,
            optimizedBytes: result.optimizedBytes,
            optimizedPages: result.optimizedPages,
            pageCount: result.pageCount,
            outputExists,
            outputSize,
            durationMs,
            rasterWindowsCreated: activeCaseWindows.length,
            pdftoppmInvocations: activeCasePdftoppmInvocations,
            exclusiveFromSiblingViewer: exclusive,
            allRasterRenderersExited: allExited,
            brokerActiveAfter: countWorkingJobLeases(mainJobBroker.getSnapshot()),
            progressPhases: phases,
        };
    };

    try {
        const caseResults: Array<{
            id: string;
            preset: string;
            candidate: IRunStats;
        }> = [];

        for (const item of input.cases) {
            const candidate = await runSingleOptimize(item);
            caseResults.push({
                id: item.id,
                preset: item.preset,
                candidate,
            });
        }

        // Cancellation & K1 exit proof during active Optimize rasterization!
        let cancelResult:
            | {
                  cancelTriggered: boolean;
                  rejectedName: string | null;
                  outputExists: boolean;
                  rasterWindowsCreated: number;
                  pdftoppmInvocations: number;
                  allRasterRenderersExited: boolean;
                  brokerActiveAfter: number;
              }
            | undefined;
        if (input.cancelCase) {
            activeCaseWindows.length = 0;
            activeCasePdftoppmInvocations = 0;
            const cancelController = new AbortController();
            let cancelTriggered = false;
            let cancelRejectedName: string | null = null;
            const cancelTriggerListener = (_event: Electron.Event, win: BrowserWindow) => {
                win.webContents.on('did-finish-load', () => {
                    try {
                        if (!cancelTriggered && !win.isDestroyed() && win.webContents.getURL().startsWith(`${PDF_RASTER_HOST_ORIGIN}/`)) {
                            cancelTriggered = true;
                            setTimeout(() => {
                                cancelController.abort(new DOMException('User canceled Optimize mid-raster', 'AbortError'));
                            }, 40);
                        }
                    } catch {
                        // Window may already be destroyed.
                    }
                });
            };
            app.on('browser-window-created', cancelTriggerListener);
            try {
                await optimizePdfToFile(
                    input.cancelCase.inputPath,
                    input.cancelCase.outputPath,
                    { preset: input.cancelCase.preset },
                    {
                        requestId: requireRequestId('w05opt-cancel'),
                        signal: cancelController.signal,
                    },
                );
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
            cancelResult = {
                cancelTriggered,
                rejectedName: cancelRejectedName,
                outputExists: existsSync(input.cancelCase.outputPath),
                rasterWindowsCreated: activeCaseWindows.length,
                pdftoppmInvocations: activeCasePdftoppmInvocations,
                allRasterRenderersExited: cancelAllExited,
                brokerActiveAfter: countWorkingJobLeases(mainJobBroker.getSnapshot()),
            };
        }

        await writeFile(
            outputPath,
            JSON.stringify(
                {
                    ok: true,
                    siblingPid,
                    cases: caseResults,
                    ...(cancelResult ? { cancelResult } : {}),
                    finalBrokerActive: countWorkingJobLeases(mainJobBroker.getSnapshot()),
                },
                null,
                2,
            ),
            'utf8',
        );
    } finally {
        globalThis.__evbOptimizeHarnessOnNativeToolCommand = undefined;
        app.off('browser-window-created', onWindowCreated);
        if (!siblingWindow.isDestroyed()) {
            siblingWindow.destroy();
        }
    }
    app.exit(0);
}

runHarness().catch((error) => {
    console.error('[optimizePdfRasterCutoverHarness] FATAL:', error);
    app.exit(1);
});
