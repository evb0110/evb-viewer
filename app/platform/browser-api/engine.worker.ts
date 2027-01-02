/// <reference lib="webworker" />
import '@app/platform/legacyBrowserBuiltins';
import { browserWasmPath } from '@app/platform/browser/browserWasmAssets';
import { createNativeWasmToolLoader } from '@app/platform/browser/nativeWasmTool';
import { NativeWasmThreadStartError } from '@app/platform/browser/nativeWasmThreadedTool';
import {
    flushPrecompiledWasmModuleReports,
    handlePrecompiledWasmModuleMessage,
    wasmMemoryHighWaterBytes,
} from '@app/platform/browser/loadWasmWithDeadline';
import { opfsFileHandle } from '@app/platform/browser/opfsFileHandle';
import { toTransferableUint8Array } from '@app/platform/browser/toTransferableUint8Array';
import { fillCheckedWasmCryptoRandom } from '@contracts/getCheckedWasmMemoryView';
import { readEngineEvent } from '@contracts/engine';
import type { Event, Job, Request } from '@contracts/engine.generated';

declare const self: DedicatedWorkerGlobalScope;

const SOURCE_BLOCK_BYTES = 64 * 1024;
const SOURCE_CACHE_MAX_BLOCKS = 64;
const SOURCE_CACHE_MAX_READ_BYTES = 256 * 1024;
const INTERACTIVE_WASM_HIGH_WATER_BYTES = 64 * 1024 * 1024;

export interface IEngineWorkerOutputStage {
    path: string;
    stageDir: string;
    stageName: string;
}

export interface IEngineWorkerRequest {
    requestId?: number | undefined;
    keepAlive?: boolean | undefined;
    sourceCacheKey?: string | undefined;
    preferBuffer?: boolean | undefined;
    job: Job;
    inputs: readonly Blob[];
    scratch: string;
    allowThreads?: boolean | undefined;
    output?: IEngineWorkerOutputStage | undefined;
}

export type TEngineWorkerReply =
    | { requestId?: number | undefined; type: 'thread'; port: MessagePort }
    | { requestId?: number | undefined; type: 'checkpoint'; page: number; blob: Blob }
    | {
          requestId?: number | undefined;
          type: 'result';
          result: Extract<Event, { type: 'result' }>['result'];
          output: Blob | null;
          outputBytes?: Uint8Array<ArrayBuffer> | undefined;
          staged?: boolean;
      }
    | (Exclude<Event, { type: 'result' }> & { requestId?: number | undefined });

interface ISourceBlockCache {
    key: string | Blob | null;
    size: number;
    blocks: Map<number, Uint8Array>;
}

const persistentBlockCache: ISourceBlockCache = {
    key: null,
    size: -1,
    blocks: new Map(),
};

function send(reply: TEngineWorkerReply) {
    if (reply.type === 'thread') {
        self.postMessage(reply, [reply.port]);
    } else if (reply.type === 'result' && reply.outputBytes) {
        self.postMessage(reply, [reply.outputBytes.buffer]);
    } else {
        self.postMessage(reply);
    }
}

async function sendFinal(reply: TEngineWorkerReply) {
    await flushPrecompiledWasmModuleReports();
    send(reply);
}

function concatUint8Arrays(chunks: readonly Uint8Array[]): Uint8Array<ArrayBuffer> {
    if (chunks.length === 1) {
        return toTransferableUint8Array(chunks[0]!);
    }
    let total = 0;
    for (const chunk of chunks) {
        total += chunk.byteLength;
    }
    const combined = new Uint8Array(total);
    let offset = 0;
    for (const chunk of chunks) {
        combined.set(chunk, offset);
        offset += chunk.byteLength;
    }
    return combined;
}

