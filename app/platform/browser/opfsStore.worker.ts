/// <reference lib="webworker" />
// The storage port's file system on the origin private file system. Sync access handles exist only in
// dedicated workers, so this worker owns every handle of its window: one writer per file, which every engine
// enforces across windows too. Content witnesses are computed on the open handle.
import '@app/platform/legacyBrowserBuiltins';
import { createContentHasher, type IContentHashCheckpoint } from '@document-store/contentWitness';
import type { IStoreFile, IStorePort } from '@document-store/storePort';
import { isStorageQuotaError } from '@app/utils/storageQuotaError';

declare const __EVB_ALLOW_OPFS_SWAP_PROBE__: boolean;

type TSyncOrAsync<T> = T | Promise<T>;
type TOpfsFileOperations = {
    [K in keyof IStoreFile]: (id: number, ...args: Parameters<IStoreFile[K]>) => TSyncOrAsync<Awaited<ReturnType<IStoreFile[K]>>>;
};
export interface IOpfsWitnessBlobOptions {
    jobId?: number;
    background?: boolean;
}

type TOpfsOperationsContract = Omit<IStorePort, 'open' | 'move' | 'copy'> &
    TOpfsFileOperations & {
        probe(): Promise<boolean>;
        open(path: string): Promise<number>;
        witnessBlob(blob: Blob, options?: IOpfsWitnessBlobOptions): Promise<string>;
        cancelWitnessJob(jobId: number): Promise<void>;
        promoteWitnessJob(jobId: number): Promise<void>;
        notifyPageReadActivity(): Promise<void>;
        finishCombineScratch(path: string, output?: string, waitForRelease?: boolean): Promise<void>;
    };

export interface IOpfsSerializedError {
    name: string;
    message: string;
}
export interface IOpfsResponse {
    id?: number;
    result?: unknown;
    error?: IOpfsSerializedError;
    transportError?: IOpfsSerializedError;
}

const COPY_BYTES = 16 * 1024 * 1024;
const BACKGROUND_WITNESS_CHUNK_BYTES = 256 * 1024;
const URGENT_WITNESS_CHUNK_BYTES = 16 * 1024 * 1024;
const PAGE_READ_YIELD_MS = 300;
const BACKGROUND_CHUNK_YIELD_MS = 25;
const root = navigator.storage.getDirectory();
const handles = new Map<number, FileSystemSyncAccessHandle>();
const openPaths = new Map<string, number>();
const pathCheckpoints = new Map<string, IContentHashCheckpoint>();
const handleCheckpoints = new Map<number, IContentHashCheckpoint>();
let nextFileId = 1;

function dropPathCheckpoints(path: string) {
    pathCheckpoints.delete(path);
    const prefix = `${path}/`;
    for (const key of pathCheckpoints.keys()) {
        if (key.startsWith(prefix)) {
            pathCheckpoints.delete(key);
        }
    }
}

interface IActiveWitnessJob {
    cancelled: boolean;
    background: boolean;
    wake: (() => void) | null;
}

const activeWitnessJobs = new Map<number, IActiveWitnessJob>();
let pageReadQuietUntil = 0;

function markPageReadActivity() {
    pageReadQuietUntil = Math.max(pageReadQuietUntil, performance.now() + PAGE_READ_YIELD_MS);
}

function waitForWitnessYield(job: IActiveWitnessJob, delayMs: number): Promise<void> {
    if (job.cancelled || !job.background || delayMs <= 0) {
        return Promise.resolve();
    }
    return new Promise<void>((resolve) => {
        const timer = self.setTimeout(() => {
            if (job.wake === wake) {
                job.wake = null;
            }
            resolve();
        }, delayMs);
        const wake = () => {
            self.clearTimeout(timer);
            if (job.wake === wake) {
                job.wake = null;
            }
            resolve();
        };
        job.wake = wake;
    });
}

