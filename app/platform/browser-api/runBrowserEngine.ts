import { isInstalledAndroidApp } from '@app/platform/androidShell';
import { opfsFileHandle } from '@app/platform/browser/opfsFileHandle';
import { handlePrecompiledWasmModuleMessage, postPrecompiledWasmModules } from '@app/platform/browser/loadWasmWithDeadline';
import { browserWasmPath } from '@app/platform/browser/browserWasmAssets';
import { engineError, type IEngineOptions, type IEngineResult } from '@contracts/engine';
import type { Job, PdfOptions } from '@contracts/engine.generated';
import type { IEngineWorkerRequest, TEngineWorkerReply } from './engine.worker';
import { stopPrefetchingBrowserPdfOpenEngines } from './warmBrowserPdfOpenEngines';

interface IBrowserOptions extends IEngineOptions {
    /** A new private stage in the browser document store. */
    outputPath?: string | undefined;
}

const ENGINE_STAGE_DIR = 'engine-stage';
const ENGINE_WORKER_IDLE_TTL_MS = 15_000;
const stageLockName = (name: string) => `evb-engine-stage:${name}`;
const POOLED_VIEWER_PDF_OPERATIONS: ReadonlySet<PdfOptions['operation']> = new Set([
    'readViewerData',
    'readPageDisplayList',
    'decodePageImageFile',
    'readViewerSlice',
    'getPageGeometry',
    'readPageSizes',
    'readCatalog',
    'appendAdmission',
    'conformance',
    'parseAnnotationsToSink',
    'ocrTextVisibility',
]);

let pooledWorker: Worker | null = null;
let pooledWorkerCtor: typeof Worker | null = null;
let pooledIdleTimer: ReturnType<typeof setTimeout> | null = null;

function isPoolableViewerJob(job: Job, options: IBrowserOptions): boolean {
    return !options.outputPath && job.kind === 'pdf-operation' && POOLED_VIEWER_PDF_OPERATIONS.has(job.options.operation);
}

function clearPooledIdleTimer() {
    if (pooledIdleTimer !== null) {
        clearTimeout(pooledIdleTimer);
        pooledIdleTimer = null;
    }
}

function disposePooledWorker() {
    clearPooledIdleTimer();
    const worker = pooledWorker;
    if (worker !== null) {
        pooledWorker = null;
        pooledWorkerCtor = null;
        worker.onmessage = null;
        worker.onerror = null;
        worker.onmessageerror = null;
        worker.terminate();
    }
}

function schedulePooledWorkerIdleDisposal() {
    clearPooledIdleTimer();
    pooledIdleTimer = setTimeout(() => {
        pooledIdleTimer = null;
        if (!workerBusy) {
            disposePooledWorker();
        }
    }, ENGINE_WORKER_IDLE_TTL_MS);
}

if (typeof window !== 'undefined' && typeof window.addEventListener === 'function') {
    window.addEventListener('pagehide', disposePooledWorker);
}

type TMovableOpfsFileHandle = FileSystemFileHandle & {
    move?: (destinationDirectory: FileSystemDirectoryHandle, newName: string) => Promise<void>;
};

type TKeyedDirectoryHandle = FileSystemDirectoryHandle & {
    keys(): AsyncIterable<string>;
};

function withStageLock<T>(stageName: string, run: () => Promise<T>): Promise<T> {
    if (typeof navigator === 'undefined' || !navigator.locks) {
        return run();
    }
    return navigator.locks.request(stageLockName(stageName), run);
}

async function opfsParentDirectory(path: string) {
    const segments = path.split('/');
    let dir = await navigator.storage.getDirectory();
    for (const name of segments.slice(0, -1)) {
        dir = await dir.getDirectoryHandle(name);
    }
    return { dir, name: segments.at(-1)! };
}

async function sweepEngineStage() {
    if (typeof navigator === 'undefined' || !navigator.storage?.getDirectory) {
        return;
    }
    let stageDir: FileSystemDirectoryHandle;
    try {
        stageDir = await (await navigator.storage.getDirectory()).getDirectoryHandle(ENGINE_STAGE_DIR);
    } catch {
        return;
    }
    for await (const name of (stageDir as TKeyedDirectoryHandle).keys()) {
        const drop = () => stageDir.removeEntry(name).catch(() => undefined);
        if (navigator.locks) {
            await navigator.locks
                .request(stageLockName(name), { ifAvailable: true }, (lock) => (lock ? drop() : undefined))
                .catch(() => undefined);
        } else {
            await drop();
        }
    }
}

