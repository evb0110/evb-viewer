import { parentPort, workerData } from 'worker_threads';
import { isRecord } from '@contracts/runtimeGuards';
import { createNativeWasmLineWriter, createNativeWasmThreadImports, reportNativeWasmThreadFault } from '@contracts/nativeWasmThreadHost';
import type {
    IScanCleanupEngineThreadWorkerData,
    TScanCleanupEngineThreadWorkerReply,
} from '@electron/features/scan-cleanup/engine/scanCleanupEngineProtocol';

function isValidThreadWorkerData(value: unknown): value is IScanCleanupEngineThreadWorkerData {
    return (
        isRecord(value) &&
        value.module instanceof WebAssembly.Module &&
        value.memory instanceof WebAssembly.Memory &&
        typeof value.threadId === 'number' &&
        Number.isSafeInteger(value.threadId) &&
        value.threadId > 0 &&
        typeof value.startArg === 'number' &&
        Number.isSafeInteger(value.startArg) &&
        typeof value.faultPointer === 'number' &&
        Number.isSafeInteger(value.faultPointer) &&
        value.faultPointer >= 0
    );
}

function describeError(error: unknown): string {
    return error instanceof Error ? `${error.name}: ${error.message}` : String(error);
}

function startThreadWorker(): void {
    const port = parentPort;
    if (!port) {
        return;
    }

    if (!isValidThreadWorkerData(workerData)) {
        port.postMessage({
            type: 'result',
            ok: false,
            error: 'Invalid scan-cleanup thread worker payload',
        } satisfies TScanCleanupEngineThreadWorkerReply);
        return;
    }

    const { module, memory, threadId, startArg, faultPointer } = workerData;
    const writeOutput = createNativeWasmLineWriter((line) => {
        process.stderr.write(`scan-cleanup-thread-${threadId}: ${line}\n`);
    });

    let wasiThreadStart: (id: number, arg: number) => void;
    try {
        const instance = new WebAssembly.Instance(
            module,
            createNativeWasmThreadImports({
                memory,
                spawnThread: () => -1,
                writeOutput,
            }),
        );
        const startExport = instance.exports.wasi_thread_start;
        if (typeof startExport !== 'function') {
            throw new Error('Threaded scan-cleanup WASM module is missing export wasi_thread_start');
        }
        wasiThreadStart = startExport as (id: number, arg: number) => void;
    } catch (error) {
        const message = describeError(error);
        try {
            reportNativeWasmThreadFault(memory, faultPointer);
        } catch {
            // Best-effort fault-cell notification when instantiation fails.
        }
        port.postMessage({
            type: 'failed',
            threadId,
            message,
        } satisfies TScanCleanupEngineThreadWorkerReply);
        return;
    }

    // Report started before entering the blocking WASI thread entry point.
    port.postMessage({
        type: 'started',
        threadId,
    } satisfies TScanCleanupEngineThreadWorkerReply);

    try {
        wasiThreadStart(threadId, startArg);
    } catch (error) {
        const message = describeError(error);
        // Post the trap reason before notifying the fault cell so main can attach
        // the exact thread trap cause when the controller returns ENGINE_FAULT (-2).
        port.postMessage({
            type: 'fault',
            threadId,
            message,
        } satisfies TScanCleanupEngineThreadWorkerReply);
        try {
            reportNativeWasmThreadFault(memory, faultPointer);
        } catch {
            // Best-effort fault-cell notification after a thread trap.
        }
    }
}

startThreadWorker();
