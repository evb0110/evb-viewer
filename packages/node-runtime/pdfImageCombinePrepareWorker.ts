import * as fs from 'node:fs';
import {parentPort, workerData} from 'node:worker_threads';
import {PdfImageCombineHostNativeError, readHostExports, type IPdfImageCombineHostWasmExports} from './pdfImageCombineHostBindings';
import type {IPrepareWorkerData, TPrepareWorkerMessage, TPrepareWorkerRequest, IWorkerFileIdentity} from './pdfImageCombineWorkerProtocol';
import type {INativeErrorEnvelope} from '@contracts/nativeErrors';

const port = parentPort;
if (!port) {
    throw new Error('Image Combine prepare worker started without a parent port');
}

const {
    wasmModule,
    outputPath,
    stagedIdentity,
    sourcePaths,
    maxOpenInputFds,
    preflightMaxInputBytes,
    prepareCommon,
    cancelBuffer,
    debugDelayPerPageMs,
} = workerData as IPrepareWorkerData;

const postMessage = (message: TPrepareWorkerMessage, transfer: ArrayBuffer[] = []) => port.postMessage(message, transfer);

const cancelFlag = new Int32Array(cancelBuffer);
const textEncoder = new TextEncoder();
const textDecoder = new TextDecoder();
const openHandles = new Map<number, {fd: number; len: number}>();
let nextHandle = 1;
let lastError = '';
let memory: WebAssembly.Memory;
let wasmMemoryHighWaterBytes = 0;

function checkMemory() {
    if (memory && memory.buffer.byteLength > wasmMemoryHighWaterBytes) {
        wasmMemoryHighWaterBytes = memory.buffer.byteLength;
    }
}
function isCancelled() {
    return Atomics.load(cancelFlag, 0) !== 0;
}
function nonBlockFlags() {
    return fs.constants.O_RDONLY | (typeof fs.constants.O_NONBLOCK === 'number' ? fs.constants.O_NONBLOCK : 0);
}
function canonicalPath(filePath: string) {
    try {
        return fs.realpathSync(filePath);
    } catch {
        return null;
    }
}
function sameCanonicalPath(left: string | null, right: string | null) {
    if (!left || !right) {
        return false;
    }
    return process.platform === 'win32' ? left.toLowerCase() === right.toLowerCase() : left === right;
}
function inspectOutput() {
    let fd: number | null = null;
    try {
        fd = fs.openSync(outputPath, nonBlockFlags());
        const st = fs.fstatSync(fd, {bigint: true});
        if (!st.isFile()) {
            throw new PdfImageCombineHostNativeError('native-failure', 'Output is not a regular file: ' + outputPath);
        }
        return {dev: st.dev, ino: st.ino, canon: canonicalPath(outputPath)};
    } catch (e) {
        if (e instanceof PdfImageCombineHostNativeError) {
            throw e;
        }
        const code = (e as NodeJS.ErrnoException | null)?.code;
        if (code === 'ENOENT') {
            return null;
        }
        if (code === 'EACCES' || code === 'EPERM') {
            const st = fs.statSync(outputPath, {bigint: true});
            if (!st.isFile()) {
                throw new PdfImageCombineHostNativeError('native-failure', 'Output is not a regular file: ' + outputPath);
            }
            return {dev: st.dev, ino: st.ino, canon: canonicalPath(outputPath)};
        }
        throw e;
    } finally {
        if (fd !== null) {
            try {
                fs.closeSync(fd);
            } catch {
                /* Best-effort close on unwind. */
            }
        }
    }
}
function closeAllHandles() {
    for (const entry of openHandles.values()) {
        try {
            fs.closeSync(entry.fd);
        } catch {
            /* Best-effort close on unwind. */
        }
    }
    openHandles.clear();
}

