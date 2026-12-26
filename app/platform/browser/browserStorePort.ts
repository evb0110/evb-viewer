import { contentWitness, createContentHasher } from '@document-store/contentWitness';
import type { IStoreFile, IStorePort } from '@document-store/storePort';
import { opfsFileHandle } from '@app/platform/browser/opfsFileHandle';
import type {
    IOpfsResponse,
    IOpfsSerializedError,
    IOpfsWitnessBlobOptions,
    TOpfsOperations,
    TOpfsRequest,
} from '@app/platform/browser/opfsStore.worker';

type TWorkerStorePort = IStorePort &
    Pick<
        TOpfsOperations,
        'probe' | 'witnessBlob' | 'cancelWitnessJob' | 'promoteWitnessJob' | 'notifyPageReadActivity' | 'finishCombineScratch'
    >;

export interface IBlobWitnessStartOptions {
    background?: boolean;
    /** Optional deadline in milliseconds once running urgently (foreground). */
    timeoutMs?: number;
}

export interface IBlobWitnessTask {
    readonly promise: Promise<string>;
    promote(timeoutMs?: number): void;
    cancel(): void;
}
interface IMemoryFile {
    buffer: Uint8Array;
    length: number;
    blob?: Blob;
}

const storeError = (error: IOpfsSerializedError) => Object.assign(new Error(error.message), { name: error.name });
const transportError = (message: string) => storeError({ name: 'StoreTransportError', message });
const opfsPorts = new WeakSet<IStorePort>();
const fileBlobs = new WeakMap<IStorePort, (path: string) => Promise<Blob>>();
const openFileBlobs = new WeakMap<IStoreFile, () => Promise<Blob>>();
let storeWorkerPort: TWorkerStorePort | null = null;
let nextWitnessJobId = 1;
let lastPageReadNotifyAtMs = 0;
const PAGE_READ_NOTIFY_MIN_INTERVAL_MS = 40;
const FALLBACK_BACKGROUND_CHUNK_BYTES = 512 * 1024;
const FALLBACK_URGENT_CHUNK_BYTES = 4 * 1024 * 1024;
const DEFAULT_URGENT_WITNESS_TIMEOUT_MS = 60_000;

function witnessAbortError() {
    return new DOMException('Content witness job was canceled', 'AbortError');
}

function witnessTimeoutError(timeoutMs: number) {
    return new DOMException(`Content witness verification timed out after ${timeoutMs}ms`, 'TimeoutError');
}

/**
 * Wraps an inner witness promise so `cancel()` or an urgent deadline settles immediately without
 * waiting for a hung Blob read or worker RPC, ignores any late settlement, and never terminates the shared worker.
 */
function createBoundedWitnessTask(
    innerPromise: Promise<string>,
    options: {
        background: boolean;
        timeoutMs?: number | undefined;
        onPromote: () => void;
        onCancel: () => void;
    },
): IBlobWitnessTask {
    let settled = false;
    let timer: ReturnType<typeof setTimeout> | null = null;
    const clearTimer = () => {
        if (timer !== null) {
            clearTimeout(timer);
            timer = null;
        }
    };
    const { promise, resolve, reject } = Promise.withResolvers<string>();
    const settleReject = (error: unknown) => {
        if (settled) {
            return;
        }
        settled = true;
        clearTimer();
        reject(error);
    };
    const armTimeout = (timeoutMs: number) => {
        if (settled || !Number.isFinite(timeoutMs) || timeoutMs <= 0) {
            return;
        }
        clearTimer();
        timer = setTimeout(() => {
            if (settled) {
                return;
            }
            options.onCancel();
            settleReject(witnessTimeoutError(timeoutMs));
        }, timeoutMs);
    };
    if (!options.background) {
        armTimeout(options.timeoutMs ?? DEFAULT_URGENT_WITNESS_TIMEOUT_MS);
    }
    void innerPromise.then(
        (value) => {
            if (settled) {
                return;
            }
            settled = true;
            clearTimer();
            resolve(value);
        },
        (error) => {
            settleReject(error);
        },
    );
    return {
        promise,
        promote(timeoutMs?: number) {
            if (settled) {
                return;
            }
            options.onPromote();
            if (timer === null || timeoutMs !== undefined) {
                armTimeout(timeoutMs ?? options.timeoutMs ?? DEFAULT_URGENT_WITNESS_TIMEOUT_MS);
            }
        },
        cancel() {
            if (settled) {
                return;
            }
            options.onCancel();
            settleReject(witnessAbortError());
        },
    };
}