function readCachedInputRange(
    reader: FileReaderSync,
    file: Blob,
    offset: number,
    target: Uint8Array,
    cache: ISourceBlockCache | null,
    cacheKey: string | Blob,
) {
    if (!cache || target.length === 0 || target.length > SOURCE_CACHE_MAX_READ_BYTES) {
        // Never materialize a second copy of a document in JS memory.
        for (let at = 0; at < target.length; at += 1024 * 1024) {
            const part = file.slice(offset + at, offset + Math.min(target.length, at + 1024 * 1024));
            target.set(new Uint8Array(reader.readAsArrayBuffer(part)), at);
        }
        return;
    }
    if (cache.key !== cacheKey || cache.size !== file.size) {
        cache.blocks.clear();
        cache.key = cacheKey;
        cache.size = file.size;
    }
    const end = offset + target.length;
    const firstBlock = Math.floor(offset / SOURCE_BLOCK_BYTES);
    const lastBlock = Math.floor((end - 1) / SOURCE_BLOCK_BYTES);
    let destOffset = 0;
    for (let blockIndex = firstBlock; blockIndex <= lastBlock; blockIndex += 1) {
        let block = cache.blocks.get(blockIndex);
        if (block !== undefined) {
            cache.blocks.delete(blockIndex);
            cache.blocks.set(blockIndex, block);
        } else {
            const blockStart = blockIndex * SOURCE_BLOCK_BYTES;
            const blockEnd = Math.min(file.size, blockStart + SOURCE_BLOCK_BYTES);
            block = new Uint8Array(reader.readAsArrayBuffer(file.slice(blockStart, blockEnd)));
            if (cache.blocks.size >= SOURCE_CACHE_MAX_BLOCKS) {
                const oldest = cache.blocks.keys().next().value;
                if (oldest !== undefined) {
                    cache.blocks.delete(oldest);
                }
            }
            cache.blocks.set(blockIndex, block);
        }
        const blockStart = blockIndex * SOURCE_BLOCK_BYTES;
        const copyStart = Math.max(offset, blockStart) - blockStart;
        const copyEnd = Math.min(end, blockStart + block.byteLength) - blockStart;
        target.set(block.subarray(copyStart, copyEnd), destOffset);
        destOffset += copyEnd - copyStart;
    }
}

interface IEngineFileHandle {
    blobParts?: Blob[];
    byteChunks?: Uint8Array[];
    byteLength: number;
}

