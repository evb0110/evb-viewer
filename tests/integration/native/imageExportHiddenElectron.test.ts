import { spawnSync } from 'node:child_process';
import { existsSync, readFileSync } from 'node:fs';
import { mkdir, mkdtemp, readFile, rm, writeFile } from 'node:fs/promises';
import { join } from 'node:path';
import esbuild from 'esbuild';
import { desktopWasmDefines } from '@scripts/desktopWasmManifest.mjs';
import { copyBuiltImageCombineWorkers } from '@tests/helpers/stageImageCombineWorkers';

import { PDFDocument, rgb } from 'pdf-lib';
import { decodeTiff } from '@scripts/lib/raster-io-codec.mjs';
import { afterAll, beforeAll, describe, expect, it } from 'vitest';

import { resolveNativePageOpsPath } from '@electron/features/page-ops/public/nativePageOpsPath';
import { tryResolvePdfImageCombineHostWasmPath } from '@node-runtime/pdfImageCombineHostWasmRunner';

import {
    buildElectronExecutablePath,
    prepareAutomationAppEntry,
    prepareSharedMacOSHiddenAppBundle,
    sanitizeElectronLaunchEnv,
} from '@scripts/electron-run/electronRunLaunchConfig';

const REPO_ROOT = join(import.meta.dirname, '..', '..', '..');
const RASTER_FIXTURES_DIR = join(REPO_ROOT, 'tests', 'fixtures', 'pdf-raster');

type THarnessMode = 'ipc-dialog' | 'resilience-tiff-split';

interface IHarnessInput {
    mode: THarnessMode;
    outputDir: string;
    policyFixturePath: string;
    multiPageFixturePath: string;
    splitTiffFixturePath: string;
}

interface IHarnessOutput {
    ok: boolean;
    mode: THarnessMode;
    pdftoppmInvocations: number;
    nativeToolCommands: string[];
    finalBrokerActive: number;
    finalBrokerQueued: number;
    allRasterRenderersExited: boolean;
    secondWindowFailure?: {
        rejected: boolean;
        publishedFilesCount: number;
        brokerActiveAfter: number;
    };
    splitTiffOutputs?: string[];
    dialogExports?: {
        singlePng: string[];
        multiPng: string[];
        multiJpeg: string[];
        multiPageTiff: string[];
    };
}