export const isOpfsStorePort = (port: IStorePort): port is TWorkerStorePort => opfsPorts.has(port);

const COMBINE_SCRATCH_DIR = 'combine-scratch';

async function pruneCombineScratch(port: TWorkerStorePort) {
    for (const name of await port.list(COMBINE_SCRATCH_DIR)) {
        const path = `${COMBINE_SCRATCH_DIR}/${name}`;
        await navigator.locks
            .request(path, { ifAvailable: true }, async (lock) => {
                if (lock) {
                    await port.finishCombineScratch(path, undefined, true);
                }
            })
            .catch(() => undefined);
    }
}

/** Gives a file-owning worker a unique path. Only the store worker can promote or discard it after reacquiring it. */
export async function writeWithCombineScratch(port: TWorkerStorePort, output: string, write: (scratch: string) => Promise<unknown>) {
    void pruneCombineScratch(port).catch(() => undefined);
    const path = `${COMBINE_SCRATCH_DIR}/${crypto.randomUUID()}`;
    await navigator.locks.request(path, async () => {
        await (await navigator.storage.getDirectory()).getDirectoryHandle(COMBINE_SCRATCH_DIR, { create: true });
        const finish = async (target?: string) => {
            try {
                await port.finishCombineScratch(path, target);
            } catch (error) {
                // Leave the unique path quarantined. Retry under the same lock after this writer releases it.
                void navigator.locks.request(path, () => port.finishCombineScratch(path, undefined, true)).catch(() => undefined);
                throw error;
            }
        };
        try {
            await write(path);
        } catch (error) {
            await finish().catch(() => undefined);
            throw error;
        }
        await finish(output);
    });
}

export async function storeFileBlob(port: IStorePort, path: string) {
    return fileBlobs.get(port)?.(path) ?? new Blob([(await port.read(path)) as Uint8Array<ArrayBuffer>]);
}

export async function openStoreFileBlob(file: IStoreFile): Promise<Blob | null> {
    const read = openFileBlobs.get(file);
    return read ? read().catch(() => null) : null;
}

export function notifyBrowserStorePageRead() {
    if (!storeWorkerPort) {
        return;
    }
    const now = typeof performance !== 'undefined' ? performance.now() : Date.now();
    if (now - lastPageReadNotifyAtMs < PAGE_READ_NOTIFY_MIN_INTERVAL_MS) {
        return;
    }
    lastPageReadNotifyAtMs = now;
    void storeWorkerPort.notifyPageReadActivity().catch(() => undefined);
}

function startFallbackBlobWitness(blob: Blob, options: IBlobWitnessStartOptions): IBlobWitnessTask {
    let cancelled = false;
    let isBackground = options.background === true;
    let wake: (() => void) | null = null;
    const yieldOnce = () =>
        new Promise<void>((resolve) => {
            const timer = setTimeout(() => {
                if (wake === resume) {
                    wake = null;
                }
                resolve();
            }, 0);
            const resume = () => {
                clearTimeout(timer);
                if (wake === resume) {
                    wake = null;
                }
                resolve();
            };
            wake = resume;
        });
    const innerPromise = (async () => {
        const hasher = createContentHasher();
        let offset = 0;
        while (offset < blob.size) {
            if (cancelled) {
                throw witnessAbortError();
            }
            const chunkSize = isBackground ? FALLBACK_BACKGROUND_CHUNK_BYTES : FALLBACK_URGENT_CHUNK_BYTES;
            const expected = Math.min(chunkSize, blob.size - offset);
            const bytes = new Uint8Array(await blob.slice(offset, offset + expected).arrayBuffer());
            if (cancelled) {
                throw witnessAbortError();
            }
            if (bytes.byteLength !== expected) {
                throw new DOMException(`Content ended at ${offset + bytes.byteLength} of ${blob.size} bytes`, 'NotReadableError');
            }
            await hasher.update(bytes);
            offset += expected;
            if (offset < blob.size && isBackground && !cancelled) {
                await yieldOnce();
            }
        }
        if (cancelled) {
            throw witnessAbortError();
        }
        return hasher.finish();
    })();
    return createBoundedWitnessTask(innerPromise, {
        background: isBackground,
        timeoutMs: options.timeoutMs,
        onPromote() {
            isBackground = false;
            wake?.();
        },
        onCancel() {
            cancelled = true;
            wake?.();
        },
    });
}