async function witnessBlobDoubleBuffered(blob: Blob, chunkBytes: number): Promise<string> {
    const hasher = createContentHasher();
    if (blob.size === 0) {
        return hasher.finish();
    }
    const readChunk = (offset: number) => {
        const expected = Math.min(chunkBytes, blob.size - offset);
        return blob
            .slice(offset, offset + expected)
            .arrayBuffer()
            .then((buffer) => {
                if (buffer.byteLength !== expected) {
                    throw new DOMException(`Content ended at ${offset + buffer.byteLength} of ${blob.size} bytes`, 'NotReadableError');
                }
                return new Uint8Array(buffer);
            });
    };
    let offset = 0;
    let pending = readChunk(0);
    try {
        while (offset < blob.size) {
            const bytes = await pending;
            offset += bytes.byteLength;
            if (offset < blob.size) {
                pending = readChunk(offset);
            }
            await hasher.update(bytes);
        }
    } catch (error) {
        void pending.catch(() => undefined);
        throw error;
    }
    return hasher.finish();
}

async function witnessBlobWithOptions(blob: Blob, options?: IOpfsWitnessBlobOptions): Promise<string> {
    const jobId = options?.jobId;
    const isTracked = jobId !== undefined || options?.background === true;
    if (!isTracked) {
        return witnessBlobDoubleBuffered(blob, URGENT_WITNESS_CHUNK_BYTES);
    }
    const job: IActiveWitnessJob = {
        cancelled: false,
        background: options?.background === true,
        wake: null,
    };
    if (jobId !== undefined) {
        activeWitnessJobs.set(jobId, job);
    }
    const hasher = createContentHasher();
    const readChunk = (at: number, size: number) =>
        blob
            .slice(at, at + size)
            .arrayBuffer()
            .then((buffer) => {
                if (buffer.byteLength !== size) {
                    throw new DOMException(`Content ended at ${at + buffer.byteLength} of ${blob.size} bytes`, 'NotReadableError');
                }
                return new Uint8Array(buffer);
            });
    let prefetched: { offset: number; promise: Promise<Uint8Array> } | null = null;
    try {
        let offset = 0;
        while (offset < blob.size) {
            if (job.cancelled) {
                throw new DOMException('Content witness job was canceled', 'AbortError');
            }
            while (job.background && !job.cancelled) {
                const remainingPauseMs = pageReadQuietUntil - performance.now();
                if (remainingPauseMs <= 0) {
                    break;
                }
                await waitForWitnessYield(job, Math.min(remainingPauseMs, PAGE_READ_YIELD_MS));
            }
            if (job.cancelled) {
                throw new DOMException('Content witness job was canceled', 'AbortError');
            }
            const bytes =
                prefetched && prefetched.offset === offset
                    ? await prefetched.promise
                    : await readChunk(
                          offset,
                          Math.min(job.background ? BACKGROUND_WITNESS_CHUNK_BYTES : URGENT_WITNESS_CHUNK_BYTES, blob.size - offset),
                      );
            prefetched = null;
            offset += bytes.byteLength;
            if (offset < blob.size && !job.background && !job.cancelled) {
                const nextSize = Math.min(URGENT_WITNESS_CHUNK_BYTES, blob.size - offset);
                prefetched = { offset, promise: readChunk(offset, nextSize) };
            }
            await hasher.update(bytes);
            if (offset < blob.size && job.background && !job.cancelled) {
                await waitForWitnessYield(job, BACKGROUND_CHUNK_YIELD_MS);
            }
        }
        if (job.cancelled) {
            throw new DOMException('Content witness job was canceled', 'AbortError');
        }
        return await hasher.finish();
    } finally {
        void prefetched?.promise.catch(() => undefined);
        job.wake = null;
        if (jobId !== undefined && activeWitnessJobs.get(jobId) === job) {
            activeWitnessJobs.delete(jobId);
        }
    }
}

function split(path: string) {
    const segments = path.split('/');
    if (segments.some((segment) => segment === '' || segment === '.' || segment === '..')) {
        throw new Error(`Invalid store path: ${path}`);
    }
    return { dirs: segments.slice(0, -1), name: segments.at(-1)! };
}

async function directory(dirs: string[], create: boolean) {
    let dir = await root;
    for (const name of dirs) {
        dir = await dir.getDirectoryHandle(name, { create });
    }
    return dir;
}

function isMissing(error: unknown) {
    return error instanceof DOMException && (error.name === 'NotFoundError' || error.name === 'TypeMismatchError');
}

/** A write that stores fewer bytes than asked means the store is full (Firefox reports quota that way). */
function writeAll(handle: FileSystemSyncAccessHandle, bytes: Uint8Array, at: number) {
    const written = handle.write(bytes, { at });
    if (written !== bytes.byteLength) {
        throw new DOMException(`Stored ${written} of ${bytes.byteLength} bytes: the browser's storage is full`, 'QuotaExceededError');
    }
}