async function buildColoredMultiPageFixture(outputPath: string, pageCount: number) {
    const pdf = await PDFDocument.create();
    const palette: Array<[number, number, number]> = [
        [0.9, 0.08, 0.08],
        [0.08, 0.78, 0.12],
        [0.08, 0.16, 0.9],
        [0.85, 0.55, 0.08],
    ];
    for (let i = 0; i < pageCount; i += 1) {
        const page = pdf.addPage([72, 72]);
        const [r, g, b] = palette[i % palette.length]!;
        page.drawRectangle({ x: 0, y: 0, width: 72, height: 72, color: rgb(r, g, b) });
    }
    await writeFile(outputPath, await pdf.save({ useObjectStreams: false }));
}
function buildElectronHarnessSource() {
    return `
import {mkdir, readdir, readFile, writeFile} from 'node:fs/promises';
import {basename, join} from 'node:path';
import {app, BrowserWindow} from 'electron';
import {getHostResourceProfileSnapshot, initializeHostResourceProfile} from '@electron/resources/hostResourceProfile';
import {configureMainJobBroker, mainJobBroker} from '@electron/resources/jobBroker';
import {countWorkingJobLeases} from '@tests/helpers/countWorkingJobLeases';
import {isRecordedProcessRunning, OWN_PROFILE} from '@electron/utils/processIdentity';
import {openDocumentFromFile, cleanupWorkingCopy} from '@electron/file-access/documentStore';
import {exportPdfAsMultiPageTiff} from '@electron/features/image-export/main/export';
import {handlePdfExportImages, handlePdfExportMultiPageTiff} from '@electron/features/image-export/main/ipc';

const inputPath = process.env.EVB_P209_HARNESS_INPUT!;
const outputPath = process.env.EVB_P209_HARNESS_OUTPUT!;

let pdftoppmInvocations = 0;
const nativeToolCommands: string[] = [];
const observedRasterRenderers: Array<{pid: number; startTime: string}> = [];

function recordNativeCommand(command: string) {
    const base = basename(command).replace(/\\.exe$/iu, '').toLowerCase();
    nativeToolCommands.push(base);
    if (base === 'pdftoppm') {
        pdftoppmInvocations += 1;
    }
}

let onNextOpenRendererReady: ((info: {rendererPid: number; rendererStartTime: string; webContents: Electron.WebContents}) => void) | null =
    null;
let onNextRenderDispatched: (() => void) | null = null;
let onNextRenderPageStart: (() => void) | null = null;
let onNextDownloadStarted: (() => void) | null = null;
let onNextHostConvertWorkerLive: ((options: Record<string, unknown>) => void) | null = null;
let onNextHostConvertAfter: ((options: Record<string, unknown>) => Promise<void>) | null = null;
let onNextAtomicReplaceAfter: ((source: string, target: string) => void) | null = null;
let onMoveFileToMissingPathAfter: ((source: string, target: string) => void) | null = null;
let awaitingRenderDispatch = false;

const originalGetAppMetrics = app.getAppMetrics.bind(app);
app.getAppMetrics = () => {
    if (awaitingRenderDispatch && onNextRenderDispatched) {
        awaitingRenderDispatch = false;
        const cb = onNextRenderDispatched;
        onNextRenderDispatched = null;
        cb();
    }
    return originalGetAppMetrics();
};

(globalThis as Record<string, unknown>).__evbP209OnNativeCommand = (command: string) => {
    recordNativeCommand(command);
};
(globalThis as Record<string, unknown>).__evbP209OnRasterRenderer = (pid: number, startTime: string) => {
    if (pid > 0 && startTime.length > 0) {
        observedRasterRenderers.push({pid, startTime});
    }
};
(globalThis as Record<string, unknown>).__evbP209OnOpenRendererReady = (info: {
    rendererPid: number;
    rendererStartTime: string;
    webContents: Electron.WebContents;
}) => {
    const origDownloadURL = info.webContents.downloadURL.bind(info.webContents);
    info.webContents.downloadURL = (url: string, options?: Electron.DownloadURLOptions) => {
        origDownloadURL(url, options);
        const downloadCb = onNextDownloadStarted;
        if (downloadCb) {
            onNextDownloadStarted = null;
            downloadCb();
        }
    };
    const cb = onNextOpenRendererReady;
    onNextOpenRendererReady = null;
    cb?.(info);
};
(globalThis as Record<string, unknown>).__evbP209OnRenderPageEnter = () => {
    if (onNextRenderDispatched) {
        awaitingRenderDispatch = true;
    }
    const startCb = onNextRenderPageStart;
    if (startCb) {
        onNextRenderPageStart = null;
        startCb();
    }
};
(globalThis as Record<string, unknown>).__evbP209OnHostConvertWorkerLive = (options: Record<string, unknown>) => {
    const cb = onNextHostConvertWorkerLive;
    onNextHostConvertWorkerLive = null;
    cb?.(options);
};
(globalThis as Record<string, unknown>).__evbP209OnHostConvertAfter = async (options: Record<string, unknown>) => {
    const cb = onNextHostConvertAfter;
    if (cb) {
        await cb(options);
    }
};
(globalThis as Record<string, unknown>).__evbP209OnAtomicReplaceAfter = (source: string, target: string) => {
    onNextAtomicReplaceAfter?.(source, target);
};
(globalThis as Record<string, unknown>).__evbP209OnMoveFileToMissingPathAfter = (source: string, target: string) => {
    onMoveFileToMissingPathAfter?.(source, target);
};

async function run() {
    await app.whenReady();
    try {
        configureMainJobBroker(getHostResourceProfileSnapshot());
    } catch {
        configureMainJobBroker(
            initializeHostResourceProfile({
                app: {getGPUFeatureStatus: () => ({})} as never,
                performanceMode: 'auto',
            }),
        );
    }

    const input = JSON.parse(await readFile(inputPath, 'utf8'));
    const outDir = input.outputDir as string;
    await mkdir(outDir, {recursive: true});

    // Keep one hidden sibling BrowserWindow alive to verify exclusive raster renderer PIDs and drive IPC dialog flow.
    const siblingWin = new BrowserWindow({
        show: false,
        focusable: false,
        skipTaskbar: true,
        width: 320,
        height: 240,
        webPreferences: {
            sandbox: true,
            contextIsolation: true,
            nodeIntegration: false,
        },
    });
    await siblingWin.loadURL('data:text/html,<html><body>P2-09 hidden harness</body></html>');

    try {
        const mode = input.mode as string;
        const payload: Record<string, unknown> = {
            ok: true,
            mode,
        };

        if (mode === 'ipc-dialog') {
            // 13. Normal export dialog IPC path (single PNG, multi PNG, multi JPEG, multi-page TIFF)
            const dialogDir = join(outDir, 'dialog');
            await mkdir(dialogDir, {recursive: true});
            const singleDoc = await openDocumentFromFile(input.policyFixturePath, {ownerWebContentsId: siblingWin.webContents.id});
            const multiDoc = await openDocumentFromFile(input.multiPageFixturePath, {ownerWebContentsId: siblingWin.webContents.id});
            const ipcContext = {
                sender: siblingWin.webContents,
                senderId: siblingWin.webContents.id,
                parentWindow: siblingWin,
            };
            let singlePngDialog: string[] = [];
            let multiPngDialog: string[] = [];
            let multiJpegDialog: string[] = [];
            let multiTiffDialog: string[] = [];
            try {
                process.env.EVB_E2E_SAVE_DIALOG_PATH = join(dialogDir, 'single.png');
                const res1 = await handlePdfExportImages(ipcContext, singleDoc.ref, undefined, 'req-single-png', 'pdf');
                singlePngDialog = res1.outputPaths ?? [];

                process.env.EVB_E2E_SAVE_DIALOG_PATH = join(dialogDir, 'multi.png');
                const res2 = await handlePdfExportImages(ipcContext, multiDoc.ref, undefined, 'req-multi-png', 'pdf');
                multiPngDialog = res2.outputPaths ?? [];

                process.env.EVB_E2E_SAVE_DIALOG_PATH = join(dialogDir, 'multi.jpg');
                const res3 = await handlePdfExportImages(ipcContext, multiDoc.ref, undefined, 'req-multi-jpg', 'pdf');
                multiJpegDialog = res3.outputPaths ?? [];

                process.env.EVB_E2E_SAVE_DIALOG_PATH = join(dialogDir, 'multi.tiff');
                const res4 = await handlePdfExportMultiPageTiff(ipcContext, multiDoc.ref, undefined, 'req-multi-tiff', 'pdf');
                multiTiffDialog = res4.outputPaths ?? (res4.outputPath ? [res4.outputPath] : []);
            } finally {
                delete process.env.EVB_E2E_SAVE_DIALOG_PATH;
                await cleanupWorkingCopy(singleDoc.ref, siblingWin.webContents.id).catch(() => undefined);
                await cleanupWorkingCopy(multiDoc.ref, siblingWin.webContents.id).catch(() => undefined);
            }

            payload.dialogExports = {
                singlePng: singlePngDialog,
                multiPng: multiPngDialog,
                multiJpeg: multiJpegDialog,
                multiPageTiff: multiTiffDialog,
            };
        } else if (mode === 'resilience-tiff-split') {
            // 10b. True second-window failure (26-page multi-page TIFF = 25 + 1 windows; window 2 page 26 encode fails -> window 1 rolled back, zero published files)
            const secondWindowDir = join(outDir, 'second-window-fail');
            await mkdir(secondWindowDir, {recursive: true});
            let secondWindowRejected = false;
            let convertCount = 0;
            onNextHostConvertAfter = async () => {
                convertCount += 1;
                if (convertCount === 26) {
                    throw new Error('Injected second-window TIFF encode failure');
                }
            };
            try {
                await exportPdfAsMultiPageTiff(input.splitTiffFixturePath, join(secondWindowDir, 'book.tiff'));
            } catch {
                secondWindowRejected = true;
            } finally {
                onNextHostConvertAfter = null;
            }
            const secondWindowPublished = (await readdir(secondWindowDir)).length;
            const secondWindowBrokerActive = countWorkingJobLeases(mainJobBroker.getSnapshot());

            // 11. Multi-window split multi-page TIFF (26 pages -> 25 + 1 => -part-001.tiff, -part-002.tiff)
            const splitTiffOutputs = await exportPdfAsMultiPageTiff(input.splitTiffFixturePath, join(outDir, 'split', 'book.tiff'));

            payload.secondWindowFailure = {
                rejected: secondWindowRejected,
                publishedFilesCount: secondWindowPublished,
                brokerActiveAfter: secondWindowBrokerActive,
            };
            payload.splitTiffOutputs = splitTiffOutputs;
        }

        // Verify all observed raster renderer PIDs exited cleanly (K1)
        let allExited = true;
        for (const r of observedRasterRenderers) {
            if (await isRecordedProcessRunning(r.pid, r.startTime, OWN_PROFILE)) {
                allExited = false;
            }
        }

        const snapshot = mainJobBroker.getSnapshot();
        payload.pdftoppmInvocations = pdftoppmInvocations;
        payload.nativeToolCommands = nativeToolCommands;
        payload.finalBrokerActive = countWorkingJobLeases(snapshot);
        payload.finalBrokerQueued = snapshot.queued;
        payload.allRasterRenderersExited = allExited;
        await writeFile(outputPath, JSON.stringify(payload, null, 2), 'utf8');
    } finally {
        if (!siblingWin.isDestroyed()) {
            siblingWin.destroy();
        }
    }
}

run()
    .then(() => {
        app.exit(0);
    })
    .catch((error) => {
        console.error('P2-09 hidden Electron harness failed:', error);
        app.exit(1);
    });
`;
}

