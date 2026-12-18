import { existsSync } from 'node:fs';
import { copyFile, mkdir, readdir, readFile, rm, stat, writeFile } from 'node:fs/promises';
import { basename, join } from 'node:path';
import { app, BrowserWindow } from 'electron';
import { requireDocumentRef } from '@contracts/documentRef';
import { parseDocumentRevisionToken } from '@contracts/documentRevision';
import type { IOcrSearchablePdfOptions } from '@contracts/electronApiOcr';
import { filterValidOcrModelCodes } from '@contracts/ocrJob';
import { withOcrModelSublanguages } from '@contracts/ocrLanguages';
import { requirePageNumber } from '@contracts/pageNumbers';
import { requireEpochMs } from '@contracts/timestamps';
import { shutdownDesktopEngine } from '@electron/engine';
import { runOcrJob } from '@electron/features/ocr/pipeline/runOcrJob';
import type { IOcrPipelinePaths } from '@electron/features/ocr/pipeline/types';
import { initializeHostResourceProfile } from '@electron/resources/hostResourceProfile';
import { configureMainJobBroker, mainJobBroker } from '@electron/resources/jobBroker';
import { isRecordedProcessRunning, OWN_PROFILE, readProcessStartTime } from '@electron/utils/processIdentity';
import { countWorkingJobLeases } from '@tests/helpers/countWorkingJobLeases';

interface IOcrCaseInput {
    id: string;
    inputPath: string;
    outputPath: string;
    pages: Array<{ pageNumber: number; languages: string[] }>;
    options: IOcrSearchablePdfOptions;
}

interface IHarnessInput {
    outputDir: string;
    tessdataPath: string;
    cases: IOcrCaseInput[];
    cancelCase?: Pick<IOcrCaseInput, 'inputPath' | 'outputPath' | 'pages' | 'options'>;
}

interface IRecordedEngine {
    pid: number;
    startTime: string | null;
}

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

