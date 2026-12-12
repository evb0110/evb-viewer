import * as fs from 'node:fs';
import { parentPort, workerData } from 'node:worker_threads';
import {
    canonicalPathBestEffort,
    fileHostInputs,
    fileHostSink,
    imageCombineProgress,
    inspectOutputIdentityNonBlocking,
    instantiateImageCombineHost,
    isSameCanonicalPath,
    PdfImageCombineHostNativeError,
    readHostErrorEnvelope,
} from './pdfImageCombineHostBindings';
import type { IStagedHostWorkerData, TStagedHostWorkerMessage } from './pdfImageCombineWorkerProtocol';
import { getCheckedWasmMemoryView } from '@contracts/getCheckedWasmMemoryView';
import { createImageCombineHostBinder } from '@contracts/pdfImageCombineHostImports';

const port = parentPort;
if (!port) {
    throw new Error('Image Combine staged host worker started without a parent port');
}

const {
    wasmModule,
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
const host = createImageCombineHostBinder();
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

let terminalMessage: TStagedHostWorkerMessage | null = null;

try {
    if (stagedOutputPath) {
        if (outputPath) {
            inspectOutputIdentityNonBlocking(outputPath);
        }
        stagedFd = fs.openSync(stagedOutputPath, fs.constants.O_RDWR);
        const stStaged = fs.fstatSync(stagedFd, { bigint: true });
        if (!stStaged.isFile()) {
            throw new PdfImageCombineHostNativeError('native-failure', 'Staged output is not a regular file: ' + stagedOutputPath);
        }
        const actualCanon = canonicalPathBestEffort(stagedOutputPath);
        const hasDeviceInode = Boolean(stagedIdentity && stStaged.ino !== 0n && stagedIdentity.ino !== 0n);
        const matchesParent = Boolean(
            stagedIdentity &&
            (hasDeviceInode
                ? stStaged.dev === stagedIdentity.dev && stStaged.ino === stagedIdentity.ino
                : isSameCanonicalPath(actualCanon, stagedIdentity.canon)),
        );
        if (!matchesParent) {
            throw new PdfImageCombineHostNativeError('native-failure', 'Staged output identity changed before write: ' + stagedOutputPath);
        }
        stagedIdentity = { dev: stStaged.dev, ino: stStaged.ino, canon: actualCanon };
    }

    const ex = instantiateImageCombineHost(wasmModule, host.imports);
    memory = ex.memory;
    checkMemory();

    const reqBytes = textEncoder.encode(JSON.stringify(requestPayload));
    const ptr = ex.alloc(reqBytes.byteLength);
    if (ptr === 0) {
        throw new PdfImageCombineHostNativeError('too-large', 'Image-combine host WASM could not allocate request memory');
    }
    const sink = stagedFd === null ? undefined : fileHostSink(stagedFd);
    try {
        getCheckedWasmMemoryView(memory, ptr, reqBytes.byteLength, 'image-combine host allocation').set(reqBytes);
        const { value: rc } = host.run(
            memory,
            {
                inputs: fileHostInputs({ sourcePaths, maxOpenInputFds, preflightMaxInputBytes, outputPath, stagedIdentity }),
                sink,
                isCancelled,
                observe: checkMemory,
                onProgress(processed, total) {
                    const message: TStagedHostWorkerMessage = {
                        type: 'progress',
                        progress: imageCombineProgress(processed, total, startedAtMs),
                    };
                    port.postMessage(message);
                    if (debugDelayPerPageMs > 0 && processed < total) {
                        Atomics.wait(cancelFlag, 0, 0, debugDelayPerPageMs);
                    }
                },
            },
            () => ex.run(ptr, reqBytes.byteLength),
        );
        checkMemory();
        if (rc !== 0) {
            terminalMessage = { type: 'error', envelope: readHostErrorEnvelope(ex, rc), cancelled: isCancelled() };
        } else if (isCancelled()) {
            terminalMessage = {
                type: 'error',
                envelope: { code: 'io', message: 'PDF image combine was cancelled' },
                cancelled: true,
            };
        } else {
            const output = getCheckedWasmMemoryView(memory, ex.outputPtr(), ex.outputLen(), 'image-combine host output');
            terminalMessage = {
                type: 'staged',
                result: JSON.parse(textDecoder.decode(output.slice())) as unknown,
                metrics: {
                    wasmLinearMemoryHighWaterBytes: wasmMemoryHighWaterBytes,
                    wasmLinearMemoryEndBytes: memory.buffer.byteLength,
                    elapsedMs: Math.max(0, Date.now() - startedAtMs),
                },
            };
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
