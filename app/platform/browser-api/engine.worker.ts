/// <reference lib="webworker" />
import '@app/platform/legacyBrowserBuiltins';
import { browserWasmPath } from '@app/platform/browser/browserWasmAssets';
import { createNativeWasmToolLoader } from '@app/platform/browser/nativeWasmTool';
import { NativeWasmThreadStartError } from '@app/platform/browser/nativeWasmThreadedTool';
import { flushPrecompiledWasmModuleReports, handlePrecompiledWasmModuleMessage } from '@app/platform/browser/loadWasmWithDeadline';
import { opfsFileHandle } from '@app/platform/browser/opfsFileHandle';
import { fillCheckedWasmCryptoRandom } from '@contracts/getCheckedWasmMemoryView';
import { readEngineEvent } from '@contracts/engine';
import type { Event, Job, Request } from '@contracts/engine.generated';

declare const self: DedicatedWorkerGlobalScope;

export interface IEngineWorkerOutputStage {
    path: string;
    stageDir: string;
    stageName: string;
}

export interface IEngineWorkerRequest {
    job: Job;
    inputs: readonly Blob[];
    scratch: string;
    allowThreads?: boolean | undefined;
    keepAlive?: boolean | undefined;
    output?: IEngineWorkerOutputStage | undefined;
}

export type TEngineWorkerReply =
    | { type: 'thread'; port: MessagePort }
    | { type: 'result'; result: Extract<Event, { type: 'result' }>['result']; output: Blob | null; staged?: boolean }
    | Exclude<Event, { type: 'result' }>;

function send(reply: TEngineWorkerReply) {
    self.postMessage(reply, reply.type === 'thread' ? [reply.port] : []);
}

async function sendFinal(reply: TEngineWorkerReply) {
    await flushPrecompiledWasmModuleReports();
    send(reply);
}

function createFiles(inputs: readonly Blob[]) {
    const reader = new FileReaderSync();
    const decoder = new TextDecoder();
    const handles = new Map<string, number>();
    const files = new Map<number, Blob[]>();
    let stage: FileSystemSyncAccessHandle | undefined;
    let stageDir: FileSystemDirectoryHandle | undefined;
    let stageName: string | undefined;
    let stageIndex = -1;
    let position = 0;
    let next = inputs.length;
    function get(index: number) {
        const chunks = files.get(index);
        if (!chunks) {
            return inputs[index];
        }
        if (chunks.length !== 1) {
            files.set(index, [new Blob(chunks)]);
        }
        return files.get(index)?.[0];
    }

    function writeStage(bytes: Uint8Array) {
        if (!stage || stage.write(bytes, { at: position }) !== bytes.byteLength) {
            throw new DOMException('The document store is full', 'QuotaExceededError');
        }
        position += bytes.byteLength;
    }
    function sourceLen(index: number) {
        return index === stageIndex && stage ? position : (get(index)?.size ?? -1);
    }

    function sourceRead(memory: () => WebAssembly.Memory, index: number, offset: number, ptr: number, len: number) {
        const view = (p: number, l: number) => new Uint8Array(memory().buffer, p >>> 0, l >>> 0);
        if (stage && index === stageIndex) {
            const target = view(ptr, len);
            return stage.read(target, { at: offset }) === target.byteLength ? 0 : -1;
        }
        const file = get(index);
        if (!file || offset + len > file.size) {
            return -1;
        }
        const target = view(ptr, len);
        // Never materialize a second copy of a document in JS memory.
        for (let at = 0; at < target.length; at += 1024 * 1024) {
            const part = file.slice(offset + at, offset + Math.min(target.length, at + 1024 * 1024));
            target.set(new Uint8Array(reader.readAsArrayBuffer(part)), at);
        }
        return 0;
    }

    function open(memory: () => WebAssembly.Memory, ptr: number, len: number, create: number) {
        const view = (p: number, l: number) => new Uint8Array(memory().buffer, p >>> 0, l >>> 0);
        const path = decoder.decode(view(ptr, len).slice());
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
                const chunk = 1024 * 1024;
                for (let offset = 0; offset < base.size; offset += chunk) {
                    writeStage(new Uint8Array(reader.readAsArrayBuffer(base.slice(offset, offset + chunk))));
                }
            }
        } else {
            files.set(index, base ? [base] : []);
        }
        return index;
    }

    function write(memory: () => WebAssembly.Memory, index: number, ptr: number, len: number) {
        const view = (p: number, l: number) => new Uint8Array(memory().buffer, p >>> 0, l >>> 0);
        if (index === stageIndex && stage) {
            writeStage(view(ptr, len));
            return 0;
        }
        const file = files.get(index);
        if (!file) {
            return -1;
        }
        file.push(new Blob([view(ptr, len).slice()]));
        return 0;
    }

    function move(memory: () => WebAssembly.Memory, ptr: number, len: number, to: number, toLen: number) {
        const view = (p: number, l: number) => new Uint8Array(memory().buffer, p >>> 0, l >>> 0);
        const from = decoder.decode(view(ptr, len).slice());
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
        const dest = decoder.decode(view(to, toLen).slice());
        const previous = handles.get(dest);
        if (previous !== undefined) {
            files.delete(previous);
        }
        handles.set(dest, index);
        return 0;
    }

    function imports(memory: () => WebAssembly.Memory) {
        return {
            env: { evb_now_ms: () => performance.now() },
            evb_host: {
                evb_host_random_fill: (ptr: number, len: number) => fillCheckedWasmCryptoRandom(memory, ptr, len),
                evb_host_source_len: sourceLen,
                evb_host_source_read: (index: number, offset: number, ptr: number, len: number) =>
                    sourceRead(memory, index, offset, ptr, len),
                evb_host_open: (ptr: number, len: number, create: number) => open(memory, ptr, len, create),
                evb_host_write: (index: number, ptr: number, len: number) => write(memory, index, ptr, len),
                evb_host_move: (ptr: number, len: number, to: number, toLen: number) => move(memory, ptr, len, to, toLen),
                evb_host_progress(completed: number, total: number) {
                    send({ type: 'progress', completed, total });
                },
            },
        };
    }
    return {
        imports,
        sourceLen,
        sourceRead,
        open,
        write,
        move,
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
        result(path: string): { output: Blob | null; staged: boolean } {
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
            const blob = get(index ?? -1);
            if (!blob) {
                throw new Error('The engine did not finish its output file');
            }
            return { output: blob, staged: false };
        },
    };
}

