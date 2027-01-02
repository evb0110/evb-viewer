import { isInstalledAndroidApp } from '@app/platform/androidShell';
import { opfsFileHandle } from '@app/platform/browser/opfsFileHandle';
import { handlePrecompiledWasmModuleMessage, postPrecompiledWasmModules } from '@app/platform/browser/loadWasmWithDeadline';
import { browserWasmPath } from '@app/platform/browser/browserWasmAssets';
import {
    BrowserWorkerClient,
    BrowserWorkerRequestOwner,
    resolveInteractiveWorkerPoolSize,
} from '@app/platform/browser-api/browserWorkerClient';
import { readBrowserEngineSourceCacheKey, registerTransferredEngineBlobBytes } from '@app/platform/browser-api/browserEngineBlobMetadata';
import { awaitWithAbort } from '@app/utils/asyncHelpers';
import { assertNever } from '@contracts/assertNever';
import { engineError, type IEngineOptions, type IEngineResult } from '@contracts/engine';
import type { Job, PdfOptions } from '@contracts/engine.generated';
import * as v from 'valibot';
import type { IEngineWorkerRequest, TEngineWorkerReply } from './engine.worker';
import { stopPrefetchingBrowserPdfOpenEngines } from './warmBrowserPdfOpenEngines';

interface IBrowserOptions extends IEngineOptions {
    /** A new private stage in the browser document store. */
    outputPath?: string | undefined;
    /** Asks a host that keeps finished results to keep this one until `hold` is released. */
    hold?: boolean | undefined;
    onCheckpoint?: ((page: number, blob: Blob) => void) | undefined;
}

const ENGINE_STAGE_DIR = 'engine-stage';
const INTERACTIVE_WORKER_IDLE_TTL_MS = 45_000;
const stageLockName = (name: string) => `evb-engine-stage:${name}`;

const INTERACTIVE_PDF_OPERATIONS: ReadonlySet<PdfOptions['operation']> = new Set([
    'readViewerData',
    'readPageDisplayList',
    'decodePageImageFile',
    'readViewerSlice',
    'readPageSizes',
    'readPageSizesSidecar',
    'readCatalog',
    'getPageGeometry',
    'parseAnnotationsToSink',
    'decryptFile',
    'appendAdmission',
    'conformance',
    'ocrTextVisibility',
]);

const INTERACTIVE_PDF_STRUCTURES: ReadonlySet<string> = new Set(['page-count', 'check']);

const PREFER_BUFFER_OPERATIONS: ReadonlySet<PdfOptions['operation']> = new Set([
    'decodePageImageFile',
    'readViewerSlice',
    'parseAnnotationsToSink',
]);

function wrapTransferredOutput(output: Blob | null, outputBytes?: Uint8Array<ArrayBuffer>): Blob | null {
    if (outputBytes) {
        const blob = new Blob([outputBytes]);
        registerTransferredEngineBlobBytes(blob, outputBytes);
        return blob;
    }
    return output;
}

function isInteractivePoolJob(job: Job, options: IBrowserOptions): boolean {
    if (options.outputPath !== undefined || typeof Worker !== 'function' || typeof Worker.prototype?.addEventListener !== 'function') {
        return false;
    }
    if (job.kind === 'pdf-operation') {
        return INTERACTIVE_PDF_OPERATIONS.has(job.options.operation);
    }
    if (job.kind === 'pdf-structure') {
        return INTERACTIVE_PDF_STRUCTURES.has(job.options.kind);
    }
    return false;
}

function shouldPreferBuffer(job: Job): boolean {
    return job.kind === 'pdf-operation' && PREFER_BUFFER_OPERATIONS.has(job.options.operation);
}

function engineReplyError(data: { type: 'error'; code: string; message: string }): Error {
    return data.code === 'storage-full'
        ? new DOMException(data.message, 'QuotaExceededError')
        : data.code === 'NotReadableError'
          ? new DOMException(data.message, 'NotReadableError')
          : engineError(data);
}

interface IPendingInteractiveRequest {
    resolve: (value: { output: Blob | null; report: IEngineResult<Job['kind'], Blob>['report'] }) => void;
    reject: (error: Error) => void;
    onProgress?: ((completed: number, total: number) => void) | undefined;
    timeoutTimer?: ReturnType<typeof setTimeout> | null;
}

