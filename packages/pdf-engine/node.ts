import { closeSync, fstatSync, openSync, readSync } from 'node:fs';
import { readFile } from 'node:fs/promises';
import { fileURLToPath } from 'node:url';
import { PdfEngineError } from './errors';
import { openDocument, openSyncPdfDocument, type ISyncPdfReaderRunner } from './hosts';
import { createSyncBoundedBlockReader, type ISyncByteSource } from './rangeBlockCache';
import type { IPdfDocument, IPdfRangeSource, TWasmBinarySource } from './types';
import { compileWasmBinary } from './wasmTool';

export interface INodeOpenPdfOptions {
    readonly readerWasm: TWasmBinarySource;
    readonly tileWasm: TWasmBinarySource;
    readonly password?: string | undefined;
    readonly signal?: AbortSignal | undefined;
    readonly wasmHighWaterBytes?: number | undefined;
    readonly sharedRunner?: ISyncPdfReaderRunner | undefined;
}

function isRemoteHttpUrl(value: string): boolean {
    return /^https?:\/\//iu.test(value);
}

async function resolveNodeWasmModule(source: TWasmBinarySource, signal?: AbortSignal): Promise<WebAssembly.Module> {
    signal?.throwIfAborted();
    if (source instanceof WebAssembly.Module || source instanceof Uint8Array || source instanceof ArrayBuffer) {
        return compileWasmBinary(source, signal);
    }
    if (source instanceof URL) {
        if (source.protocol === 'file:') {
            const bytes = await readFile(fileURLToPath(source), signal === undefined ? undefined : { signal });
            return compileWasmBinary(new Uint8Array(bytes.buffer, bytes.byteOffset, bytes.byteLength), signal);
        }
        return compileWasmBinary(source, signal);
    }
    if (isRemoteHttpUrl(source)) {
        return compileWasmBinary(source, signal);
    }
    const localPath = source.startsWith('file://') ? fileURLToPath(source) : source;
    const bytes = await readFile(localPath, signal === undefined ? undefined : { signal });
    return compileWasmBinary(new Uint8Array(bytes.buffer, bytes.byteOffset, bytes.byteLength), signal);
}

function readExactFromFd(fd: number, target: Uint8Array, offset: number): void {
    let done = 0;
    while (done < target.byteLength) {
        const bytesRead = readSync(fd, target, done, target.byteLength - done, offset + done);
        if (bytesRead <= 0) {
            throw new PdfEngineError('corrupt-xref', 'The document ended before its cross-reference said');
        }
        done += bytesRead;
    }
}

/**
 * Creates a positional `fs.readSync`-backed source over a local PDF file using a
 * bounded 1 MiB LRU block cache. Never reads the entire file into memory and
 * closes the underlying file descriptor on `close()`.
 */
export function createNodePositionalFileSource(filePath: string): ISyncByteSource {
    const fd = openSync(filePath, 'r');
    let closed = false;
    const closeFd = () => {
        if (closed) {
            return;
        }
        closed = true;
        try {
            closeSync(fd);
        } catch {
            // Descriptor may already be closed.
        }
    };

    try {
        const stat = fstatSync(fd);
        if (!stat.isFile()) {
            throw new PdfEngineError('invalid-request', `Path "${filePath}" is not a regular file`);
        }
        if (stat.size < 1) {
            throw new PdfEngineError('corrupt-xref', `PDF file "${filePath}" is empty`);
        }
        return createSyncBoundedBlockReader(stat.size, {
            readBlock(at, length) {
                const buffer = new Uint8Array(length);
                readExactFromFd(fd, buffer, at);
                return buffer;
            },
            readDirect(into, at) {
                readExactFromFd(fd, into, at);
            },
            close: closeFd,
        });
    } catch (error) {
        closeFd();
        throw error;
    }
}

/**
 * Opens a local PDF file in Node using positional `fs.openSync`/`fs.readSync`
 * without buffering the full PDF into memory. Closes the file descriptor on
 * `loadingTask.destroy()` or open error.
 */
export async function openFile(filePath: string, options: INodeOpenPdfOptions): Promise<IPdfDocument> {
    options.signal?.throwIfAborted();
    const [readerModule, tileModule] = await Promise.all([
        resolveNodeWasmModule(options.readerWasm, options.signal),
        resolveNodeWasmModule(options.tileWasm, options.signal),
    ]);
    options.signal?.throwIfAborted();
    const source = createNodePositionalFileSource(filePath);
    return openSyncPdfDocument(source, {
        readerModule,
        tileModule,
        password: options.password,
        signal: options.signal,
        wasmHighWaterBytes: options.wasmHighWaterBytes,
        sharedRunner: options.sharedRunner,
    });
}

/** Opens an in-memory PDF byte buffer in Node (accepting local WASM file paths or precompiled modules). */
export async function openBytes(bytes: Uint8Array, options: INodeOpenPdfOptions): Promise<IPdfDocument> {
    options.signal?.throwIfAborted();
    const [readerModule, tileModule] = await Promise.all([
        resolveNodeWasmModule(options.readerWasm, options.signal),
        resolveNodeWasmModule(options.tileWasm, options.signal),
    ]);
    options.signal?.throwIfAborted();
    if (options.sharedRunner !== undefined) {
        return openSyncPdfDocument(
            {
                size: bytes.byteLength,
                read(into, at) {
                    if (into.byteLength === 0) {
                        return;
                    }
                    if (!Number.isSafeInteger(at) || at < 0 || at + into.byteLength > bytes.byteLength) {
                        throw new PdfEngineError('corrupt-xref', 'The document ended before its cross-reference said');
                    }
                    into.set(bytes.subarray(at, at + into.byteLength));
                },
            },
            {
                readerModule,
                tileModule,
                password: options.password,
                signal: options.signal,
                wasmHighWaterBytes: options.wasmHighWaterBytes,
                sharedRunner: options.sharedRunner,
            },
        );
    }
    return openDocument({
        data: bytes,
        readerWasm: readerModule,
        tileWasm: tileModule,
        password: options.password,
        signal: options.signal,
        wasmHighWaterBytes: options.wasmHighWaterBytes,
    });
}

/** Opens a range-backed PDF source in Node (accepting local WASM file paths or precompiled modules). */
export async function openRange(range: IPdfRangeSource, options: Omit<INodeOpenPdfOptions, 'sharedRunner'>): Promise<IPdfDocument> {
    options.signal?.throwIfAborted();
    const [readerModule, tileModule] = await Promise.all([
        resolveNodeWasmModule(options.readerWasm, options.signal),
        resolveNodeWasmModule(options.tileWasm, options.signal),
    ]);
    options.signal?.throwIfAborted();
    return openDocument({
        range,
        readerWasm: readerModule,
        tileWasm: tileModule,
        password: options.password,
        signal: options.signal,
        wasmHighWaterBytes: options.wasmHighWaterBytes,
    });
}