function createFiles(
    inputs: readonly Blob[],
    options: {
        requestId?: number | undefined;
        blockCache?: ISourceBlockCache | null | undefined;
        sourceCacheKey?: string | undefined;
        onCheckpoint?: ((page: number, blob: Blob) => void) | undefined;
    } = {},
) {
    const reader = new FileReaderSync();
    const decoder = new TextDecoder();
    const handles = new Map<string, number>();
    const files = new Map<number, IEngineFileHandle>();
    let stage: FileSystemSyncAccessHandle | undefined;
    let stageDir: FileSystemDirectoryHandle | undefined;
    let stageName: string | undefined;
    let stageIndex = -1;
    let position = 0;
    let next = inputs.length;
    const blockCache = options.blockCache ?? null;
    const primaryCacheKey: string | Blob | undefined = options.sourceCacheKey ?? inputs[0];

    function getBlob(index: number) {
        const entry = files.get(index);
        if (!entry) {
            return inputs[index];
        }
        if (entry.blobParts) {
            if (entry.blobParts.length !== 1) {
                entry.blobParts = [new Blob(entry.blobParts)];
            }
            return entry.blobParts[0];
        }
        const blob = new Blob((entry.byteChunks ?? []) as BlobPart[]);
        entry.blobParts = [blob];
        delete entry.byteChunks;
        return blob;
    }

    function readEntryBytes(entry: IEngineFileHandle, offset: number, target: Uint8Array): boolean {
        if (!entry.byteChunks) {
            return false;
        }
        let cursor = 0;
        let remaining = target.byteLength;
        let destOffset = 0;
        for (const chunk of entry.byteChunks) {
            const chunkEnd = cursor + chunk.byteLength;
            if (offset < chunkEnd && remaining > 0) {
                const start = Math.max(0, offset - cursor);
                const count = Math.min(remaining, chunk.byteLength - start);
                target.set(chunk.subarray(start, start + count), destOffset);
                destOffset += count;
                remaining -= count;
                if (remaining === 0) {
                    return true;
                }
            }
            cursor = chunkEnd;
        }
        return remaining === 0;
    }

    function writeStage(bytes: Uint8Array) {
        if (!stage || stage.write(bytes, { at: position }) !== bytes.byteLength) {
            throw new DOMException('The document store is full', 'QuotaExceededError');
        }
        position += bytes.byteLength;
    }
    function copyToStage(file: Blob) {
        const chunk = 1024 * 1024;
        for (let offset = 0; offset < file.size; offset += chunk) {
            writeStage(new Uint8Array(reader.readAsArrayBuffer(file.slice(offset, offset + chunk))));
        }
    }
    function hostHandlers(memory: () => WebAssembly.Memory) {
        const view = (ptr: number, len: number) => new Uint8Array(memory().buffer, ptr >>> 0, len >>> 0);
        const name = (ptr: number, len: number) => decoder.decode(view(ptr, len).slice());
        return {
            evb_host_random_fill: (ptr: number, len: number) => fillCheckedWasmCryptoRandom(memory, ptr, len),
            evb_host_source_len: (index: number) => {
                if (index === stageIndex && stage) {
                    return position;
                }
                const entry = files.get(index);
                if (entry) {
                    return entry.byteLength;
                }
                return inputs[index]?.size ?? -1;
            },
            evb_host_source_read(index: number, offset: number, ptr: number, len: number) {
                if (stage && index === stageIndex) {
                    const target = view(ptr, len);
                    return stage.read(target, { at: offset }) === target.byteLength ? 0 : -1;
                }
                const entry = files.get(index);
                if (entry) {
                    if (offset < 0 || offset + len > entry.byteLength) {
                        return -1;
                    }
                    const target = view(ptr, len);
                    if (entry.byteChunks) {
                        return readEntryBytes(entry, offset, target) ? 0 : -1;
                    }
                    const file = getBlob(index);
                    if (!file) {
                        return -1;
                    }
                    for (let at = 0; at < target.length; at += 1024 * 1024) {
                        const part = file.slice(offset + at, offset + Math.min(target.length, at + 1024 * 1024));
                        target.set(new Uint8Array(reader.readAsArrayBuffer(part)), at);
                    }
                    return 0;
                }
                const file = inputs[index];
                if (!file || offset < 0 || offset + len > file.size) {
                    return -1;
                }
                const target = view(ptr, len);
                readCachedInputRange(reader, file, offset, target, index === 0 ? blockCache : null, primaryCacheKey ?? file);
                return 0;
            },
            evb_host_open(ptr: number, len: number, create: number) {
                const path = name(ptr, len);
                if (!create) {
                    return handles.get(path) ?? -1;
                }
                const index = handles.get(path) ?? next++;
                handles.set(path, index);
                // Mode 2 starts an incremental revision from input zero.
                const base = create === 2 ? inputs[0] : undefined;
                if (stage && path.endsWith('/output')) {
                    stageIndex = index;
                    position = 0;
                    stage.truncate(0);
                    if (base) {
                        copyToStage(base);
                    }
                } else if (base) {
                    files.set(index, { blobParts: [base], byteLength: base.size });
                } else {
                    files.set(index, { byteChunks: [], byteLength: 0 });
                }
                return index;
            },
            evb_host_write(index: number, ptr: number, len: number) {
                if (index === stageIndex && stage) {
                    writeStage(view(ptr, len));
                    return 0;
                }
                const entry = files.get(index);
                if (!entry) {
                    return -1;
                }
                const chunk = view(ptr, len).slice();
                if (entry.blobParts) {
                    entry.blobParts.push(new Blob([chunk]));
                } else {
                    entry.byteChunks ??= [];
                    entry.byteChunks.push(chunk);
                }
                entry.byteLength += chunk.byteLength;
                return 0;
            },
            evb_host_move(ptr: number, len: number, to: number, toLen: number) {
                const from = name(ptr, len);
                const index = handles.get(from);
                handles.delete(from);
                if (toLen === 0) {
                    if (index !== undefined) {
                        files.delete(index);
                    }
                    return 0;
                }
                if (index === undefined) {
                    return -1;
                }
                const dest = name(to, toLen);
                const previous = handles.get(dest);
                if (previous !== undefined) {
                    files.delete(previous);
                }
                handles.set(dest, index);
                const page = options.onCheckpoint ? /(?:^|\/)page-(\d+)\.json$/.exec(dest)?.[1] : undefined;
                const chunks = page !== undefined ? files.get(index)?.byteChunks : undefined;
                if (chunks) {
                    options.onCheckpoint!(Number(page), new Blob(chunks as BlobPart[]));
                }
                // A job may build its result under another name. Only the stage reaches the output file.
                if (stage && index !== stageIndex && dest.endsWith('/output')) {
                    const file = getBlob(index);
                    if (!file) {
                        return -1;
                    }
                    stageIndex = index;
                    position = 0;
                    stage.truncate(0);
                    copyToStage(file);
                    files.delete(index);
                }
                return 0;
            },
            evb_host_progress(completed: number, total: number) {
                send({ ...(options.requestId === undefined ? {} : { requestId: options.requestId }), type: 'progress', completed, total });
            },
        };
    }
    function imports(memory: () => WebAssembly.Memory) {
        return {
            env: { evb_now_ms: () => performance.now() },
            evb_host: hostHandlers(memory),
        };
    }
    return {
        imports,
        hostHandlers,
        async prepare({ path, stageDir: dirName, stageName: name }: IEngineWorkerOutputStage) {
            // Create the destination entry without taking a sync access handle on it.
            // Only the private stage file is locked by this worker, so terminating it on
            // cancel never leaves the caller's output path locked.
            await opfsFileHandle(path, true);
            const root = await navigator.storage.getDirectory();
            const dir = await root.getDirectoryHandle(dirName, { create: true });
            const handle = await dir.getFileHandle(name, { create: true });
            stageDir = dir;
            stageName = name;
            stage = await handle.createSyncAccessHandle();
        },
        async discard() {
            const handle = stage;
            stage = undefined;
            const dir = stageDir;
            const name = stageName;
            stageDir = undefined;
            stageName = undefined;
            if (handle) {
                try {
                    handle.truncate(0);
                    handle.flush();
                } catch {
                    // Best-effort reclaim before closing and removing the private stage file.
                } finally {
                    handle.close();
                }
            }
            if (dir && name) {
                await dir.removeEntry(name).catch(() => undefined);
            }
        },
        result(
            path: string,
            preferBuffer = false,
        ): { output: Blob | null; outputBytes?: Uint8Array<ArrayBuffer> | undefined; staged: boolean } {
            const index = handles.get(path);
            if (stage && index === stageIndex) {
                stage.flush();
                if (stage.getSize() !== position) {
                    throw new DOMException('The document store did not retain the complete file', 'QuotaExceededError');
                }
                stage.close();
                stage = undefined;
                stageDir = undefined;
                stageName = undefined;
                return { output: null, staged: true };
            }
            const entry = index === undefined ? undefined : files.get(index);
            if (preferBuffer && entry?.byteChunks) {
                return { output: null, outputBytes: concatUint8Arrays(entry.byteChunks), staged: false };
            }
            const blob = getBlob(index ?? -1);
            if (!blob) {
                throw new Error('The engine did not finish its output file');
            }
            return { output: blob, staged: false };
        },
    };
}