function file(id: number) {
    const handle = handles.get(id);
    if (!handle) {
        throw new Error(`Store file ${id} is not open`);
    }
    return handle;
}

async function openHandle(path: string, create = true) {
    const { dirs, name } = split(path);
    const fileHandle = await (await directory(dirs, create)).getFileHandle(name, { create });
    return fileHandle.createSyncAccessHandle();
}

/** Copies `chunks` into the new file `to`, then flushes; with `hasher`, returns the witness of what it wrote. */
async function writeNew(to: string, chunks: AsyncIterable<Uint8Array>, hasher?: ReturnType<typeof createContentHasher>) {
    if (openPaths.has(to)) {
        throw new Error(`Store file is open: ${to}`);
    }
    pathCheckpoints.delete(to);
    const target = await openHandle(to);
    try {
        if (target.getSize() !== 0) {
            throw new Error(`Store file exists: ${to}`);
        }
        let offset = 0;
        for await (const chunk of chunks) {
            writeAll(target, chunk, offset);
            await hasher?.update(chunk);
            offset += chunk.byteLength;
        }
        target.flush();
    } finally {
        target.close();
    }
    if (!hasher) {
        return undefined;
    }
    const witness = await hasher.finish();
    const checkpoint = hasher.checkpoint();
    if (checkpoint) {
        pathCheckpoints.set(to, checkpoint);
    }
    return witness;
}

async function* storeChunks(from: string, length?: number) {
    // The core may copy a file it holds open, such as a forked document's current revision.
    const openId = openPaths.get(from);
    const source = openId === undefined ? await openHandle(from, false) : file(openId);
    try {
        const physicalSize = source.getSize();
        const size = length ?? physicalSize;
        if (size > physicalSize) {
            throw new DOMException(`Cannot copy ${size} bytes from a ${physicalSize}-byte file`, 'NotReadableError');
        }
        for (let offset = 0; offset < size; offset += COPY_BYTES) {
            const chunk = new Uint8Array(Math.min(COPY_BYTES, size - offset));
            const read = source.read(chunk, { at: offset });
            if (read !== chunk.byteLength) {
                throw new DOMException(`Read ${read} of ${chunk.byteLength} bytes at ${offset}`, 'NotReadableError');
            }
            yield chunk;
        }
    } finally {
        if (openId === undefined) {
            source.close();
        }
    }
}

async function* blobChunks(blob: Blob) {
    if (blob.size === 0) {
        return;
    }
    const readChunk = (offset: number) => {
        const expected = Math.min(COPY_BYTES, blob.size - offset);
        return blob
            .slice(offset, offset + expected)
            .arrayBuffer()
            .then((buffer) => {
                if (buffer.byteLength !== expected) {
                    throw new DOMException(`Read ${buffer.byteLength} of ${expected} bytes at ${offset}`, 'NotReadableError');
                }
                return new Uint8Array(buffer);
            });
    };
    let offset = 0;
    let pending = readChunk(0);
    try {
        while (offset < blob.size) {
            const bytes = await pending;
            offset += bytes.byteLength;
            if (offset < blob.size) {
                pending = readChunk(offset);
            }
            yield bytes;
        }
    } catch (error) {
        void pending.catch(() => undefined);
        throw error;
    }
}

// Some WebViews support synchronous OPFS files but reject both move overloads.
// Probe *once*, on disposable data: never retry a real failed manifest write
// via another method. createWritable uses an OPFS swap file until close.
let useWritableSwap = false;

async function writeSwap(dir: FileSystemDirectoryHandle, name: string, bytes: Uint8Array) {
    const file = await dir.getFileHandle(name, { create: true });
    const stream = await file.createWritable();
    try {
        await stream.write(bytes.slice());
        await stream.close();
    } catch (error) {
        await stream.abort().catch(() => undefined);
        throw error;
    }
}

