import { existsSync } from 'node:fs';
import { mkdir, readFile, stat, writeFile } from 'node:fs/promises';
import { basename } from 'node:path';
import { app, BrowserWindow } from 'electron';
import type { IPdfOptimizeOptions, IPdfOptimizeProgress, TPdfOptimizePreset } from '@contracts/electronApiDocuments';
import { requireRequestId } from '@contracts/shared';
import { shutdownDesktopEngine } from '@electron/engine';
import { optimizePdfToFile } from '@electron/features/documents/main/pdfOptimization';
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

interface IRecordedEngine {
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
    enginesStarted: number;
    pdftoppmInvocations: number;
    exclusiveFromSiblingViewer: boolean;
    allEnginesExited: boolean;
    brokerActiveAfter: number;
    progressPhases: string[];
}

declare global {
    var __evbObserveOptimizeChild: ((command: string, pid?: number) => void) | undefined;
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

    const siblingWindow = new BrowserWindow({
        show: false,
        focusable: false,
        webPreferences: { sandbox: true, contextIsolation: true, nodeIntegration: false },
    });
    await siblingWindow.loadURL('data:text/html,<!doctype html><title>sibling-viewer</title>');
    const siblingPid = siblingWindow.webContents.getOSProcessId();

    const activeEngines: IRecordedEngine[] = [];
    let activeCasePdftoppmInvocations = 0;
    globalThis.__evbObserveOptimizeChild = (command, pid) => {
        const binaryName = basename(command).toLowerCase().replace(/\.exe$/u, '');
        if (binaryName === 'pdftoppm') {
            activeCasePdftoppmInvocations += 1;
        }
        if (binaryName === 'evb-engine' && pid) {
            const entry: IRecordedEngine = { pid, startTime: null };
            activeEngines.push(entry);
            void readProcessStartTime(pid).then((startTime) => {
                entry.startTime = startTime;
            }).catch(() => undefined);
        }
    };

    const runSingleOptimize = async (spec: IOptimizeCaseInput): Promise<IRunStats> => {
        activeEngines.length = 0;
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
            },
        );
        const durationMs = Math.round(performance.now() - startedAt);
        const outputExists = existsSync(spec.outputPath);
        const outputSize = outputExists ? (await stat(spec.outputPath)).size : null;

        let allExited = true;
        let exclusive = true;
        for (const entry of activeEngines) {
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
            enginesStarted: activeEngines.length,
            pdftoppmInvocations: activeCasePdftoppmInvocations,
            exclusiveFromSiblingViewer: exclusive,
            allEnginesExited: allExited,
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
                  enginesStarted: number;
                  pdftoppmInvocations: number;
                  allEnginesExited: boolean;
                  brokerActiveAfter: number;
              }
            | undefined;
        if (input.cancelCase) {
            activeEngines.length = 0;
            activeCasePdftoppmInvocations = 0;
            const cancelController = new AbortController();
            let cancelTriggered = false;
            let cancelRejectedName: string | null = null;
            try {
                await optimizePdfToFile(
                    input.cancelCase.inputPath,
                    input.cancelCase.outputPath,
                    { preset: input.cancelCase.preset },
                    {
                        requestId: requireRequestId('w05opt-cancel'),
                        signal: cancelController.signal,
                        onProgress({ phase, processed }) {
                            if (phase === 'rendering' && processed > 0 && !cancelTriggered) {
                                cancelTriggered = true;
                                cancelController.abort(new DOMException('User canceled Optimize mid-raster', 'AbortError'));
                            }
                        },
                    },
                );
            } catch (error) {
                cancelRejectedName = error instanceof Error ? error.name : String(error);
            }
            let cancelAllExited = true;
            for (const entry of activeEngines) {
                if (await isRecordedProcessRunning(entry.pid, entry.startTime, OWN_PROFILE)) {
                    cancelAllExited = false;
                }
            }
            cancelResult = {
                cancelTriggered,
                rejectedName: cancelRejectedName,
                outputExists: existsSync(input.cancelCase.outputPath),
                enginesStarted: activeEngines.length,
                pdftoppmInvocations: activeCasePdftoppmInvocations,
                allEnginesExited: cancelAllExited,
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
        globalThis.__evbObserveOptimizeChild = undefined;
        await shutdownDesktopEngine().catch(() => undefined);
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