const MAX_CONCURRENT_BACKGROUND_WITNESS_JOBS = 1;

interface IQueuedBackgroundWitness {
    readonly start: () => void;
    cancelled: boolean;
}

let activeBackgroundWitnessJobs = 0;
const queuedBackgroundWitnessJobs: IQueuedBackgroundWitness[] = [];

function pumpBackgroundWitnessQueue() {
    while (activeBackgroundWitnessJobs < MAX_CONCURRENT_BACKGROUND_WITNESS_JOBS && queuedBackgroundWitnessJobs.length > 0) {
        const next = queuedBackgroundWitnessJobs.shift()!;
        if (next.cancelled) {
            continue;
        }
        activeBackgroundWitnessJobs += 1;
        next.start();
    }
}

function releaseBackgroundWitnessSlot() {
    if (activeBackgroundWitnessJobs > 0) {
        activeBackgroundWitnessJobs -= 1;
    }
    pumpBackgroundWitnessQueue();
}

function startInnerWitness(blob: Blob, options: IBlobWitnessStartOptions): IBlobWitnessTask {
    const port = storeWorkerPort;
    if (!port) {
        return startFallbackBlobWitness(blob, options);
    }
    const jobId = nextWitnessJobId++;
    let ended = false;
    const innerPromise = port
        .witnessBlob(blob, { jobId, background: options.background === true } satisfies IOpfsWitnessBlobOptions)
        .finally(() => {
            ended = true;
        });
    return createBoundedWitnessTask(innerPromise, {
        background: options.background === true,
        timeoutMs: options.timeoutMs,
        onPromote() {
            if (!ended) {
                void port.promoteWitnessJob(jobId).catch(() => undefined);
            }
        },
        onCancel() {
            if (!ended) {
                void port.cancelWitnessJob(jobId).catch(() => undefined);
            }
        },
    });
}

export const browserWitnessPort = {
    start(blob: Blob, options: IBlobWitnessStartOptions = {}): IBlobWitnessTask {
        if (options.background !== true) {
            return startInnerWitness(blob, options);
        }
        const { promise, resolve, reject } = Promise.withResolvers<string>();
        let startedTask: IBlobWitnessTask | null = null;
        let settled = false;
        let holdsSlot = false;
        const finish = (outcome: { ok: true; value: string } | { ok: false; error: unknown }) => {
            if (settled) {
                return;
            }
            settled = true;
            if (holdsSlot) {
                holdsSlot = false;
                releaseBackgroundWitnessSlot();
            }
            if (outcome.ok) {
                resolve(outcome.value);
            } else {
                reject(outcome.error);
            }
        };
        const launch = (launchOptions: IBlobWitnessStartOptions, acquiredBackgroundSlot: boolean) => {
            holdsSlot = acquiredBackgroundSlot;
            startedTask = startInnerWitness(blob, launchOptions);
            void startedTask.promise.then(
                (value) => finish({ ok: true, value }),
                (error: unknown) => finish({ ok: false, error }),
            );
        };
        const entry: IQueuedBackgroundWitness = {
            cancelled: false,
            start() {
                if (settled || entry.cancelled) {
                    releaseBackgroundWitnessSlot();
                    return;
                }
                launch(options, true);
            },
        };
        queuedBackgroundWitnessJobs.push(entry);
        pumpBackgroundWitnessQueue();
        return {
            promise,
            promote(timeoutMs?: number) {
                if (settled) {
                    return;
                }
                if (startedTask) {
                    startedTask.promote(timeoutMs);
                    return;
                }
                entry.cancelled = true;
                const index = queuedBackgroundWitnessJobs.indexOf(entry);
                if (index !== -1) {
                    queuedBackgroundWitnessJobs.splice(index, 1);
                }
                const resolvedTimeout = timeoutMs ?? options.timeoutMs;
                launch(
                    {
                        background: false,
                        ...(resolvedTimeout !== undefined ? { timeoutMs: resolvedTimeout } : {}),
                    },
                    false,
                );
            },
            cancel() {
                if (settled) {
                    return;
                }
                entry.cancelled = true;
                const index = queuedBackgroundWitnessJobs.indexOf(entry);
                if (index !== -1) {
                    queuedBackgroundWitnessJobs.splice(index, 1);
                }
                startedTask?.cancel();
                finish({ ok: false, error: witnessAbortError() });
            },
        };
    },
};