async function probeSwap(dir: FileSystemDirectoryHandle) {
    const name = 'swap.bin';
    await writeSwap(dir, name, new Uint8Array([1, 2]));
    await writeSwap(dir, name, new Uint8Array([3]));
    const file = await dir.getFileHandle(name);
    const stream = await file.createWritable();
    try {
        await stream.write(new Uint8Array([4]));
    } finally {
        await stream.abort();
    }
    const bytes = new Uint8Array(await (await file.getFile()).arrayBuffer());
    if (bytes.length !== 1 || bytes[0] !== 3) {
        throw new Error('OPFS atomic replacement unavailable');
    }
}

// Temporary file, flush, close, then the two-argument move on engines supporting it.
async function writeAtomic(path: string, bytes: Uint8Array) {
    const { dirs, name } = split(path);
    const dir = await directory(dirs, true);
    if (useWritableSwap) {
        return writeSwap(dir, name, bytes);
    }
    return writeByMove(dir, name, bytes, false);
}

async function writeByMove(dir: FileSystemDirectoryHandle, name: string, bytes: Uint8Array, probe: boolean) {
    const tempName = `${name}.${crypto.randomUUID()}.tmp`;
    const temp = await dir.getFileHandle(tempName, { create: true });
    let moving = false;
    try {
        const handle = await temp.createSyncAccessHandle();
        try {
            handle.truncate(0);
            writeAll(handle, bytes, 0);
            handle.flush();
        } finally {
            handle.close();
        }
        moving = true;
        await (temp as FileSystemFileHandle & { move(dir: FileSystemDirectoryHandle, name: string): Promise<void> }).move(dir, name);
    } catch (error) {
        await dir.removeEntry(tempName).catch(() => undefined);
        // WebView 124 denies rename even after a successful sync write. Neither
        // startup storage denial nor an actual manifest failure is recoverable here.
        if (
            typeof __EVB_ALLOW_OPFS_SWAP_PROBE__ !== 'undefined' &&
            __EVB_ALLOW_OPFS_SWAP_PROBE__ &&
            probe &&
            moving &&
            error instanceof DOMException &&
            error.name === 'NotAllowedError'
        ) {
            await probeSwap(dir);
            useWritableSwap = true;
            return;
        }
        throw error;
    }
}

/** How long a removal waits for a file a stopped worker still holds: termination releases its handles later. */
const REMOVE_LOCKED_WAIT_MS = 10_000;
const REMOVE_RETRY_MS = 100;

/** Another context holds the file: Chromium refuses to remove a file with an open access handle. */
function isHeld(error: unknown) {
    return error instanceof DOMException && (error.name === 'NoModificationAllowedError' || error.name === 'InvalidModificationError');
}

async function retryRemoval(removeEntry: () => Promise<void>) {
    const deadline = Date.now() + REMOVE_LOCKED_WAIT_MS;
    for (;;) {
        try {
            await removeEntry();
            return;
        } catch (error) {
            if (isMissing(error)) {
                return;
            }
            if (!isHeld(error) || Date.now() >= deadline) {
                throw error;
            }
        }
        await new Promise((resolve) => setTimeout(resolve, REMOVE_RETRY_MS));
    }
}

function remove(path: string) {
    dropPathCheckpoints(path);
    const { dirs, name } = split(path);
    return retryRemoval(async () => (await directory(dirs, false)).removeEntry(name, { recursive: true }));
}

async function finishCombineScratch(path: string, output?: string, waitForRelease = false) {
    dropPathCheckpoints(path);
    if (output !== undefined) {
        dropPathCheckpoints(output);
    }
    const { dirs, name } = split(path);
    const finish = async () => {
        const dir = await directory(dirs, false);
        const file = await dir.getFileHandle(name);
        // A stopped writer may still own the entry even after Worker.terminate() returned.
        const handle = await file.createSyncAccessHandle();
        handle.close();
        if (output === undefined) {
            await dir.removeEntry(name);
        } else if (useWritableSwap) {
            // A scratch output is a fresh, unpublished revision. Stream it
            // into its new file before retiring the worker's original.
            await writeNew(output, storeChunks(path));
            await dir.removeEntry(name).catch(() => undefined);
        } else {
            const target = split(output);
            await (file as FileSystemFileHandle & { move(dir: FileSystemDirectoryHandle, name: string): Promise<void> }).move(
                await directory(target.dirs, false),
                target.name,
            );
        }
    };
    if (waitForRelease) {
        await retryRemoval(finish);
    } else {
        await finish();
    }
}