let activePersistentHost: ReturnType<ReturnType<typeof createFiles>['hostHandlers']> | null = null;
let persistentLoader: ReturnType<typeof createNativeWasmToolLoader> | null = null;

function ensurePersistentLoader() {
    persistentLoader ??= createNativeWasmToolLoader({
        prefix: 'evb_engine',
        runExport: 'run',
        label: 'document engine',
        path: browserWasmPath('evb-engine.wasm'),
        maxRequestBytes: 64 * 1024 * 1024,
        maxOutputBytes: 128 * 1024 * 1024,
        imports: (memory) => ({
            env: { evb_now_ms: () => performance.now() },
            evb_host: {
                evb_host_random_fill: (ptr: number, len: number) => fillCheckedWasmCryptoRandom(memory, ptr, len),
                evb_host_source_len: (index: number) => activePersistentHost?.evb_host_source_len(index) ?? -1,
                evb_host_source_read: (index: number, offset: number, ptr: number, len: number) =>
                    activePersistentHost?.evb_host_source_read(index, offset, ptr, len) ?? -1,
                evb_host_open: (ptr: number, len: number, create: number) => activePersistentHost?.evb_host_open(ptr, len, create) ?? -1,
                evb_host_write: (index: number, ptr: number, len: number) => activePersistentHost?.evb_host_write(index, ptr, len) ?? -1,
                evb_host_move: (ptr: number, len: number, to: number, toLen: number) =>
                    activePersistentHost?.evb_host_move(ptr, len, to, toLen) ?? -1,
                evb_host_progress: (completed: number, total: number) => activePersistentHost?.evb_host_progress(completed, total),
            },
        }),
    });
    return persistentLoader;
}