let ex: IPdfImageCombineHostWasmExports | null = null;
try {
    const instance = new WebAssembly.Instance(wasmModule, {
        evb_host: {
            evb_host_input_open(sourceIndex: number) {
                checkMemory();
                if (isCancelled()) {
                    lastError = 'PDF image combine was cancelled';
                    return -5;
                }
                if (sourceIndex < 0 || sourceIndex >= sourcePaths.length) {
                    lastError = 'Out-of-range host source index: ' + sourceIndex;
                    return -4;
                }
                if (openHandles.size >= maxOpenInputFds) {
                    lastError = 'Open input file descriptors reached the ' + maxOpenInputFds + '-FD host ceiling';
                    return -2;
                }
                const p = sourcePaths[sourceIndex]!;
                let outId: IWorkerFileIdentity | null = null;
                try {
                    outId = inspectOutput();
                } catch (e) {
                    lastError = e instanceof Error ? e.message : String(e);
                    return e instanceof PdfImageCombineHostNativeError ? -3 : -1;
                }
                let fd: number | null = null;
                try {
                    fd = fs.openSync(p, nonBlockFlags());
                    const st = fs.fstatSync(fd, {bigint: true});
                    if (!st.isFile()) {
                        fs.closeSync(fd);
                        fd = null;
                        lastError = 'Input is not a regular file: ' + p;
                        return -3;
                    }
                    const inCanon = canonicalPath(p);
                    const aliases = (id: IWorkerFileIdentity | null) =>
                        Boolean(
                            id &&
                            ((st.ino !== 0n && id.ino !== 0n && st.dev === id.dev && st.ino === id.ino) ||
                                sameCanonicalPath(inCanon, id.canon)),
                        );
                    if (aliases(outId) || aliases(stagedIdentity)) {
                        fs.closeSync(fd);
                        fd = null;
                        lastError = 'Output aliases an input file: ' + p;
                        return -3;
                    }
                    if (preflightMaxInputBytes !== null && st.size > BigInt(preflightMaxInputBytes)) {
                        fs.closeSync(fd);
                        fd = null;
                        lastError = 'Input file is too large to combine safely: ' + p;
                        return -2;
                    }
                    const lenNumber = Number(st.size);
                    if (!Number.isSafeInteger(lenNumber) || lenNumber < 0) {
                        fs.closeSync(fd);
                        fd = null;
                        lastError = 'Input file length exceeds safe 64-bit integer ceiling: ' + p;
                        return -2;
                    }
                    const h = nextHandle++;
                    openHandles.set(h, {fd, len: lenNumber});
                    fd = null;
                    return h;
                } catch (e) {
                    if (fd !== null) {
                        try {
                            fs.closeSync(fd);
                        } catch {
                            /* Best-effort close on unwind. */
                        }
                    }
                    lastError = e instanceof Error ? e.message : String(e);
                    return -1;
                }
            },
            evb_host_input_len(h: number) {
                const e = openHandles.get(h);
                if (!e) {
                    lastError = 'Invalid host input handle: ' + h;
                    return -1;
                }
                return e.len;
            },
            evb_host_input_read(h: number, offset: number, ptr: number, len: number) {
                checkMemory();
                if (isCancelled()) {
                    lastError = 'PDF image combine was cancelled';
                    return -5;
                }
                const e = openHandles.get(h);
                if (!e) {
                    lastError = 'Invalid host input handle: ' + h;
                    return -4;
                }
                if (!Number.isSafeInteger(offset) || offset < 0 || !Number.isSafeInteger(offset + len) || len < 0) {
                    lastError = 'Invalid host input read range: offset=' + offset + ', len=' + len;
                    return -4;
                }
                if (len === 0) {
                    return 0;
                }
                try {
                    const view = new Uint8Array(memory.buffer, ptr >>> 0, len >>> 0);
                    return fs.readSync(e.fd, view, 0, len >>> 0, BigInt(offset));
                } catch (err) {
                    lastError = err instanceof Error ? err.message : String(err);
                    return -1;
                }
            },
            evb_host_input_close(h: number) {
                const e = openHandles.get(h);
                if (!e) {
                    return 0;
                }
                openHandles.delete(h);
                try {
                    fs.closeSync(e.fd);
                    return 0;
                } catch (err) {
                    lastError = err instanceof Error ? err.message : String(err);
                    return -1;
                }
            },
            evb_host_sink_write() {
                lastError = 'Prepare worker does not own a sink';
                return -4;
            },
            evb_host_sink_zero_fill() {
                lastError = 'Prepare worker does not own a sink';
                return -4;
            },
            evb_host_progress() {
                checkMemory();
                if (isCancelled()) {
                    lastError = 'PDF image combine was cancelled';
                    return -5;
                }
                return 0;
            },
            evb_host_last_error(ptr: number, maxLen: number) {
                if (!lastError || maxLen <= 0) {
                    return 0;
                }
                const enc = textEncoder.encode(lastError);
                const slice = enc.byteLength > maxLen ? enc.subarray(0, maxLen) : enc;
                new Uint8Array(memory.buffer, ptr >>> 0, slice.byteLength).set(slice);
                return slice.byteLength;
            },
        },
    });
    ex = readHostExports(instance.exports);
    memory = ex.memory;
    checkMemory();
} catch (err) {
    postMessage({
        type: 'error',
        seq: -1,
        envelope: {
            code: err instanceof PdfImageCombineHostNativeError ? err.code : 'native-failure',
            message: err instanceof Error ? err.message : String(err),
        },
        cancelled: isCancelled(),
    });
    port.close();
}