let activeSerialFiles: ReturnType<typeof createFiles> | null = null;
let serialLoader: ReturnType<typeof createNativeWasmToolLoader> | null = null;

function getSerialLoader() {
    serialLoader ??= createNativeWasmToolLoader({
        prefix: 'evb_engine',
        runExport: 'run',
        label: 'document engine',
        path: browserWasmPath('evb-engine.wasm'),
        maxRequestBytes: 64 * 1024 * 1024,
        maxOutputBytes: 128 * 1024 * 1024,
        imports(memory) {
            return {
                env: { evb_now_ms: () => performance.now() },
                evb_host: {
                    evb_host_random_fill: (ptr: number, len: number) => fillCheckedWasmCryptoRandom(memory, ptr, len),
                    evb_host_source_len: (index: number) => activeSerialFiles?.sourceLen(index) ?? -1,
                    evb_host_source_read: (index: number, offset: number, ptr: number, len: number) =>
                        activeSerialFiles?.sourceRead(memory, index, offset, ptr, len) ?? -1,
                    evb_host_open: (ptr: number, len: number, create: number) => activeSerialFiles?.open(memory, ptr, len, create) ?? -1,
                    evb_host_write: (index: number, ptr: number, len: number) => activeSerialFiles?.write(memory, index, ptr, len) ?? -1,
                    evb_host_move: (ptr: number, len: number, to: number, toLen: number) =>
                        activeSerialFiles?.move(memory, ptr, len, to, toLen) ?? -1,
                    evb_host_progress: (completed: number, total: number) => send({ type: 'progress', completed, total }),
                },
            };
        },
    });
    return serialLoader;
}

async function run({ inputs, scratch, job, allowThreads, keepAlive, output }: IEngineWorkerRequest) {
    const files = createFiles(inputs);
    const cores = navigator.hardwareConcurrency || 1;
    const threaded =
        allowThreads !== false &&
        self.crossOriginIsolated &&
        typeof SharedArrayBuffer === 'function' &&
        cores > 1 &&
        job.kind.startsWith('scan-');
    const reuseInstance = keepAlive === true && !threaded && !output;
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
                              send({ type: 'thread', port: port1 });
                              return port2;
                          },
                      },
                  }
                : {}),
        });
    let loader = reuseInstance ? getSerialLoader() : createLoader(threaded);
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
        let response: ReturnType<typeof loader.callLoaded>;
        if (reuseInstance) {
            activeSerialFiles = files;
            try {
                response = loader.callLoaded(tool, new TextEncoder().encode(JSON.stringify(request)), { rethrowNonTrapErrors: true });
            } catch (error) {
                // An unwound JS exception leaves the WASM request slot unreleased; discard the instance.
                loader.discard(tool);
                throw error;
            } finally {
                activeSerialFiles = null;
            }
        } else {
            response = loader.callLoaded(tool, new TextEncoder().encode(JSON.stringify(request)), { rethrowNonTrapErrors: true });
        }
        if (response.status === 'failed') {
            await files.discard();
            await sendFinal({ type: 'error', code: response.error.code, message: response.error.message });
            return;
        }
        const event = readEngineEvent(new TextDecoder().decode(response.output));
        if (event.type === 'result') {
            const finished = event.result.output === null ? { output: null, staged: false } : files.result(event.result.output);
            if (!finished.staged) {
                await files.discard();
            }
            await sendFinal({ ...event, output: finished.output, ...(finished.staged ? { staged: true } : {}) });
        } else {
            await files.discard();
            await sendFinal(event);
        }
    } finally {
        await files.discard();
        if (!reuseInstance) {
            loader.discard();
        }
    }
}

self.addEventListener('message', (event: MessageEvent<IEngineWorkerRequest>) => {
    if (handlePrecompiledWasmModuleMessage(event.data)) {
        return;
    }
    void run(event.data).catch(async (error: unknown) => {
        const code =
            error instanceof DOMException && error.name === 'QuotaExceededError'
                ? 'storage-full'
                : (error instanceof DOMException || error instanceof Error) && error.name === 'NotReadableError'
                  ? 'NotReadableError'
                  : 'io';
        await sendFinal({ type: 'error', code, message: error instanceof Error ? error.message : String(error) });
    });
});