const INTERACTIVE_REPLY_SCHEMA = v.variant('type', [
    v.object({
        requestId: v.pipe(v.number(), v.integer(), v.minValue(1)),
        type: v.literal('progress'),
        completed: v.number(),
        total: v.number(),
    }),
    v.object({
        requestId: v.pipe(v.number(), v.integer(), v.minValue(1)),
        type: v.literal('error'),
        code: v.string(),
        message: v.string(),
    }),
    v.object({
        requestId: v.pipe(v.number(), v.integer(), v.minValue(1)),
        type: v.literal('result'),
        result: v.object({
            report: v.unknown(),
        }),
        output: v.nullable(v.instance(Blob)),
        outputBytes: v.optional(v.instance(Uint8Array)),
    }),
]);

let interactiveWorkerOwner: BrowserWorkerRequestOwner<IPendingInteractiveRequest> | null = null;
let interactiveWasmWarmed = false;
let coldWarmupPromise: Promise<void> | null = null;

function createAbortError(reason: unknown): Error {
    if (reason instanceof Error) {
        return reason;
    }
    return new DOMException(typeof reason === 'string' && reason.length > 0 ? reason : 'The operation was aborted', 'AbortError');
}

function getInteractiveWorkerOwner() {
    if (!interactiveWorkerOwner) {
        interactiveWorkerOwner = new BrowserWorkerRequestOwner<IPendingInteractiveRequest>(
            () =>
                new BrowserWorkerClient<IPendingInteractiveRequest>({
                    createWorker: () => {
                        stopPrefetchingBrowserPdfOpenEngines();
                        return new Worker(new URL('./engine.worker.ts', import.meta.url), {
                            type: 'module',
                            name: 'Document engine',
                        });
                    },
                    preloadWasmPaths: () => [browserWasmPath('evb-engine.wasm')],
                    idleTtlMs: INTERACTIVE_WORKER_IDLE_TTL_MS,
                    handleMessage: (pendingRequests, response, scheduleIdleWorkerTermination) => {
                        const parsed = v.safeParse(INTERACTIVE_REPLY_SCHEMA, response, { abortEarly: true });
                        if (!parsed.success) {
                            return;
                        }
                        const message = parsed.output;
                        const pending = pendingRequests.get(message.requestId);
                        if (!pending) {
                            return;
                        }
                        switch (message.type) {
                            case 'progress':
                                pending.onProgress?.(message.completed, message.total);
                                return;
                            case 'error':
                                pendingRequests.delete(message.requestId);
                                scheduleIdleWorkerTermination();
                                pending.reject(engineReplyError(message));
                                return;
                            case 'result': {
                                pendingRequests.delete(message.requestId);
                                scheduleIdleWorkerTermination();
                                const transferred =
                                    message.outputBytes && message.outputBytes.buffer instanceof ArrayBuffer
                                        ? new Uint8Array(
                                              message.outputBytes.buffer,
                                              message.outputBytes.byteOffset,
                                              message.outputBytes.byteLength,
                                          )
                                        : undefined;
                                pending.resolve({
                                    output: wrapTransferredOutput(message.output, transferred),
                                    report: message.result.report as IEngineResult<Job['kind'], Blob>['report'],
                                });
                                return;
                            }
                            default:
                                return assertNever(message);
                        }
                    },
                    createError: (event) => new Error(event.message || 'The document engine stopped'),
                }),
            resolveInteractiveWorkerPoolSize(),
        );
    }
    return interactiveWorkerOwner;
}