async function runPersistent({ requestId, inputs, scratch, job, sourceCacheKey, preferBuffer }: IEngineWorkerRequest) {
    const files = createFiles(inputs, {
        requestId,
        blockCache: persistentBlockCache,
        sourceCacheKey,
    });
    const loader = ensurePersistentLoader();
    const replyBase = requestId === undefined ? {} : { requestId };
    const tool = await loader.load();
    activePersistentHost = files.hostHandlers(() => tool.memory);
    try {
        const request: Request = { inputs: inputs.map((_, i) => String(i)), scratch, job, cores: 1 };
        const response = loader.callLoaded(tool, new TextEncoder().encode(JSON.stringify(request)), {
            rethrowNonTrapErrors: true,
            skipHighWaterRelease: true,
        });
        if (response.status === 'failed') {
            await sendFinal({ ...replyBase, type: 'error', code: response.error.code, message: response.error.message });
            return;
        }
        const event = readEngineEvent(new TextDecoder().decode(response.output));
        if (event.type === 'result') {
            const finished =
                event.result.output === null
                    ? { output: null, outputBytes: undefined, staged: false }
                    : files.result(event.result.output, preferBuffer === true);
            await sendFinal({
                ...replyBase,
                ...event,
                output: finished.output,
                ...(finished.outputBytes ? { outputBytes: finished.outputBytes } : {}),
            });
        } else {
            await sendFinal({ ...replyBase, ...event });
        }
    } finally {
        activePersistentHost = null;
        const limit = Math.min(INTERACTIVE_WASM_HIGH_WATER_BYTES, wasmMemoryHighWaterBytes());
        if (tool.memory.buffer.byteLength > limit) {
            loader.discard(tool);
        }
    }
}