export function blobContentWitness(blob: Blob, options?: { background?: boolean; signal?: AbortSignal }) {
    if (options?.background || options?.signal) {
        if (options.signal?.aborted) {
            return Promise.reject(witnessAbortError());
        }
        const task = browserWitnessPort.start(blob, { background: options.background === true });
        if (!options.signal) {
            return task.promise;
        }
        const onAbort = () => task.cancel();
        options.signal.addEventListener('abort', onAbort, { once: true });
        return task.promise.finally(() => options.signal?.removeEventListener('abort', onAbort));
    }
    return (
        storeWorkerPort?.witnessBlob(blob) ??
        contentWitness(blob.size, async (offset, length) => new Uint8Array(await blob.slice(offset, offset + length).arrayBuffer()))
    );
}

/** Storage port backed by `opfsStore.worker.ts`. */
export function createWorkerStorePort(worker: Worker, onFault?: (error: Error) => void): TWorkerStorePort {
    const pending = new Map<number, { resolve(value: unknown): void; reject(error: Error): void }>();
    let nextId = 1;
    let broken: Error | null = null;
    const fail = (error: Error) => {
        if (broken) {
            return;
        }
        broken = error;
        for (const request of pending.values()) {
            request.reject(error);
        }
        pending.clear();
        worker.terminate?.();
        onFault?.(error);
    };
    worker.addEventListener('message', (event: MessageEvent<IOpfsResponse>) => {
        if (event.data.transportError) {
            fail(storeError(event.data.transportError));
            return;
        }
        const request = pending.get(event.data.id!);
        if (!request) {
            return;
        }
        pending.delete(event.data.id!);
        if (event.data.error) {
            request.reject(storeError(event.data.error));
        } else {
            request.resolve(event.data.result);
        }
    });
    worker.addEventListener('error', (event) => fail(transportError(`The document store worker failed: ${event.message}`)));
    worker.addEventListener('messageerror', () => fail(transportError('The document store worker sent an unreadable reply')));
    const call = <K extends keyof TOpfsOperations>(op: K, ...args: Parameters<TOpfsOperations[K]>) =>
        broken
            ? Promise.reject(broken)
            : new Promise<Awaited<ReturnType<TOpfsOperations[K]>>>((resolve, reject) => {
                  const id = nextId++;
                  pending.set(id, { resolve: resolve as (value: unknown) => void, reject });
                  try {
                      worker.postMessage({ id, op, args } satisfies TOpfsRequest<K>);
                  } catch (error) {
                      pending.delete(id);
                      reject(error);
                  }
              });
    const port: TWorkerStorePort = {
        probe: () => call('probe'),
        witnessBlob: (blob, options) => call('witnessBlob', blob, options),
        cancelWitnessJob: (jobId) => call('cancelWitnessJob', jobId),
        promoteWitnessJob: (jobId) => call('promoteWitnessJob', jobId),
        notifyPageReadActivity: () => call('notifyPageReadActivity'),
        list: (dir) => call('list', dir),
        read: (path) => call('read', path),
        writeAtomic: (path, bytes) => call('writeAtomic', path, bytes),
        open: async (path) => {
            const id = await call('open', path);
            const file: IStoreFile = {
                size: () => call('size', id),
                readAt: (offset, length) => call('readAt', id, offset, length),
                witness: (length) => call('witness', id, length),
                writeAt: (offset, bytes) => call('writeAt', id, offset, bytes),
                truncate: (length) => call('truncate', id, length),
                flush: () => call('flush', id),
                close: () => call('close', id),
            };
            openFileBlobs.set(file, async () => (await opfsFileHandle(path)).getFile());
            return file;
        },
        copyIn: (source, path, witness) => call('copyIn', source, path, witness),
        copy: async (from, to) => void (await call('copyIn', from, to)),
        copyPrefix: (from, to, length) => call('copyPrefix', from, to, length),
        finishCombineScratch: (path, output, waitForRelease) => call('finishCombineScratch', path, output, waitForRelease),
        remove: (path) => call('remove', path),
    };
    opfsPorts.add(port);
    fileBlobs.set(port, async (path) => (await opfsFileHandle(path)).getFile());
    return port;
}