const operations = {
    async probe(): Promise<boolean> {
        const path = `probe-${crypto.randomUUID()}`;
        try {
            await writeByMove(await directory([path], true), 'probe.bin', new Uint8Array([1]), true);
        } finally {
            await remove(path).catch(() => undefined);
        }
        return true;
    },
    async list(dir: string) {
        try {
            const names: string[] = [];
            for await (const name of (await directory(dir === '' ? [] : dir.split('/'), false)).keys()) {
                names.push(name);
            }
            return names;
        } catch (error) {
            if (isMissing(error)) {
                return [];
            }
            throw error;
        }
    },
    async read(path: string) {
        const { dirs, name } = split(path);
        const blob = await (await (await directory(dirs, false)).getFileHandle(name)).getFile();
        return new Uint8Array(await blob.arrayBuffer());
    },
    writeAtomic,
    async open(path: string) {
        if (openPaths.has(path)) {
            throw new Error(`Store file is already open: ${path}`);
        }
        const handle = await openHandle(path);
        const id = nextFileId++;
        handles.set(id, handle);
        openPaths.set(path, id);
        const checkpoint = pathCheckpoints.get(path);
        pathCheckpoints.delete(path);
        if (checkpoint && handle.getSize() >= checkpoint.offset) {
            handleCheckpoints.set(id, checkpoint);
        }
        return id;
    },
    async size(id: number) {
        return file(id).getSize();
    },
    async readAt(id: number, offset: number, length: number) {
        const handle = file(id);
        const bytes = new Uint8Array(Math.max(0, Math.min(length, handle.getSize() - offset)));
        const read = handle.read(bytes, { at: offset });
        return bytes.subarray(0, read);
    },
    /** The content witness of the first `length` bytes, resuming from any valid 64 KiB-aligned prefix checkpoint. */
    async witness(id: number, length: number) {
        const handle = file(id);
        const cached = handleCheckpoints.get(id);
        const startCheckpoint = cached && cached.offset <= length ? cached : undefined;
        const hasher = createContentHasher(startCheckpoint);
        let buffer = new Uint8Array();
        for (let offset = startCheckpoint?.offset ?? 0; offset < length; offset += COPY_BYTES) {
            const expected = Math.min(COPY_BYTES, length - offset);
            if (buffer.byteLength < expected) {
                buffer = new Uint8Array(expected);
            }
            const view = buffer.subarray(0, expected);
            const read = handle.read(view, { at: offset });
            if (read !== expected) {
                throw new Error(`Content ended at ${offset + read} of ${length} bytes`);
            }
            await hasher.update(view);
        }
        const witness = await hasher.finish();
        const nextCheckpoint = hasher.checkpoint();
        if (nextCheckpoint && (!cached || nextCheckpoint.offset > cached.offset)) {
            handleCheckpoints.set(id, nextCheckpoint);
        }
        return witness;
    },
    /** The content witness of a Blob, such as the file a Save just wrote, read by range in this worker. */
    witnessBlob(blob: Blob, options?: IOpfsWitnessBlobOptions) {
        return witnessBlobWithOptions(blob, options);
    },
    async cancelWitnessJob(jobId: number) {
        const job = activeWitnessJobs.get(jobId);
        if (!job) {
            return;
        }
        job.cancelled = true;
        job.wake?.();
    },
    async promoteWitnessJob(jobId: number) {
        const job = activeWitnessJobs.get(jobId);
        if (!job) {
            return;
        }
        job.background = false;
        job.wake?.();
    },
    async notifyPageReadActivity() {
        markPageReadActivity();
    },
    async writeAt(id: number, offset: number, bytes: Uint8Array) {
        const checkpoint = handleCheckpoints.get(id);
        if (checkpoint && offset < checkpoint.offset) {
            handleCheckpoints.delete(id);
        }
        writeAll(file(id), bytes, offset);
    },
    async truncate(id: number, length: number) {
        const checkpoint = handleCheckpoints.get(id);
        if (checkpoint && length < checkpoint.offset) {
            handleCheckpoints.delete(id);
        }
        file(id).truncate(length);
    },
    async flush(id: number) {
        file(id).flush();
    },
    async close(id: number) {
        handleCheckpoints.delete(id);
        const handle = handles.get(id);
        if (!handle) {
            return;
        }
        handle.close();
        handles.delete(id);
        for (const [path, openId] of openPaths) {
            if (openId === id) {
                openPaths.delete(path);
            }
        }
    },
    copyIn: (source: Blob | string, path: string, witness = false) =>
        writeNew(path, typeof source === 'string' ? storeChunks(source) : blobChunks(source), witness ? createContentHasher() : undefined),
    async copyPrefix(from: string, to: string, length: number) {
        if (!Number.isSafeInteger(length) || length < 0) {
            throw new Error(`Invalid copy length: ${length}`);
        }
        await writeNew(to, storeChunks(from, length));
    },
    finishCombineScratch,
    remove,
} satisfies TOpfsOperationsContract;