async function run({
    requestId,
    keepAlive,
    sourceCacheKey,
    preferBuffer,
    inputs,
    scratch,
    job,
    allowThreads,
    output,
}: IEngineWorkerRequest) {
    if (keepAlive && !output) {
        await runPersistent({ requestId, keepAlive, sourceCacheKey, preferBuffer, inputs, scratch, job });
        return;
    }
    const replyBase = requestId === undefined ? {} : { requestId };
    const onCheckpoint =
        job.kind === 'ocr' && !job.options.selectOnly
            ? (page: number, blob: Blob) => send({ ...replyBase, type: 'checkpoint', page, blob })
            : undefined;
    const files = createFiles(inputs, { requestId, blockCache: job.kind === 'optimize' ? persistentBlockCache : null, onCheckpoint });
    const cores = navigator.hardwareConcurrency || 1;
    const threaded =
        allowThreads !== false &&
        self.crossOriginIsolated &&
        typeof SharedArrayBuffer === 'function' &&
        cores > 1 &&
        job.kind.startsWith('scan-');
    const createLoader = (useThreads: boolean) =>
        createNativeWasmToolLoader({
            prefix: 'evb_engine',
            runExport: 'run',
            label: 'document engine',
            path: browserWasmPath('evb-engine.wasm'),
            maxRequestBytes: 64 * 1024 * 1024,
            maxOutputBytes: 128 * 1024 * 1024,
            imports: files.imports,
            ...(useThreads
                ? {
                      threads: {
                          path: browserWasmPath('evb-engine-threads.wasm'),
                          count: Math.min(cores, 4),
                          faultPort() {
                              const { port1, port2 } = new MessageChannel();
                              send({ ...(requestId === undefined ? {} : { requestId }), type: 'thread', port: port1 });
                              return port2;
                          },
                      },
                  }
                : {}),
        });
    let loader = createLoader(threaded);
    let effectiveCores = threaded ? cores : 1;
    try {
        let tool: Awaited<ReturnType<typeof loader.load>>;
        try {
            tool = await loader.load();
        } catch (error) {
            if (!threaded || !(error instanceof NativeWasmThreadStartError)) {
                throw error;
            }
            loader.discard();
            loader = createLoader(false);
            effectiveCores = 1;
            tool = await loader.load();
        }
        const request: Request = { inputs: inputs.map((_, i) => String(i)), scratch, job, cores: effectiveCores };
        if (output) {
            await files.prepare(output);
        }
        const response = loader.callLoaded(tool, new TextEncoder().encode(JSON.stringify(request)), { rethrowNonTrapErrors: true });
        if (response.status === 'failed') {
            await files.discard();
            await sendFinal({ ...replyBase, type: 'error', code: response.error.code, message: response.error.message });
            return;
        }
        const event = readEngineEvent(new TextDecoder().decode(response.output));
        if (event.type === 'result') {
            const finished =
                event.result.output === null
                    ? { output: null, outputBytes: undefined, staged: false }
                    : files.result(event.result.output, preferBuffer === true);
            if (!finished.staged) {
                await files.discard();
            }
            await sendFinal({
                ...replyBase,
                ...event,
                output: finished.output,
                ...(finished.outputBytes ? { outputBytes: finished.outputBytes } : {}),
                ...(finished.staged ? { staged: true } : {}),
            });
        } else {
            await files.discard();
            await sendFinal({ ...replyBase, ...event });
        }
    } finally {
        await files.discard();
        loader.discard();
    }
}

let messageQueue: Promise<void> = Promise.resolve();

self.addEventListener('message', (event: MessageEvent<IEngineWorkerRequest>) => {
    if (handlePrecompiledWasmModuleMessage(event.data)) {
        return;
    }
    const request = event.data;
    const execute = () =>
        run(request).catch(async (error: unknown) => {
            const code =
                error instanceof DOMException && error.name === 'QuotaExceededError'
                    ? 'storage-full'
                    : (error instanceof DOMException || error instanceof Error) && error.name === 'NotReadableError'
                      ? 'NotReadableError'
                      : 'io';
            await sendFinal({
                ...(request.requestId === undefined ? {} : { requestId: request.requestId }),
                type: 'error',
                code,
                message: error instanceof Error ? error.message : String(error),
            });
        });
    if (request.keepAlive) {
        messageQueue = messageQueue.then(execute);
    } else {
        void execute();
    }
});
