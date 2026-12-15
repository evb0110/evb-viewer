// Bundled by pdfTextPackagedAsar.test.ts into `<Resources>/app.asar/dist-electron/`
// and run there by the repository's Electron binary as Node
// (ELECTRON_RUN_AS_NODE=1) from an empty or `/` working directory. The bundle
// aliases `electron` to a stub whose app reports `isPackaged: true`, so this
// process plays the packaged main process: the real PageOps path resolver
// locates the staged `evb-pdf-page-ops.wasm` inside `app.asar.unpacked`, and
// the real search/OCR code drives the unpacked `pdf-text` worker bundle
// through an injected hosted lane transport with zero PDF.js assets packaged.
import { EventEmitter } from 'node:events';
import { mkdtemp, readFile, rm, writeFile } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import { dirname, join } from 'node:path';
import { fileURLToPath } from 'node:url';
import { Worker } from 'node:worker_threads';
import { resolveNativePageOpsPath } from '@electron/features/page-ops/public/nativePageOpsPath';
import {
    extractPdfAppendedPageTextBoxes,
    probePdfOcrPageBatches,
    setPdfTextLaneFactoryForTests,
    streamPdfWorkerPageTexts,
} from '@electron/features/search/pdfPageTexts';
import type { IDesktopEngineLane, IDesktopEngineLaneReadyInfo } from '@electron/utils/desktopEngineHostClient';
import { getErrorMessage } from '@electron/utils/error';
import { resolveUnpackedWorkerPath, runResultWorkerTask } from '@electron/utils/workerTask';
import { WORKER_BUNDLES_BY_ID } from '@electron-worker-bundles/electronWorkerBundles.js';

interface IHarnessInput {
    resourcesPath: string;
    outputPath: string;
    textPdfPath?: string;
    cjkPdfPath?: string;
    cmapPdfPath?: string;
    rtlPdfPath?: string;
    runNegativeControls?: boolean;
}

interface IHarnessPage {
    pageNumber: number;
    text: string;
}

function createPackagedPdfTextLane(
    workerPath: string,
    workerData: Record<string, unknown>,
    resourceLimits?: {
        maxYoungGenerationSizeMb?: number | undefined;
        maxOldGenerationSizeMb?: number | undefined;
        codeRangeSizeMb?: number | undefined;
        stackSizeMb?: number | undefined;
    },
): IDesktopEngineLane {
    const emitter = new EventEmitter();
    const readyDeferred = Promise.withResolvers<IDesktopEngineLaneReadyInfo>();
    const exitDeferred = Promise.withResolvers<number>();
    void readyDeferred.promise.catch(() => undefined);
    let exited = false;
    let failure: Error | undefined;
    const worker = new Worker(workerPath, {
        workerData,
        ...(resourceLimits !== undefined ? { resourceLimits } : {}),
    });
    worker.once('online', () => readyDeferred.resolve({}));
    worker.on('message', (payload: unknown) => emitter.emit('message', payload, {}));
    worker.on('error', (error: Error) => {
        failure ??= error;
        readyDeferred.reject(error);
        if (emitter.listenerCount('error') > 0) {
            emitter.emit('error', error);
        }
    });
    worker.once('exit', (code: number) => {
        exited = true;
        exitDeferred.resolve(code);
        emitter.emit('exit', code);
    });
    return Object.assign(emitter, {
        id: 1,
        family: 'page-ops' as const,
        kind: 'pdf-text' as const,
        ready: readyDeferred.promise,
        get failure() {
            return failure;
        },
        get exited() {
            return exited;
        },
        exitProof: exitDeferred.promise,
        postMessage(message: unknown) {
            worker.postMessage(message);
        },
        cancel() {
            // One-shot worker uses terminate on cancel/timeout.
        },
        terminate() {
            return worker.terminate().then(() => exitDeferred.promise);
        },
    });
}

async function readPages(pdfPath: string): Promise<IHarnessPage[]> {
    const pages: IHarnessPage[] = [];
    for await (const page of streamPdfWorkerPageTexts(pdfPath, {}, undefined, { purpose: 'catalog' })) {
        pages.push({ pageNumber: page.pageNumber, text: page.text });
    }
    return pages;
}

async function captureWorkerError(workerPath: string, workerData: Record<string, unknown>) {
    try {
        await runResultWorkerTask({
            workerPath,
            workerData,
            invalidPayloadMessage: 'PDF text worker returned an invalid payload',
            createWorkerExitError: (code) => new Error(`PDF text worker exited with code ${code}`),
            onProgressMessage: (message) =>
                typeof message === 'object' && message !== null && 'type' in message && message.type === 'progress',
        });
        return null;
    } catch (error) {
        return getErrorMessage(error);
    }
}