export type TOpfsOperations = typeof operations;

export type TOpfsRequest<K extends keyof TOpfsOperations = keyof TOpfsOperations> = {
    [P in K]: {
        id: number;
        op: P;
        args: Parameters<TOpfsOperations[P]>;
    };
}[K];

function unknownOperation(request: never): never {
    const op = typeof request === 'object' && request !== null ? Reflect.get(request, 'op') : undefined;
    throw new Error(`Unknown store operation: ${String(op)}`);
}

function invokeOperation(request: TOpfsRequest): unknown {
    switch (request.op) {
        case 'probe':
            return operations.probe(...request.args);
        case 'list':
            return operations.list(...request.args);
        case 'read':
            markPageReadActivity();
            return operations.read(...request.args);
        case 'writeAtomic':
            return operations.writeAtomic(...request.args);
        case 'open':
            markPageReadActivity();
            return operations.open(...request.args);
        case 'size':
            markPageReadActivity();
            return operations.size(...request.args);
        case 'readAt':
            markPageReadActivity();
            return operations.readAt(...request.args);
        case 'witness':
            return operations.witness(...request.args);
        case 'witnessBlob':
            return operations.witnessBlob(...request.args);
        case 'cancelWitnessJob':
            return operations.cancelWitnessJob(...request.args);
        case 'promoteWitnessJob':
            return operations.promoteWitnessJob(...request.args);
        case 'notifyPageReadActivity':
            return operations.notifyPageReadActivity(...request.args);
        case 'writeAt':
            return operations.writeAt(...request.args);
        case 'truncate':
            return operations.truncate(...request.args);
        case 'flush':
            return operations.flush(...request.args);
        case 'close':
            return operations.close(...request.args);
        case 'copyIn':
            return operations.copyIn(...request.args);
        case 'copyPrefix':
            return operations.copyPrefix(...request.args);
        case 'finishCombineScratch':
            return operations.finishCombineScratch(...request.args);
        case 'remove':
            return operations.remove(...request.args);
        default:
            return unknownOperation(request);
    }
}

self.addEventListener('messageerror', () => {
    self.postMessage({
        transportError: {
            name: 'StoreTransportError',
            message: 'The document store worker could not deserialize a request',
        },
    });
});

self.addEventListener('message', (event: MessageEvent<TOpfsRequest>) => {
    const request = event.data;
    const { id } = request;
    void (async () => {
        let result: unknown;
        let failed: IOpfsSerializedError | null = null;
        try {
            result = await invokeOperation(request);
        } catch (error) {
            const { name, message } = error instanceof Error ? error : new Error(String(error));
            // Engines name a full store differently; the window tests the standard name.
            failed = { name: isStorageQuotaError(error) ? 'QuotaExceededError' : name, message };
        }
        try {
            if (failed) {
                self.postMessage({ id, error: failed } satisfies IOpfsResponse);
            } else {
                const transfer =
                    result instanceof Uint8Array &&
                    result.byteOffset === 0 &&
                    result.byteLength === result.buffer.byteLength &&
                    result.buffer instanceof ArrayBuffer
                        ? [result.buffer]
                        : [];
                self.postMessage({ id, result } satisfies IOpfsResponse, { transfer });
            }
        } catch (replyError) {
            const message = replyError instanceof Error ? replyError.message : String(replyError);
            try {
                self.postMessage({
                    id,
                    transportError: {
                        name: 'StoreTransportError',
                        message: `The document store worker could not deliver reply for ${request.op}: ${message}`,
                    },
                } satisfies IOpfsResponse);
            } catch {
                self.setTimeout(() => {
                    throw replyError;
                }, 0);
            }
        }
    })();
});