declare global {
    var __evbObserveOcrChild: ((command: string, pid?: number) => void) | undefined;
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

    const inputPath = process.env.EVB_W05_OCR_HARNESS_INPUT;
    const outputPath = process.env.EVB_W05_OCR_HARNESS_OUTPUT;
    if (!inputPath || !outputPath) {
        throw new Error('Missing EVB_W05_OCR_HARNESS_INPUT or EVB_W05_OCR_HARNESS_OUTPUT');
    }
    const input = JSON.parse(await readFile(inputPath, 'utf8')) as IHarnessInput;
    await mkdir(input.outputDir, { recursive: true });

    // Keep an unrelated hidden sibling "viewer" window open on defaultSession throughout
    // to prove OCR's native evb-engine process NEVER shares an OS PID with the viewer
    // and opens zero extra hidden raster BrowserWindows.
    const siblingWindow = new BrowserWindow({
        show: false,
        focusable: false,
        webPreferences: { sandbox: true, contextIsolation: true, nodeIntegration: false },
    });
    await siblingWindow.loadURL('data:text/html,<!doctype html><title>sibling-viewer</title>');
    const siblingPid = siblingWindow.webContents.getOSProcessId();

    const activeEngines: IRecordedEngine[] = [];
    let activeCasePdftoppmInvocations = 0;
    let activeCaseWindowsCreated = 0;

    globalThis.__evbObserveOcrChild = (command, pid) => {
        const binaryName = basename(command)
            .toLowerCase()
            .replace(/\.exe$/u, '');
        if (binaryName === 'pdftoppm') {
            activeCasePdftoppmInvocations += 1;
        }
        if (binaryName === 'evb-engine' && pid) {
            const entry: IRecordedEngine = { pid, startTime: null };
            activeEngines.push(entry);
            void readProcessStartTime(pid)
                .then((startTime) => {
                    entry.startTime = startTime;
                })
                .catch(() => undefined);
        }
    };

    const onWindowCreated = () => {
        activeCaseWindowsCreated += 1;
    };
    app.on('browser-window-created', onWindowCreated);

    const makePipelinePaths = (tempDir: string): IOcrPipelinePaths => ({
        tessdataPath: input.tessdataPath,
        tempDir,
    });

    const ensureStagedModels = async (codes: readonly string[]) => {
        for (const code of codes) {
            const modelPath = join(input.tessdataPath, `${code}.traineddata`);
            if (!existsSync(modelPath)) {
                throw new Error(`Missing staged OCR model: ${modelPath}`);
            }
        }
    };

    const runSingleOcr = async (spec: IOcrCaseInput & { tempDir: string }): Promise<IOcrRunStats> => {
        await mkdir(spec.tempDir, { recursive: true });
        activeEngines.length = 0;
        activeCasePdftoppmInvocations = 0;
        activeCaseWindowsCreated = 0;
        const phases: string[] = [];
        const startedAt = performance.now();
        const result = await runOcrJob({
            jobId: `w05ocr-candidate-${spec.id}`,
            sourcePdfPath: spec.inputPath,
            documentRevision: {
                version: 1,
                documentRef: requireDocumentRef(spec.inputPath),
                authority: 'electron-working-copy',
                token: parseDocumentRevisionToken(`rev-w05ocr-${spec.id}`)!,
                contentRevision: 1,
                mintedAt: requireEpochMs(1),
            },
            pages: spec.pages.map((page) => ({
                pageNumber: requirePageNumber(page.pageNumber),
                languages: page.languages,
            })),
            options: spec.options,
            paths: makePipelinePaths(spec.tempDir),
            signal: new AbortController().signal,
            publish: (progress) => {
                if (progress.phase && phases.at(-1) !== progress.phase) {
                    phases.push(progress.phase);
                }
            },
            log: () => undefined,
            prepareLanguageModels: async (languages) => {
                await ensureStagedModels(withOcrModelSublanguages(filterValidOcrModelCodes(languages)));
            },
            prepareEarlyPrintModels: async (codes) => {
                await ensureStagedModels(codes);
            },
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
        for (const entry of activeEngines) {
            if (entry.pid === siblingPid) {
                exclusive = false;
            }
            if (await isRecordedProcessRunning(entry.pid, entry.startTime, OWN_PROFILE)) {
                allExited = false;
            }
        }
        const leakedTempFiles = (await readdir(spec.tempDir).catch(() => [])).length;

        return {
            success: result.success,
            outcome: result.success ? 'succeeded' : (result.outcome ?? 'failed'),
            resultSha256: result.success ? result.resultSha256 : null,
            errors: result.errors,
            diagnosticCodes: (result.diagnostics ?? []).map((diagnostic) => diagnostic.code),
            outputExists,
            outputSize,
            durationMs,
            enginesStarted: activeEngines.length,
            rasterWindowsCreated: activeCaseWindowsCreated,
            pdftoppmInvocations: activeCasePdftoppmInvocations,
            exclusiveFromSiblingViewer: exclusive,
            allEnginesExited: allExited,
            leakedTempFiles,
            brokerActiveAfter: countWorkingJobLeases(mainJobBroker.getSnapshot()),
            progressPhases: phases,
            peakMainRssKb: Math.round(process.memoryUsage().rss / 1024),
        };
    };

    try {
        const caseResults: Array<{
            id: string;
            candidate: IOcrRunStats;
        }> = [];

        for (const item of input.cases) {
            const candidateTempDir = join(input.outputDir, `tmp-${item.id}-candidate`);
            const candidate = await runSingleOcr({
                ...item,
                tempDir: candidateTempDir,
            });
            caseResults.push({
                id: item.id,
                candidate,
            });
        }

        let cancelResult:
            | {
                  cancelTriggered: boolean;
                  rejectedName: string | null;
                  outputExists: boolean;
                  leakedTempFiles: number;
                  enginesStarted: number;
                  rasterWindowsCreated: number;
                  pdftoppmInvocations: number;
                  allEnginesExited: boolean;
                  brokerActiveAfter: number;
              }
            | undefined;

        if (input.cancelCase !== undefined) {
            const cancelTempDir = join(input.outputDir, 'tmp-cancel');
            await mkdir(cancelTempDir, { recursive: true });
            activeEngines.length = 0;
            activeCasePdftoppmInvocations = 0;
            activeCaseWindowsCreated = 0;
            const cancelController = new AbortController();
            let cancelTriggered = false;
            let cancelRejectedName: string | null = null;
            try {
                await runOcrJob({
                    jobId: 'w05ocr-cancel',
                    sourcePdfPath: input.cancelCase.inputPath,
                    documentRevision: {
                        version: 1,
                        documentRef: requireDocumentRef(input.cancelCase.inputPath),
                        authority: 'electron-working-copy',
                        token: parseDocumentRevisionToken('rev-w05ocr-cancel')!,
                        contentRevision: 1,
                        mintedAt: requireEpochMs(1),
                    },
                    pages: input.cancelCase.pages.map((page) => ({
                        pageNumber: requirePageNumber(page.pageNumber),
                        languages: page.languages,
                    })),
                    options: input.cancelCase.options,
                    paths: makePipelinePaths(cancelTempDir),
                    signal: cancelController.signal,
                    publish: (progress) => {
                        if (progress.phase === 'processing' && progress.processedCount > 0 && !cancelTriggered) {
                            cancelTriggered = true;
                            cancelController.abort(new DOMException('User canceled OCR mid-job', 'AbortError'));
                        }
                    },
                    log: () => undefined,
                    prepareLanguageModels: async (languages) => {
                        await ensureStagedModels(withOcrModelSublanguages(filterValidOcrModelCodes(languages)));
                    },
                    prepareEarlyPrintModels: async (codes) => {
                        await ensureStagedModels(codes);
                    },
                });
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
                leakedTempFiles: (await readdir(cancelTempDir).catch(() => [])).length,
                enginesStarted: activeEngines.length,
                rasterWindowsCreated: activeCaseWindowsCreated,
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
                    ...(cancelResult === undefined ? {} : { cancelResult }),
                    finalBrokerActive: countWorkingJobLeases(mainJobBroker.getSnapshot()),
                },
                null,
                2,
            ),
            'utf8',
        );
    } finally {
        globalThis.__evbObserveOcrChild = undefined;
        app.off('browser-window-created', onWindowCreated);
        await shutdownDesktopEngine();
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