/** Non-durable memory storage port used when OPFS or Web Locks are unavailable. */
export function createMemoryStorePort(): IStorePort {
    const files = new Map<string, IMemoryFile>();
    const children = (dir: string) => [...files.keys()].filter((path) => path.startsWith(`${dir}/`));
    const entryOf = (path: string) => {
        const file = files.get(path);
        if (!file) {
            throw Object.assign(new Error(`Missing store file: ${path}`), { name: 'NotFoundError' });
        }
        return file;
    };
    const contents = (file: IMemoryFile) => file.buffer.subarray(0, file.length);
    const bytesOf = (path: string) => contents(entryOf(path));
    const blobFor = async (file: IMemoryFile) => (file.blob ??= new Blob([contents(file) as Uint8Array<ArrayBuffer>]));
    const putOwned = (path: string, bytes: Uint8Array) => void files.set(path, { buffer: bytes, length: bytes.byteLength });
    const put = (path: string, bytes: Uint8Array) => putOwned(path, bytes.slice());
    // Hashes nothing: the bytes stay in memory, so the caller's witness reads cost no I/O.
    // Avoid a second full-file copy when `source` is a Blob because `arrayBuffer()` already allocates fresh owned bytes.
    const copyIn = async (source: Blob | string, path: string): Promise<undefined> => {
        if (typeof source === 'string') {
            put(path, bytesOf(source));
            return undefined;
        }
        putOwned(path, new Uint8Array(await source.arrayBuffer()));
        return undefined;
    };
    const open = async (path: string) => {
        const file = files.get(path) ?? (put(path, new Uint8Array()), files.get(path)!);
        const write = (offset: number, chunk: Uint8Array) => {
            const end = offset + chunk.byteLength;
            delete file.blob;
            if (end > file.buffer.byteLength) {
                const grown = new Uint8Array(Math.max(end, file.buffer.byteLength * 2));
                grown.set(contents(file));
                file.buffer = grown;
            }
            file.buffer.set(chunk, offset);
            file.length = Math.max(file.length, end);
        };
        const storeFile: IStoreFile = {
            size: async () => file.length,
            readAt: async (offset, length) => contents(file).slice(offset, offset + length),
            witness: (length) => contentWitness(length, async (offset, size) => contents(file).subarray(offset, offset + size)),
            writeAt: async (offset, chunk) => write(offset, chunk),
            async truncate(length) {
                if (length > file.length) {
                    write(file.length, new Uint8Array(length - file.length));
                }
                file.buffer.fill(0, length, file.length);
                file.length = length;
                delete file.blob;
            },
            flush: async () => undefined,
            close: async () => void delete file.blob,
        };
        openFileBlobs.set(storeFile, () => blobFor(file));
        return storeFile;
    };
    const port: IStorePort = {
        list: async (dir) => [...new Set(children(dir).map((path) => path.slice(dir.length + 1).split('/')[0]!))],
        read: async (path) => bytesOf(path).slice(),
        writeAtomic: async (path, bytes) => put(path, bytes),
        open,
        copyIn,
        copy: copyIn,
        remove: async (path) => {
            files.delete(path);
            for (const child of children(path)) {
                files.delete(child);
            }
        },
    };
    fileBlobs.set(port, (path) => blobFor(entryOf(path)));
    return port;
}

export async function openBrowserStorePort(
    createWorker = () => new Worker(new URL('./opfsStore.worker.ts', import.meta.url), { type: 'module' }),
    onFault?: (error: Error) => void,
) {
    try {
        if (typeof Worker === 'undefined' || typeof navigator === 'undefined' || !navigator.storage?.getDirectory || !navigator.locks) {
            throw new Error('No origin private file system with Web Locks');
        }
        const port = createWorkerStorePort(createWorker(), (error) => {
            if (storeWorkerPort === port) {
                storeWorkerPort = null;
            }
            onFault?.(error);
        });
        await port.probe();
        storeWorkerPort = port;
        void pruneCombineScratch(port).catch(() => undefined);
        return { port, durable: true };
    } catch {
        return { port: createMemoryStorePort(), durable: false };
    }
}