async function runInteractivePool(job: Job, inputs: readonly Blob[], options: IBrowserOptions) {
    options.signal?.throwIfAborted();
    const sourceCacheKey = readBrowserEngineSourceCacheKey(inputs[0]);
    // Serialize only the first cold engine compile so parallel page requests do
    // not fetch and compile evb-engine.wasm simultaneously across every slot.
    let releaseWarmup: (() => void) | null = null;
    if (!interactiveWasmWarmed) {
        if (coldWarmupPromise !== null) {
            await (options.signal ? awaitWithAbort(coldWarmupPromise, options.signal) : coldWarmupPromise);
            options.signal?.throwIfAborted();
        }
        if (!interactiveWasmWarmed && coldWarmupPromise === null) {
            const gate = Promise.withResolvers<void>();
            coldWarmupPromise = gate.promise;
            releaseWarmup = () => {
                if (coldWarmupPromise === gate.promise) {
                    coldWarmupPromise = null;
                }
                gate.resolve();
            };
        }
    }

    const owner = getInteractiveWorkerOwner();
    const requestId = owner.createRequestId();
    const onAbort = () => {
        owner.cancel(requestId, createAbortError(options.signal?.reason));
    };
    options.signal?.addEventListener('abort', onAbort, { once: true });
    try {
        const result = await owner.run(
            requestId,
            (client, isAdmitted) => {
                if (!isAdmitted() || options.signal?.aborted) {
                    return Promise.reject(createAbortError(options.signal?.reason));
                }
                const worker = client.getWorker();
                const request: IEngineWorkerRequest = {
                    requestId,
                    keepAlive: true,
                    job,
                    inputs,
                    scratch: options.scratch ?? '',
                    allowThreads: false,
                    ...(sourceCacheKey ? { sourceCacheKey } : {}),
                    ...(shouldPreferBuffer(job) ? { preferBuffer: true } : {}),
                };
                return new Promise<{ output: Blob | null; report: IEngineResult<Job['kind'], Blob>['report'] }>((resolve, reject) => {
                    client.registerPendingRequest(
                        requestId,
                        { resolve, reject, onProgress: options.onProgress },
                        () => new Error('The document engine timed out'),
                    );
                    try {
                        worker.postMessage(request);
                    } catch (error) {
                        const wrapped = error instanceof Error ? error : new Error('Could not post to the document engine');
                        client.cancelPendingRequest(requestId, wrapped, { resetWorker: true });
                    }
                });
            },
            sourceCacheKey ? { affinityKey: sourceCacheKey } : {},
        );
        interactiveWasmWarmed = true;
        return result;
    } finally {
        options.signal?.removeEventListener('abort', onAbort);
        releaseWarmup?.();
    }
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
    const execute = async () => {
        if (stageName) {
            await sweepEngineStage();
            options.signal?.throwIfAborted();
        }
        stopPrefetchingBrowserPdfOpenEngines();
        const worker = new Worker(new URL('./engine.worker.ts', import.meta.url), { type: 'module', name: 'Document engine' });
        const ports: MessagePort[] = [];
        const { promise, resolve, reject } = Promise.withResolvers<{
            output: Blob | null;
            report: IEngineResult<Job['kind'], Blob>['report'];
            staged: boolean;
        }>();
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
                    reject(engineReplyError(data));
                } else if (data.type === 'progress') {
                    options.onProgress?.(data.completed, data.total);
                } else if (data.type === 'checkpoint') {
                    options.onCheckpoint?.(data.page, data.blob);
                } else {
                    resolve({
                        output: wrapTransferredOutput(data.output, data.outputBytes),
                        report: data.result.report,
                        staged: data.staged === true,
                    });
                }
            };
            const allowThreads = !isInstalledAndroidApp();
            const preloadPaths =
                allowThreads && job.kind.startsWith('scan-')
                    ? [browserWasmPath('evb-engine.wasm'), browserWasmPath('evb-engine-threads.wasm')]
                    : [browserWasmPath('evb-engine.wasm')];
            postPrecompiledWasmModules(worker, preloadPaths);
            worker.postMessage({
                job,
                inputs,
                scratch: options.scratch ?? '',
                ...(allowThreads ? {} : { allowThreads: false }),
                ...(options.outputPath && stageName ? { output: { path: options.outputPath, stageDir: ENGINE_STAGE_DIR, stageName } } : {}),
            } satisfies IEngineWorkerRequest);
            settled = await promise;
        } finally {
            options.signal?.removeEventListener('abort', abort);
            for (const port of ports) {
                port.close();
            }
            worker.terminate();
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

async function runService(job: Extract<Job, { options: unknown }>, inputs: readonly Blob[], options: IBrowserOptions) {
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
    return { ...result, output: null };
}

// WebAssembly address space belongs to one heavy document operation at a time.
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
    if (isInteractivePoolJob(job, options)) {
        return runInteractivePool(job, inputs, options);
    }
    await acquireEngineTurn(options.signal);
    try {
        options.signal?.throwIfAborted();
        return await runWorker(job, inputs, options);
    } finally {
        releaseEngineTurn();
    }
}