async function removeStageFile(stageName: string) {
    try {
        const stageDir = await (await navigator.storage.getDirectory()).getDirectoryHandle(ENGINE_STAGE_DIR);
        await stageDir.removeEntry(stageName);
    } catch {
        // Already moved or removed.
    }
}

async function publishStage(stageName: string, outputPath: string, signal?: AbortSignal) {
    signal?.throwIfAborted();
    const stageDir = await (await navigator.storage.getDirectory()).getDirectoryHandle(ENGINE_STAGE_DIR);
    const stageHandle: TMovableOpfsFileHandle = await stageDir.getFileHandle(stageName);
    const { dir, name } = await opfsParentDirectory(outputPath);
    if (typeof stageHandle.move === 'function') {
        try {
            await stageHandle.move(dir, name);
            return;
        } catch (error) {
            // Older Android WebViews deny FileSystemFileHandle.move even on OPFS; stream instead.
            if (!(error instanceof DOMException && error.name === 'NotAllowedError')) {
                throw error;
            }
        }
    }
    const target = await dir.getFileHandle(name, { create: true });
    await (await stageHandle.getFile()).stream().pipeTo(await target.createWritable(), signal ? { signal } : {});
    await stageDir.removeEntry(stageName).catch(() => undefined);
}

async function runWorker(job: Job, inputs: readonly Blob[], options: IBrowserOptions) {
    options.signal?.throwIfAborted();
    const stageName = options.outputPath ? crypto.randomUUID() : undefined;
    const reuseWorker = isPoolableViewerJob(job, options);
    const execute = async () => {
        if (stageName) {
            await sweepEngineStage();
            options.signal?.throwIfAborted();
        }
        stopPrefetchingBrowserPdfOpenEngines();
        clearPooledIdleTimer();
        let worker: Worker;
        let freshWorker = true;
        if (reuseWorker) {
            if (pooledWorker !== null && pooledWorkerCtor === Worker) {
                worker = pooledWorker;
                freshWorker = false;
            } else {
                disposePooledWorker();
                worker = new Worker(new URL('./engine.worker.ts', import.meta.url), { type: 'module', name: 'Document engine' });
                pooledWorker = worker;
                pooledWorkerCtor = Worker;
            }
        } else {
            // Keep one WASM address space at a time before launching a one-shot job.
            disposePooledWorker();
            worker = new Worker(new URL('./engine.worker.ts', import.meta.url), { type: 'module', name: 'Document engine' });
        }
        const ports: MessagePort[] = [];
        const { promise, resolve, reject } = Promise.withResolvers<{
            output: Blob | null;
            report: IEngineResult<Job['kind'], Blob>['report'];
            staged: boolean;
        }>();
        let workerHealthy = false;
        const abort = () => reject(options.signal?.reason);
        options.signal?.addEventListener('abort', abort, { once: true });
        let settled: { output: Blob | null; report: IEngineResult<Job['kind'], Blob>['report']; staged: boolean };
        try {
            worker.onerror = (event) => reject(new Error(event.message || 'The document engine stopped'));
            worker.onmessageerror = () => reject(new Error('Could not read the document engine response'));
            worker.onmessage = ({ data }: MessageEvent<TEngineWorkerReply>) => {
                if (handlePrecompiledWasmModuleMessage(data)) {
                    return;
                }
                if (data.type === 'thread') {
                    ports.push(data.port);
                    data.port.onmessage = (fault: MessageEvent<string>) => reject(new Error(fault.data));
                } else if (data.type === 'error') {
                    workerHealthy = true;
                    reject(
                        data.code === 'storage-full'
                            ? new DOMException(data.message, 'QuotaExceededError')
                            : data.code === 'NotReadableError'
                              ? new DOMException(data.message, 'NotReadableError')
                              : engineError(data),
                    );
                } else if (data.type === 'progress') {
                    options.onProgress?.(data.completed, data.total);
                } else {
                    workerHealthy = true;
                    resolve({ output: data.output, report: data.result.report, staged: data.staged === true });
                }
            };
            const allowThreads = !reuseWorker && !isInstalledAndroidApp();
            if (freshWorker) {
                const preloadPaths =
                    allowThreads && job.kind.startsWith('scan-')
                        ? [browserWasmPath('evb-engine.wasm'), browserWasmPath('evb-engine-threads.wasm')]
                        : [browserWasmPath('evb-engine.wasm')];
                postPrecompiledWasmModules(worker, preloadPaths);
            }
            worker.postMessage({
                job,
                inputs,
                scratch: options.scratch ?? '',
                ...(allowThreads ? {} : { allowThreads: false }),
                ...(reuseWorker ? { keepAlive: true } : {}),
                ...(options.outputPath && stageName ? { output: { path: options.outputPath, stageDir: ENGINE_STAGE_DIR, stageName } } : {}),
            } satisfies IEngineWorkerRequest);
            settled = await promise;
        } finally {
            options.signal?.removeEventListener('abort', abort);
            for (const port of ports) {
                port.close();
            }
            if (!reuseWorker) {
                worker.terminate();
            } else if (!workerHealthy || pooledWorker !== worker) {
                disposePooledWorker();
            } else {
                worker.onmessage = null;
                worker.onerror = null;
                worker.onmessageerror = null;
                if (engineQueue.length === 0) {
                    schedulePooledWorkerIdleDisposal();
                }
            }
        }
        if (settled.staged && options.outputPath && stageName) {
            try {
                await publishStage(stageName, options.outputPath, options.signal);
            } catch (error) {
                await removeStageFile(stageName);
                throw error;
            }
        }
        return { output: settled.output, report: settled.report };
    };
    return stageName ? withStageLock(stageName, execute) : execute();
}

