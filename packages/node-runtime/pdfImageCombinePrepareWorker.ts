import { parentPort, workerData } from 'node:worker_threads';
import {
    fileHostInputs,
    instantiateImageCombineHost,
    PdfImageCombineHostNativeError,
    readHostErrorEnvelope,
} from './pdfImageCombineHostBindings';
import type { IPrepareWorkerData, TPrepareWorkerMessage, TPrepareWorkerRequest } from './pdfImageCombineWorkerProtocol';
import { getCheckedWasmMemoryView } from '@contracts/getCheckedWasmMemoryView';
import { createImageCombineHostBinder } from '@contracts/pdfImageCombineHostImports';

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
const host = createImageCombineHostBinder();
const inputs = fileHostInputs({ sourcePaths, maxOpenInputFds, preflightMaxInputBytes, outputPath, stagedIdentity });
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

let ex: ReturnType<typeof instantiateImageCombineHost> | null = null;
try {
    ex = instantiateImageCombineHost(wasmModule, host.imports);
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
            port.close();
            return;
        }
        if (msg.type !== 'prepare') {
            return;
        }
        const seq = msg.seq;
        try {
            if (isCancelled()) {
                postMessage({
                    type: 'error',
                    seq,
                    envelope: { code: 'io', message: 'PDF image combine was cancelled' },
                    cancelled: true,
                });
                return;
            }
            const reqBytes = textEncoder.encode(
                JSON.stringify({
                    operation: {
                        kind: 'prepare-page',
                        ...prepareCommon,
                        ...(typeof msg.maxInFlightBytes === 'number' ? { maxInFlightBytes: msg.maxInFlightBytes } : {}),
                        ...(typeof msg.maxExclusivePageBytes === 'number' ? { maxExclusivePageBytes: msg.maxExclusivePageBytes } : {}),
                        spec: msg.spec,
                    },
                }),
            );
            const ptr = tool.alloc(reqBytes.byteLength);
            if (ptr === 0) {
                postMessage({
                    type: 'error',
                    seq,
                    envelope: { code: 'too-large', message: 'Image-combine host WASM could not allocate request memory' },
                    cancelled: false,
                });
                return;
            }
            try {
                getCheckedWasmMemoryView(memory, ptr, reqBytes.byteLength, 'image-combine host allocation').set(reqBytes);
                const { value: rc } = host.run(memory, { inputs, isCancelled, observe: checkMemory }, () =>
                    tool.run(ptr, reqBytes.byteLength),
                );
                checkMemory();
                if (rc !== 0) {
                    postMessage({
                        type: 'error',
                        seq,
                        envelope: readHostErrorEnvelope(tool, rc),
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
                            envelope: { code: 'io', message: 'PDF image combine was cancelled' },
                            cancelled: true,
                        });
                        return;
                    }
                }
                const outCopy = getCheckedWasmMemoryView(
                    memory,
                    tool.outputPtr(),
                    tool.outputLen(),
                    'image-combine prepared output',
                ).slice();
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
                try {
                    tool.free(ptr, reqBytes.byteLength);
                } catch {
                    /* Best-effort free on unwind. */
                }
            }
        } catch (err) {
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