interface IPreparedHarness {
    workRoot: string;
    oracleDir: string;
    outputsDir: string;
    appPath: string;
    command: string;
    baseArgs: string[];
    baseInput: Omit<IHarnessInput, 'mode' | 'outputDir'>;
}

let preparedHarness: IPreparedHarness | null = null;

async function ensureHarnessPrepared(): Promise<IPreparedHarness> {
    if (preparedHarness) {
        return preparedHarness;
    }
    const devkitTmp = join(REPO_ROOT, '.devkit', 'tmp');
    await mkdir(devkitTmp, { recursive: true });
    const workRootDir = await mkdtemp(join(devkitTmp, 'p209-image-export-'));
    const fixturesDir = join(workRootDir, 'fixtures');
    const outputsDir = join(workRootDir, 'outputs');
    const oracleDir = join(workRootDir, 'oracle');
    await Promise.all([mkdir(fixturesDir, { recursive: true }), mkdir(outputsDir, { recursive: true }), mkdir(oracleDir, { recursive: true })]);

    const multiPageFixturePath = join(fixturesDir, 'multi-page.pdf');
    const splitTiffFixturePath = join(fixturesDir, 'split-26-pages.pdf');

    await Promise.all([
        buildColoredMultiPageFixture(multiPageFixturePath, 3),
        buildColoredMultiPageFixture(splitTiffFixturePath, 26),
    ]);

    const harnessSourcePath = join(workRootDir, 'imageExportHarness.ts');
    const bundledHarnessPath = join(workRootDir, 'image-export-harness.mjs');
    await writeFile(harnessSourcePath, buildElectronHarnessSource(), 'utf8');

    const runNativeToolCommandPath = join(REPO_ROOT, 'electron', 'native-tools', 'runNativeToolCommand.ts');
    const runNativeCommandPath = join(REPO_ROOT, 'electron', 'native-tools', 'runNativeCommand.ts');
    const pdfRasterHostPath = join(REPO_ROOT, 'electron', 'pdf', 'pdfRasterHost.ts');
    const hostWasmClientPath = join(REPO_ROOT, 'electron', 'native-tools', 'pdfImageCombineHostClient.ts');
    const atomicReplacePath = join(REPO_ROOT, 'electron', 'utils', 'atomicReplace.ts');

    await copyBuiltImageCombineWorkers(REPO_ROOT, workRootDir);
    await esbuild.build({
        entryPoints: [harnessSourcePath],
        bundle: true,
        platform: 'node',
        format: 'esm',
        outfile: bundledHarnessPath,
        tsconfig: join(REPO_ROOT, 'tsconfig.base.json'),
        define: desktopWasmDefines(REPO_ROOT),
        external: ['electron'],
        plugins: [
            {
                name: 'observe-native-commands',
                setup(build) {
                    build.onResolve({ filter: /runNativeToolCommand(\.ts)?$/ }, (resolveArgs) => {
                        if (resolveArgs.namespace === 'observe-native-tool') {
                            return { path: runNativeToolCommandPath };
                        }
                        return { path: runNativeToolCommandPath, namespace: 'observe-native-tool' };
                    });
                    build.onLoad({ filter: /.*/, namespace: 'observe-native-tool' }, () => ({
                        contents: `
                            import * as actual from ${JSON.stringify(runNativeToolCommandPath)};
                            export * from ${JSON.stringify(runNativeToolCommandPath)};
                            export async function runNativeToolCommand(command, args, options) {
                                globalThis.__evbP209OnNativeCommand?.(command);
                                return actual.runNativeToolCommand(command, args, options);
                            }
                        `,
                        resolveDir: REPO_ROOT,
                        loader: 'js',
                    }));

                    build.onResolve({ filter: /runNativeCommand(\.ts)?$/ }, (resolveArgs) => {
                        if (resolveArgs.namespace === 'observe-native-cmd') {
                            return { path: runNativeCommandPath };
                        }
                        return { path: runNativeCommandPath, namespace: 'observe-native-cmd' };
                    });
                    build.onLoad({ filter: /.*/, namespace: 'observe-native-cmd' }, () => ({
                        contents: `
                            import * as actual from ${JSON.stringify(runNativeCommandPath)};
                            export * from ${JSON.stringify(runNativeCommandPath)};
                            export async function runNativeCommand(command, args, options) {
                                globalThis.__evbP209OnNativeCommand?.(command);
                                return actual.runNativeCommand(command, args, options);
                            }
                        `,
                        resolveDir: REPO_ROOT,
                        loader: 'js',
                    }));

                    build.onResolve({ filter: /pdfRasterHost(\.ts)?$/ }, (resolveArgs) => {
                        if (resolveArgs.namespace === 'observe-raster-host') {
                            return { path: pdfRasterHostPath };
                        }
                        return { path: pdfRasterHostPath, namespace: 'observe-raster-host' };
                    });
                    build.onLoad({ filter: /.*/, namespace: 'observe-raster-host' }, () => ({
                        contents: `
                            import * as actual from ${JSON.stringify(pdfRasterHostPath)};
                            export * from ${JSON.stringify(pdfRasterHostPath)};
                            export async function openPdfRasterJob(options) {
                                const wrappedOptions = {
                                    ...options,
                                    onRendererReady: (info) => {
                                        options?.onRendererReady?.(info);
                                        globalThis.__evbP209OnRasterRenderer?.(info.rendererPid, info.rendererStartTime);
                                        globalThis.__evbP209OnOpenRendererReady?.(info);
                                    },
                                };
                                const job = await actual.openPdfRasterJob(wrappedOptions);
                                globalThis.__evbP209OnRasterRenderer?.(job.rendererPid, job.rendererStartTime);
                                const origRenderPage = job.renderPage.bind(job);
                                return {
                                    ...job,
                                    renderPage: async (request) => {
                                        globalThis.__evbP209OnRenderPageEnter?.(request);
                                        return origRenderPage(request);
                                    },
                                };
                            }
                        `,
                        resolveDir: REPO_ROOT,
                        loader: 'js',
                    }));

                    build.onResolve({ filter: /pdfImageCombineHostClient(\.ts)?$/ }, (resolveArgs) => {
                        if (resolveArgs.namespace === 'observe-host-wasm') {
                            return { path: hostWasmClientPath };
                        }
                        return { path: hostWasmClientPath, namespace: 'observe-host-wasm' };
                    });
                    build.onLoad({ filter: /.*/, namespace: 'observe-host-wasm' }, () => ({
                        contents: `
                            import * as actual from ${JSON.stringify(hostWasmClientPath)};
                            export * from ${JSON.stringify(hostWasmClientPath)};
                            export async function runPdfImageCombineHostConvertImageInWorker(options) {
                                const wrappedOptions = {
                                    ...options,
                                    onTerminationProof: (proof) => {
                                        options?.onTerminationProof?.(proof);
                                        globalThis.__evbP209OnHostConvertWorkerLive?.(options);
                                    },
                                };
                                const result = await actual.runPdfImageCombineHostConvertImageInWorker(wrappedOptions);
                                await globalThis.__evbP209OnHostConvertAfter?.(options);
                                return result;
                            }
                        `,
                        resolveDir: REPO_ROOT,
                        loader: 'js',
                    }));

                    build.onResolve({ filter: /atomicReplace(\.ts)?$/ }, (resolveArgs) => {
                        if (resolveArgs.namespace === 'observe-atomic-replace') {
                            return { path: atomicReplacePath };
                        }
                        return { path: atomicReplacePath, namespace: 'observe-atomic-replace' };
                    });
                    build.onLoad({ filter: /.*/, namespace: 'observe-atomic-replace' }, () => ({
                        contents: `
                            import * as actual from ${JSON.stringify(atomicReplacePath)};
                            export * from ${JSON.stringify(atomicReplacePath)};
                            export async function atomicReplace(source, target) {
                                await actual.atomicReplace(source, target);
                                globalThis.__evbP209OnAtomicReplaceAfter?.(source, target);
                            }
                            export async function moveFileToMissingPath(source, target) {
                                await actual.moveFileToMissingPath(source, target);
                                globalThis.__evbP209OnMoveFileToMissingPathAfter?.(source, target);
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

    preparedHarness = {
        workRoot: workRootDir,
        oracleDir,
        outputsDir,
        appPath: appEntry.appPath,
        command,
        baseArgs,
        baseInput: {
            policyFixturePath: join(RASTER_FIXTURES_DIR, 'policy.pdf'),
            multiPageFixturePath,
            splitTiffFixturePath,
        },
    };
    return preparedHarness;
}

async function runHarnessSlice(mode: THarnessMode): Promise<IHarnessOutput> {
    const prep = await ensureHarnessPrepared();
    const sliceRoot = join(prep.workRoot, `slice-${mode}`);
    const sliceOutputDir = join(prep.outputsDir, mode);
    const appStateDir = join(sliceRoot, 'app-state');
    const userDataDir = join(sliceRoot, 'electron-user-data');
    const inputJsonPath = join(sliceRoot, 'harness-input.json');
    const outputJsonPath = join(sliceRoot, 'harness-output.json');
    await Promise.all([mkdir(sliceRoot, { recursive: true }), mkdir(sliceOutputDir, { recursive: true })]);
    const input: IHarnessInput = {
        ...prep.baseInput,
        mode,
        outputDir: sliceOutputDir,
    };
    await writeFile(inputJsonPath, JSON.stringify(input, null, 2), 'utf8');

    const pageOpsPath = resolveNativePageOpsPath();
    const hostCombineWasmPath = tryResolvePdfImageCombineHostWasmPath({ projectRoot: REPO_ROOT });
    const run = spawnSync(prep.command, [...prep.baseArgs, `--user-data-dir=${userDataDir}`, prep.appPath], {
        cwd: REPO_ROOT,
        env: {
            ...sanitizeElectronLaunchEnv(process.env),
            EVB_AUTOMATION_NO_FOCUS: '1',
            EVB_AUTOMATION_HIDE_WINDOW: '1',
            EVB_AUTOMATION_USER_DATA_DIR: userDataDir,
            EVB_APP_STATE_DIR: appStateDir,
            ...(pageOpsPath ? { EVB_PDF_PAGE_OPS_PATH: pageOpsPath } : {}),
            ...(hostCombineWasmPath ? { EVB_PDF_IMAGE_COMBINE_HOST_WASM_PATH: hostCombineWasmPath } : {}),
            EVB_P209_HARNESS_INPUT: inputJsonPath,
            EVB_P209_HARNESS_OUTPUT: outputJsonPath,
        },
        encoding: 'utf8',
        timeout: 120_000,
    });
    if (run.status !== 0 || run.error || !existsSync(outputJsonPath)) {
        throw new Error(
            `Hidden Electron Image Export harness (${mode}) failed (status=${run.status}, signal=${run.signal}, error=${run.error?.message ?? 'none'}):\nSTDOUT:\n${run.stdout}\nSTDERR:\n${run.stderr}`,
        );
    }
    return JSON.parse(readFileSync(outputJsonPath, 'utf8')) as IHarnessOutput;
}

beforeAll(async () => {
    await ensureHarnessPrepared();
});

afterAll(async () => {
    if (preparedHarness?.workRoot) {
        await rm(preparedHarness.workRoot, { recursive: true, force: true }).catch(() => undefined);
    }
});

function expectSliceClean(result: IHarnessOutput) {
    expect(result.ok).toBe(true);
    expect(result.pdftoppmInvocations).toBe(0);
    expect(result.nativeToolCommands).not.toContain('pdftoppm');
    expect(result.finalBrokerActive).toBe(0);
    expect(result.finalBrokerQueued).toBe(0);
    expect(result.allRasterRenderersExited).toBe(true);
}

describe('P2-09 hidden-Electron IPC export dialog', () => {
    let sliceResult: IHarnessOutput;

    beforeAll(async () => {
        sliceResult = await runHarnessSlice('ipc-dialog');
    });

    it('completes single and multi-page PNG, JPEG, and multi-page TIFF through the normal IPC export dialog with 0 pdftoppm calls', async () => {
        expectSliceClean(sliceResult);
        const dialogExports = sliceResult.dialogExports!;
        expect(dialogExports.singlePng).toHaveLength(1);
        expect(dialogExports.multiPng).toHaveLength(3);
        expect(dialogExports.multiJpeg).toHaveLength(3);
        expect(dialogExports.multiPageTiff).toHaveLength(1);

        for (const p of [
            ...dialogExports.singlePng,
            ...dialogExports.multiPng,
            ...dialogExports.multiJpeg,
            ...dialogExports.multiPageTiff,
        ]) {
            expect(existsSync(p)).toBe(true);
        }
        const multiTiffIfds = decodeTiff(new Uint8Array(await readFile(dialogExports.multiPageTiff[0]!)));
        expect(multiTiffIfds).toHaveLength(3);
        expect(sliceResult.pdftoppmInvocations).toBe(0);
    });
});

describe('P2-09 hidden-Electron second-window failure rollback and classic-TIFF split', () => {
    let sliceResult: IHarnessOutput;

    beforeAll(async () => {
        sliceResult = await runHarnessSlice('resilience-tiff-split');
    });

    it('handles second-window failure rollback and 26-page TIFF split cleanly', async () => {
        expectSliceClean(sliceResult);
        // Second-window failure rolls back window 1 and leaves zero published files, broker at 0
        expect(sliceResult.secondWindowFailure).toEqual({
            rejected: true,
            publishedFilesCount: 0,
            brokerActiveAfter: 0,
        });

        // 26-page multi-page TIFF splits deterministically across 25-page window boundary
        expect(sliceResult.splitTiffOutputs!).toHaveLength(2);
        expect(sliceResult.splitTiffOutputs![0]).toMatch(/-part-001\.tiff$/u);
        expect(sliceResult.splitTiffOutputs![1]).toMatch(/-part-002\.tiff$/u);
        expect(decodeTiff(new Uint8Array(await readFile(sliceResult.splitTiffOutputs![0]!)))).toHaveLength(25);
        expect(decodeTiff(new Uint8Array(await readFile(sliceResult.splitTiffOutputs![1]!)))).toHaveLength(1);
    });
});