// The Android service owns jobs that can outlive the Activity. Interactive PDF
// work still uses the local worker and does not block on background processing.
const androidJobs: readonly string[] = ['images-to-pdf', 'optimize', 'scan-detect', 'scan-convert', 'djvu-to-pdf', 'ocr'];

async function runService(job: Exclude<Job, { kind: 'fingerprint' }>, inputs: readonly Blob[], options: IBrowserOptions) {
    const { runAndroidEngine } = await import('@app/platform/android/androidEngine');
    const outputPath = options.outputPath;
    if (!outputPath) {
        return runAndroidEngine(job, inputs, options);
    }
    const result = await runAndroidEngine(job, inputs, {
        ...options,
        async accept(output) {
            options.signal?.throwIfAborted();
            const file = await opfsFileHandle(outputPath, true);
            await output.stream().pipeTo(await file.createWritable(), options.signal ? { signal: options.signal } : {});
        },
    });
    return { report: result.report, output: null };
}

// WebAssembly address space belongs to one document operation at a time.
let workerBusy = false;
const engineQueue: Array<() => void> = [];

function releaseEngineTurn() {
    const next = engineQueue.shift();
    if (next) {
        next();
    } else {
        workerBusy = false;
    }
}

function acquireEngineTurn(signal?: AbortSignal): Promise<void> {
    signal?.throwIfAborted();
    if (!workerBusy) {
        workerBusy = true;
        return Promise.resolve();
    }
    return new Promise<void>((resolve, reject) => {
        const onAbort = () => {
            const index = engineQueue.indexOf(grant);
            if (index >= 0) {
                engineQueue.splice(index, 1);
            }
            reject(signal?.reason);
        };
        const grant = () => {
            signal?.removeEventListener('abort', onAbort);
            resolve();
        };
        engineQueue.push(grant);
        signal?.addEventListener('abort', onAbort, { once: true });
    });
}

export function runBrowserEngine<K extends Job['kind']>(
    job: { kind: K } & Extract<Job, { kind: K }>,
    inputs: readonly Blob[],
    options?: IBrowserOptions,
): Promise<IEngineResult<K, Blob>>;
export async function runBrowserEngine(job: Job, inputs: readonly Blob[], options: IBrowserOptions = {}) {
    // A cancelled request must not wait behind a long job. Check again when its worker starts.
    options.signal?.throwIfAborted();
    if (
        isInstalledAndroidApp() &&
        'options' in job &&
        androidJobs.includes(job.kind) &&
        !(job.kind === 'ocr' && job.options.selectOnly) &&
        !(job.kind === 'scan-convert' && (job.options.preview !== undefined || job.options.calibrate === true))
    ) {
        return runService(job, inputs, options);
    }
    await acquireEngineTurn(options.signal);
    try {
        options.signal?.throwIfAborted();
        return await runWorker(job, inputs, options);
    } finally {
        releaseEngineTurn();
    }
}
