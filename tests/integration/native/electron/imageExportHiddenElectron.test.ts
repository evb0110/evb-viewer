import { spawnSync } from 'node:child_process';
import { existsSync, readFileSync } from 'node:fs';
import { mkdir, mkdtemp, readFile, rm, writeFile } from 'node:fs/promises';
import { join } from 'node:path';
import esbuild from 'esbuild';
import { PDFDocument, rgb } from 'pdf-lib';
import { decodeTiff } from '@scripts/lib/raster-io-codec.mjs';
import { afterAll, beforeAll, describe, expect, it } from 'vitest';

import {
    buildElectronExecutablePath,
    prepareAutomationAppEntry,
    prepareSharedMacOSHiddenAppBundle,
    sanitizeElectronLaunchEnv,
} from '@scripts/electron-run/electronRunLaunchConfig';

const REPO_ROOT = join(import.meta.dirname, '..', '..', '..', '..');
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
    allEngineChildrenExited: boolean;
    secondWindowFailure?: {
        rejected: boolean;
        secondPartReached: boolean;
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
import {openDocumentFromFile, cleanupWorkingCopy} from '@electron/file-access/documentStore';
import {shutdownDesktopEngine} from '@electron/engine';
import {exportPdfAsMultiPageTiff} from '@electron/features/image-export/main/export';
import {handlePdfExportImages, handlePdfExportMultiPageTiff} from '@electron/features/image-export/main/ipc';

const inputPath = process.env.EVB_P209_HARNESS_INPUT!;
const outputPath = process.env.EVB_P209_HARNESS_OUTPUT!;

let pdftoppmInvocations = 0;
const nativeToolCommands: string[] = [];
const engineChildren = new Set<number>();
(globalThis as Record<string, unknown>).__evbObserveChild = (command: string, child: import('node:child_process').ChildProcess) => {
    const base = basename(command).replace(/\\.exe$/iu, '').toLowerCase();
    nativeToolCommands.push(base);
    if (base === 'pdftoppm') pdftoppmInvocations += 1;
    if (child.pid) {
        engineChildren.add(child.pid);
        child.once('close', () => engineChildren.delete(child.pid!));
    }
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

    // Keep one hidden sibling BrowserWindow alive to drive IPC dialog flow.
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
            // Force failure while installing the second range, after the first part was published.
            const secondWindowDir = join(outDir, 'second-window-fail');
            await mkdir(secondWindowDir, {recursive: true});
            let secondWindowRejected = false;
            try {
                Reflect.set(globalThis, '__evbTestTiffPartLimit', 8192);
                await exportPdfAsMultiPageTiff(input.splitTiffFixturePath, join(secondWindowDir, 'book.tiff'));
            } catch {
                secondWindowRejected = true;
            } finally {
                Reflect.deleteProperty(globalThis, '__evbTestTiffPartLimit');
            }
            const secondWindowPublished = (await readdir(secondWindowDir)).length;
            const secondWindowBrokerActive = countWorkingJobLeases(mainJobBroker.getSnapshot());

            // Without the injected byte budget all 26 pages fit one TIFF.
            const splitTiffOutputs = await exportPdfAsMultiPageTiff(input.splitTiffFixturePath, join(outDir, 'split', 'book.tiff'));

            payload.secondWindowFailure = {
                rejected: secondWindowRejected,
                secondPartReached: Reflect.get(globalThis, '__evbTestTiffPart2Reached') === true,
                publishedFilesCount: secondWindowPublished,
                brokerActiveAfter: secondWindowBrokerActive,
            };
            payload.splitTiffOutputs = splitTiffOutputs;
        }

        await shutdownDesktopEngine();
        const snapshot = mainJobBroker.getSnapshot();
        payload.pdftoppmInvocations = pdftoppmInvocations;
        payload.nativeToolCommands = nativeToolCommands;
        payload.finalBrokerActive = countWorkingJobLeases(snapshot);
        payload.finalBrokerQueued = snapshot.queued;
        payload.allEngineChildrenExited = engineChildren.size === 0;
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
    await Promise.all([mkdir(fixturesDir, { recursive: true }), mkdir(outputsDir, { recursive: true })]);

    const multiPageFixturePath = join(fixturesDir, 'multi-page.pdf');
    const splitTiffFixturePath = join(fixturesDir, 'split-26-pages.pdf');

    await Promise.all([
        buildColoredMultiPageFixture(multiPageFixturePath, 3),
        buildColoredMultiPageFixture(splitTiffFixturePath, 26),
    ]);

    const harnessSourcePath = join(workRootDir, 'imageExportHarness.ts');
    const bundledHarnessPath = join(workRootDir, 'image-export-harness.mjs');
    await writeFile(harnessSourcePath, buildElectronHarnessSource(), 'utf8');

    const childPath = join(REPO_ROOT, 'electron', 'utils', 'nativeChildProcess.ts');
    const atomicReplacePath = join(REPO_ROOT, 'electron', 'utils', 'atomicReplace.ts');
    const enginePath = join(REPO_ROOT, 'electron', 'engine.ts');

    await esbuild.build({
        entryPoints: [harnessSourcePath],
        bundle: true,
        platform: 'node',
        format: 'esm',
        outfile: bundledHarnessPath,
        tsconfig: join(REPO_ROOT, 'tsconfig.base.json'),
        external: ['electron'],
        plugins: [
            {
                name: 'observe-native-commands',
                setup(build) {
                    build.onResolve({ filter: /nativeChildProcess(\.ts)?$/ }, (args) =>
                        args.namespace === 'observe-child' ? { path: childPath } : { path: childPath, namespace: 'observe-child' },
                    );
                    build.onLoad({ filter: /.*/, namespace: 'observe-child' }, () => ({
                        contents: `
                            import * as actual from ${JSON.stringify(childPath)};
                            export * from ${JSON.stringify(childPath)};
                            export function spawnNativeChildProcess(...args) {
                                const child = actual.spawnNativeChildProcess(...args);
                                globalThis.__evbObserveChild(args[0], child);
                                return child;
                            }
                        `,
                        resolveDir: REPO_ROOT,
                        loader: 'js',
                    }));
                    build.onResolve({ filter: /^@electron\/engine$/ }, () => ({
                        path: enginePath,
                        namespace: 'observe-export-engine',
                    }));
                    build.onLoad({ filter: /.*/, namespace: 'observe-export-engine' }, () => ({
                        contents: `
                            import * as actual from ${JSON.stringify(enginePath)};
                            export * from ${JSON.stringify(enginePath)};
                            export function runDesktopEngine(job, ...args) {
                                const limit = Reflect.get(globalThis, '__evbTestTiffPartLimit');
                                if (limit && job.kind === 'image-export' && job.options.format === 'multipage-tiff') {
                                    job = { ...job, options: { ...job.options, maxPartBytes: limit } };
                                }
                                return actual.runDesktopEngine(job, ...args);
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
                            export async function moveFileToMissingPath(source, target) {
                                if (target.includes('second-window-fail') && target.endsWith('-part-002.tiff')) {
                                    Reflect.set(globalThis, '__evbTestTiffPart2Reached', true);
                                    throw new Error('Injected second part publication failure');
                                }
                                await actual.moveFileToMissingPath(source, target);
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

    const run = spawnSync(prep.command, [...prep.baseArgs, `--user-data-dir=${userDataDir}`, prep.appPath], {
        cwd: REPO_ROOT,
        env: {
            ...sanitizeElectronLaunchEnv(process.env),
            EVB_AUTOMATION_NO_FOCUS: '1',
            EVB_AUTOMATION_HIDE_WINDOW: '1',
            EVB_AUTOMATION_USER_DATA_DIR: userDataDir,
            EVB_APP_STATE_DIR: appStateDir,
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
    expect(result.nativeToolCommands).toContain('evb-engine');
    expect(result.finalBrokerActive).toBe(0);
    expect(result.finalBrokerQueued).toBe(0);
    expect(result.allEngineChildrenExited).toBe(true);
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
        for (const [index, frame] of multiTiffIfds.entries()) {
            expect(frame).toMatchObject({ width: 300, height: 300, xResolution: 300, yResolution: 300, resolutionUnit: 2 });
            expect(frame.rgba[index]).toBeGreaterThan(190);
            expect(frame.rgba[(index + 1) % 3]).toBeLessThan(50);
        }
        expect(sliceResult.pdftoppmInvocations).toBe(0);
    });
});

describe('P2-09 hidden-Electron second-window failure rollback and classic-TIFF split', () => {
    let sliceResult: IHarnessOutput;

    beforeAll(async () => {
        sliceResult = await runHarnessSlice('resilience-tiff-split');
    });

    it('rolls back a byte-limited TIFF split and normally keeps all 26 pages together', async () => {
        expectSliceClean(sliceResult);
        // Second-window failure rolls back window 1 and leaves zero published files, broker at 0
        expect(sliceResult.secondWindowFailure).toEqual({
            rejected: true,
            secondPartReached: true,
            publishedFilesCount: 0,
            brokerActiveAfter: 0,
        });

        // All 26 pages fit in one normal Classic TIFF.
        expect(sliceResult.splitTiffOutputs!).toHaveLength(1);
        expect(sliceResult.splitTiffOutputs![0]).toMatch(/book\.tiff$/u);
        expect(decodeTiff(new Uint8Array(await readFile(sliceResult.splitTiffOutputs![0]!)))).toHaveLength(26);
    });
});
