import * as fs from 'node:fs';
import {parentPort, workerData} from 'node:worker_threads';
import {PdfImageCombineHostNativeError, readHostExports, imageCombineProgress} from './pdfImageCombineHostBindings';
import type {IStagedHostWorkerData, TStagedHostWorkerMessage, IWorkerFileIdentity} from './pdfImageCombineWorkerProtocol';
import type {INativeErrorEnvelope} from '@contracts/nativeErrors';

const port = parentPort;
if (!port) {
    throw new Error('Image Combine staged host worker started without a parent port');
}

const {
    wasmModule,
    responseKind,
    outputPath,
    stagedOutputPath,
    stagedIdentity: initialStagedIdentity,
    sourcePaths,
    maxOpenInputFds,
    preflightMaxInputBytes,
    requestPayload,
    cancelBuffer,
    debugDelayPerPageMs,
} = workerData as IStagedHostWorkerData;

const cancelFlag = new Int32Array(cancelBuffer);
const textEncoder = new TextEncoder();
const textDecoder = new TextDecoder();
const openHandles = new Map<number, {fd: number; len: number}>();
let nextHandle = 1;
let lastError = '';
let stagedFd: number | null = null;
let stagedIdentity = initialStagedIdentity;
let memory: WebAssembly.Memory;
let wasmMemoryHighWaterBytes = 0;
const startedAtMs = Date.now();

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
    if (!outputPath) {
        return null;
    }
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
function formatWriteError(err: unknown, phase: string) {
    const code = (err as NodeJS.ErrnoException | null)?.code;
    if (code === 'ENOSPC' || code === 'EDQUOT') {
        return 'No space left on device (' + code + ') while ' + phase;
    }
    return err instanceof Error ? err.message : String(err);
}

let terminalMessage: TStagedHostWorkerMessage | null = null;

