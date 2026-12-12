import { contentWitness } from '@document-store/contentWitness';
import type { IStoreFile, IStorePort } from '@document-store/storePort';
import { handlePrecompiledWasmModuleMessage, postPrecompiledWasmModules } from '@app/platform/browser/loadWasmWithDeadline';
import {
    appendPdfMutations,
    PDF_PAGE_OPS_WASM_PATH,
    readBytesAt,
    type IOcrTextLayerAppendRequest,
    type IPdfAppendRequest,
    type IPdfAppendResult,
} from '@app/platform/browser/pdfPageEngine';
import { opfsFileHandle } from '@app/platform/browser/opfsFileHandle';
import { awaitWithAbort } from '@app/utils/asyncHelpers';
import type { IOpfsResponse, TOpfsOperations, TOpfsRequest, IOpfsSerializedError } from '@app/platform/browser/opfsStore.worker';
import type { IBrowserPageOpsWasmFailure } from '@contracts/browserPageOpsWorker';

type TPdfAppendRequest = IPdfAppendRequest | IOcrTextLayerAppendRequest;
type TWorkerStorePort = IStorePort & Pick<TOpfsOperations, 'probe' | 'witnessBlob' | 'finishCombineScratch'>;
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
const pdfAppenders = new WeakMap<
    IStoreFile,
    (base: number, request: TPdfAppendRequest, signal?: AbortSignal) => Promise<IPdfAppendResult | IBrowserPageOpsWasmFailure>
>();
let storeWorkerPort: TWorkerStorePort | null = null;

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

/** A canceled caller stops waiting; a memory file then takes no more writes. */
export function appendPdfMutationsToStoreFile(file: IStoreFile, base: number, request: TPdfAppendRequest, signal?: AbortSignal) {
    const append = pdfAppenders.get(file);
    if (!append) {
        throw new Error('This store file cannot take a PDF edit');
    }
    return awaitWithAbort(append(base, request, signal), signal);
}

export function blobContentWitness(blob: Blob) {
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
    postPrecompiledWasmModules(worker, [PDF_PAGE_OPS_WASM_PATH]);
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
        if (handlePrecompiledWasmModuleMessage(event.data)) {
            return;
        }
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
        witnessBlob: (blob) => call('witnessBlob', blob),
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
            pdfAppenders.set(file, (base, request) => call('appendPdfMutations', id, base, request));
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
        const write = (offset: number, chunk: Uint8Array, signal?: AbortSignal) => {
            signal?.throwIfAborted();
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
        pdfAppenders.set(storeFile, (base, request, signal) =>
            appendPdfMutations(
                {
                    read: (into, at) => readBytesAt(contents(file), into, at),
                    write: (bytes, at) => write(at, bytes, signal),
                },
                base,
                request,
            ),
        );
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