async function run() {
    const inputPath = process.argv[2];
    if (!inputPath) {
        throw new Error('Usage: pdf-text-packaged-asar-harness.mjs <input.json>');
    }
    const input = JSON.parse(await readFile(inputPath, 'utf8')) as IHarnessInput;
    // Electron sets this to its own Resources folder; the fixture archive stands in for the app's.
    Object.defineProperty(process, 'resourcesPath', { value: input.resourcesPath, configurable: true, writable: true });
    const bundleDir = dirname(fileURLToPath(import.meta.url));
    const observedPdfjsAssetRoots: unknown[] = [];
    const report: Record<string, unknown> = {
        cwd: process.cwd(),
        bundleDir,
        observedPdfjsAssetRoots,
    };
    let errorScratchDir: string | null = null;
    try {
        const pageOpsWasmPath = resolveNativePageOpsPath();
        report.pageOpsWasmPath = pageOpsWasmPath;
        // The same lookup search uses for its worker: the bundle sits inside app.asar.
        const workerPath = resolveUnpackedWorkerPath(bundleDir, WORKER_BUNDLES_BY_ID['pdf-text'].fileName);
        report.workerPath = workerPath;

        setPdfTextLaneFactoryForTests((start) => {
            const workerData = start.workerData ?? {};
            if ('pdfjsAssetRoot' in workerData) {
                observedPdfjsAssetRoots.push(workerData.pdfjsAssetRoot);
            }
            return createPackagedPdfTextLane(workerPath, workerData, start.resourceLimits);
        });

        if (input.textPdfPath) {
            report.textPages = await readPages(input.textPdfPath);
            const warnings: string[] = [];
            const probe = await probePdfOcrPageBatches({
                pdfPath: input.textPdfPath,
                batches: [{ firstPage: 1, lastPage: 1 }],
                timeoutMs: 60_000,
                maxOutputBytes: 1024 * 1024,
                signal: new AbortController().signal,
                onWarning: (message) => warnings.push(message),
            });
            report.probe = { entries: [...probe.entries()], warnings };
            const boxes = await extractPdfAppendedPageTextBoxes({
                pdfPath: input.textPdfPath,
                increment: new Uint8Array(0),
                pageNumbers: [1],
            });
            report.appendedBoxCount = boxes.get(1)?.length ?? 0;

            if (input.runNegativeControls) {
                errorScratchDir = await mkdtemp(join(tmpdir(), 'evb-pdf-text-asar-err-'));
                const missingWasmPath = join(errorScratchDir, 'missing-evb-pdf-page-ops.wasm');
                const corruptWasmPath = join(errorScratchDir, 'corrupt-evb-pdf-page-ops.wasm');
                await writeFile(corruptWasmPath, Buffer.from('corrupt wasm payload', 'utf8'));

                // Explicit module/integrity errors the worker must reject rather than bypass.
                report.missingModulePathError = await captureWorkerError(workerPath, {
                    op: 'extract-pages',
                    pdfPath: input.textPdfPath,
                    pageOpsWasmPath: missingWasmPath,
                    outputPath: join(errorScratchDir, 'missing-module.bin'),
                    purpose: 'catalog',
                });
                report.corruptModulePathError = await captureWorkerError(workerPath, {
                    op: 'extract-pages',
                    pdfPath: input.textPdfPath,
                    pageOpsWasmPath: corruptWasmPath,
                    outputPath: join(errorScratchDir, 'corrupt-module.bin'),
                    purpose: 'catalog',
                });
                report.wrongShaPinError = await captureWorkerError(workerPath, {
                    op: 'extract-pages',
                    pdfPath: input.textPdfPath,
                    ...(pageOpsWasmPath === null ? {} : { pageOpsWasmPath }),
                    pageOpsWasmSha256: '0'.repeat(64),
                    outputPath: join(errorScratchDir, 'bad-sha.bin'),
                    purpose: 'catalog',
                });
            }
        }
        if (input.cjkPdfPath) {
            report.cjkPages = await readPages(input.cjkPdfPath);
        }
        if (input.cmapPdfPath) {
            report.cmapPages = await readPages(input.cmapPdfPath);
        }
        if (input.rtlPdfPath) {
            report.rtlPages = await readPages(input.rtlPdfPath);
        }
    } catch (error) {
        report.error = getErrorMessage(error);
    } finally {
        setPdfTextLaneFactoryForTests(null);
        if (errorScratchDir !== null) {
            await rm(errorScratchDir, { recursive: true, force: true }).catch(() => undefined);
        }
    }
    await writeFile(input.outputPath, JSON.stringify(report));
}

await run();