if (ex) {
    const tool = ex;
    port.on('message', (msg: TPrepareWorkerRequest) => {
        if (!msg || typeof msg !== 'object') {
            return;
        }
        if (msg.type === 'shutdown') {
            closeAllHandles();
            port.close();
            return;
        }
        if (msg.type !== 'prepare') {
            return;
        }
        const seq = msg.seq;
        lastError = '';
        try {
            if (isCancelled()) {
                postMessage({
                    type: 'error',
                    seq,
                    envelope: {code: 'io', message: 'PDF image combine was cancelled'},
                    cancelled: true,
                });
                return;
            }
            const reqBytes = textEncoder.encode(
                JSON.stringify({
                    operation: {
                        kind: 'prepare-page',
                        ...prepareCommon,
                        ...(typeof msg.maxInFlightBytes === 'number' ? {maxInFlightBytes: msg.maxInFlightBytes} : {}),
                        ...(typeof msg.maxExclusivePageBytes === 'number' ? {maxExclusivePageBytes: msg.maxExclusivePageBytes} : {}),
                        spec: msg.spec,
                    },
                }),
            );
            const ptr = tool.alloc(reqBytes.byteLength);
            if (ptr === 0) {
                postMessage({
                    type: 'error',
                    seq,
                    envelope: {code: 'too-large', message: 'Image-combine host WASM could not allocate request memory'},
                    cancelled: false,
                });
                return;
            }
            try {
                new Uint8Array(memory.buffer, ptr >>> 0, reqBytes.byteLength).set(reqBytes);
                const rc = tool.buildPdfHost(ptr, reqBytes.byteLength);
                checkMemory();
                if (rc !== 0) {
                    const errLen = tool.errorLen();
                    const errText =
                        errLen > 0
                            ? textDecoder.decode(new Uint8Array(memory.buffer, tool.errorPtr() >>> 0, errLen))
                            : '{"code":"native-failure","message":"host wasm prepare failed"}';
                    postMessage({
                        type: 'error',
                        seq,
                        envelope: JSON.parse(errText) as INativeErrorEnvelope,
                        cancelled: isCancelled(),
                    });
                    return;
                }
                if (debugDelayPerPageMs > 0) {
                    Atomics.wait(cancelFlag, 0, 0, debugDelayPerPageMs);
                    if (isCancelled()) {
                        postMessage({
                            type: 'error',
                            seq,
                            envelope: {code: 'io', message: 'PDF image combine was cancelled'},
                            cancelled: true,
                        });
                        return;
                    }
                }
                const outLen = tool.outputLen();
                const outCopy = new Uint8Array(outLen);
                outCopy.set(new Uint8Array(memory.buffer, tool.outputPtr() >>> 0, outLen));
                postMessage(
                    {
                        type: 'prepared',
                        seq,
                        payload: outCopy,
                        wasmMemoryHighWaterBytes,
                        wasmMemoryEndBytes: memory.buffer.byteLength,
                    },
                    [outCopy.buffer],
                );
            } finally {
                closeAllHandles();
                try {
                    tool.free(ptr, reqBytes.byteLength);
                } catch {
                    /* Best-effort free on unwind. */
                }
            }
        } catch (err) {
            closeAllHandles();
            postMessage({
                type: 'error',
                seq,
                envelope: {
                    code: err instanceof PdfImageCombineHostNativeError ? err.code : 'io',
                    message: err instanceof Error ? err.message : String(err),
                },
                cancelled: isCancelled(),
            });
        }
    });
}