try {
    if (stagedOutputPath) {
        inspectOutput();
        stagedFd = fs.openSync(stagedOutputPath, fs.constants.O_RDWR);
        const stStaged = fs.fstatSync(stagedFd, {bigint: true});
        if (!stStaged.isFile()) {
            throw new PdfImageCombineHostNativeError('native-failure', 'Staged output is not a regular file: ' + stagedOutputPath);
        }
        const actualCanon = canonicalPath(stagedOutputPath);
        const hasDeviceInode = Boolean(stagedIdentity && stStaged.ino !== 0n && stagedIdentity.ino !== 0n);
        const matchesParent = Boolean(
            stagedIdentity &&
            (hasDeviceInode
                ? stStaged.dev === stagedIdentity.dev && stStaged.ino === stagedIdentity.ino
                : sameCanonicalPath(actualCanon, stagedIdentity.canon)),
        );
        if (!matchesParent) {
            throw new PdfImageCombineHostNativeError('native-failure', 'Staged output identity changed before write: ' + stagedOutputPath);
        }
        stagedIdentity = {dev: stStaged.dev, ino: stStaged.ino, canon: actualCanon};
    }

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
            evb_host_sink_write(offset: number, ptr: number, len: number) {
                checkMemory();
                if (stagedFd === null) {
                    lastError = 'Host sink is not open';
                    return -4;
                }
                if (isCancelled()) {
                    lastError = 'PDF image combine was cancelled';
                    return -5;
                }
                if (!Number.isSafeInteger(offset) || offset < 0 || !Number.isSafeInteger(offset + len) || len < 0) {
                    lastError = 'Invalid host sink write range: offset=' + offset + ', len=' + len;
                    return -2;
                }
                if (len === 0) {
                    return 0;
                }
                try {
                    const view = new Uint8Array(memory.buffer, ptr >>> 0, len >>> 0);
                    let written = 0;
                    while (written < view.byteLength) {
                        const n = fs.writeSync(stagedFd, view, written, view.byteLength - written, offset + written);
                        if (n <= 0) {
                            lastError = 'Short write while writing staged output';
                            return -1;
                        }
                        written += n;
                    }
                    return 0;
                } catch (err) {
                    lastError = formatWriteError(err, 'writing staged output');
                    return -1;
                }
            },
            evb_host_sink_zero_fill(offset: number, len: number) {
                checkMemory();
                if (stagedFd === null) {
                    lastError = 'Host sink is not open';
                    return -4;
                }
                if (isCancelled()) {
                    lastError = 'PDF image combine was cancelled';
                    return -5;
                }
                const targetLen = offset + len;
                if (
                    !Number.isSafeInteger(offset) ||
                    !Number.isSafeInteger(len) ||
                    offset < 0 ||
                    len < 0 ||
                    !Number.isSafeInteger(targetLen)
                ) {
                    lastError = 'Host sink sparse zero-fill exceeds safe 64-bit integer range';
                    return -2;
                }
                if (len === 0) {
                    return 0;
                }
                try {
                    try {
                        fs.ftruncateSync(stagedFd, targetLen);
                    } catch {
                        fs.writeSync(stagedFd, new Uint8Array(1), 0, 1, targetLen - 1);
                    }
                    return 0;
                } catch (err) {
                    lastError = formatWriteError(err, 'extending staged output');
                    return -1;
                }
            },
            evb_host_progress(processed: number, total: number) {
                checkMemory();
                if (isCancelled()) {
                    lastError = 'PDF image combine was cancelled';
                    return -5;
                }
                if (processed !== 0xffffffff && total > 0) {
                    const boundedProcessed = Math.min(processed, total);
                    const message: TStagedHostWorkerMessage = {
                        type: 'progress',
                        progress: imageCombineProgress(boundedProcessed, total, startedAtMs),
                    };
                    port.postMessage(message);
                    if (debugDelayPerPageMs > 0 && boundedProcessed < total) {
                        Atomics.wait(cancelFlag, 0, 0, debugDelayPerPageMs);
                        if (isCancelled()) {
                            lastError = 'PDF image combine was cancelled';
                            return -5;
                        }
                    }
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
    const ex = readHostExports(instance.exports);
    memory = ex.memory;
    checkMemory();

    const reqBytes = textEncoder.encode(JSON.stringify(requestPayload));
    const ptr = ex.alloc(reqBytes.byteLength);
    if (ptr === 0) {
        throw new PdfImageCombineHostNativeError('too-large', 'Image-combine host WASM could not allocate request memory');
    }
    let rc;
    try {
        new Uint8Array(memory.buffer, ptr >>> 0, reqBytes.byteLength).set(reqBytes);
        rc = ex.buildPdfHost(ptr, reqBytes.byteLength);
        checkMemory();
        if (rc !== 0) {
            const errLen = ex.errorLen();
            const errText =
                errLen > 0
                    ? textDecoder.decode(new Uint8Array(memory.buffer, ex.errorPtr() >>> 0, errLen))
                    : '{"code":"native-failure","message":"host wasm failed"}';
            terminalMessage = {type: 'error', envelope: JSON.parse(errText) as INativeErrorEnvelope, cancelled: isCancelled()};
        } else {
            const outLen = ex.outputLen();
            const outText = textDecoder.decode(new Uint8Array(memory.buffer, ex.outputPtr() >>> 0, outLen));
            const wire = JSON.parse(outText) as Record<string, unknown>;
            if (isCancelled()) {
                terminalMessage = {
                    type: 'error',
                    envelope: {code: 'io', message: 'PDF image combine was cancelled'},
                    cancelled: true,
                };
            } else if (responseKind === 'probe') {
                terminalMessage = {
                    type: 'staged',
                    result: wire,
                };
            } else if (stagedFd !== null) {
                fs.fsyncSync(stagedFd);
                const finalStat = fs.fstatSync(stagedFd);
                fs.closeSync(stagedFd);
                stagedFd = null;
                if (responseKind === 'convert') {
                    terminalMessage = {
                        type: 'staged',
                        result: {
                            outputPath,
                            width: wire.width,
                            height: wire.height,
                            channels: wire.channels,
                            bytesWritten: wire.bytesWritten,
                            logicalOutputBytes: finalStat.size,
                            allocatedOutputDiskBytes: finalStat.blocks * 512,
                            wasmLinearMemoryHighWaterBytes: wasmMemoryHighWaterBytes,
                            wasmLinearMemoryEndBytes: memory.buffer.byteLength,
                            elapsedMs: Math.max(0, Date.now() - startedAtMs),
                        },
                    };
                } else {
                    // S2: worker NEVER renames or unlinks staging; parent owns publication/cleanup after exit.
                    terminalMessage = {
                        type: 'staged',
                        result: {
                            outputPath,
                            pageCount: wire.pageCount,
                            processedSpecs: wire.processedSpecs,
                            bytesWritten: wire.bytesWritten,
                            logicalOutputBytes: finalStat.size,
                            allocatedOutputDiskBytes: finalStat.blocks * 512,
                            peakOpenFds: wire.peakOpenFds,
                            peakInFlightBytes: wire.peakInFlightBytes,
                            exclusiveAdmissions: wire.exclusiveAdmissions,
                            wasmLinearMemoryHighWaterBytes: wasmMemoryHighWaterBytes,
                            wasmLinearMemoryEndBytes: memory.buffer.byteLength,
                            elapsedMs: Math.max(0, Date.now() - startedAtMs),
                            workerCount: 1,
                        },
                    };
                }
            }
        }
    } finally {
        try {
            ex.free(ptr, reqBytes.byteLength);
        } catch {
            /* Best-effort free on unwind. */
        }
    }
} catch (err) {
    terminalMessage = {
        type: 'error',
        envelope: {
            code: err instanceof PdfImageCombineHostNativeError ? err.code : 'io',
            message: err instanceof Error ? err.message : String(err),
        },
        cancelled: isCancelled(),
    };
} finally {
    for (const entry of openHandles.values()) {
        try {
            fs.closeSync(entry.fd);
        } catch {
            /* Best-effort close on unwind. */
        }
    }
    openHandles.clear();
    if (stagedFd !== null) {
        try {
            fs.closeSync(stagedFd);
        } catch {
            /* Best-effort close on unwind. */
        }
        stagedFd = null;
    }
}

if (terminalMessage) {
    port.postMessage(terminalMessage);
    // Stay alive until the parent terminates or closes us so the terminal message
    // is always delivered before the parent observes the worker 'exit' event.
    port.once('message', () => {
        port.close();
    });
}
