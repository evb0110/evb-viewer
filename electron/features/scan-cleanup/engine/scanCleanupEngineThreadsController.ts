import { parentPort, workerData } from 'worker_threads';
import { admitNativeWasmTool } from '@contracts/admitNativeWasmTool';
import {
    createNativeWasmLineWriter,
    createNativeWasmThreadImports,
    createNativeWasmThreadMemory,
    NATIVE_WASM_THREADS_INITIAL_MEMORY_PAGES,
    NATIVE_WASM_THREADS_MAXIMUM_MEMORY_PAGES,
} from '@contracts/nativeWasmThreadHost';
import { isRecord } from '@contracts/runtimeGuards';
import { SCAN_CLEANUP_ENGINE_MAX_THREADS } from '@electron/features/scan-cleanup/engine/scanCleanupEngineBudget';
import { createScanCleanupEngineCallServer } from '@electron/features/scan-cleanup/engine/scanCleanupEngineCallCore';
import {
    ScanCleanupEngineError,
    type IScanCleanupEngineThreadsControllerWorkerData,
    type IScanCleanupEngineThreadSpawnDescriptor,
    type TScanCleanupEngineThreadsControllerReply,
} from '@electron/features/scan-cleanup/engine/scanCleanupEngineProtocol';

function isValidControllerWorkerData(value: unknown): value is IScanCleanupEngineThreadsControllerWorkerData {
    if (
        !isRecord(value) ||
        !(value.module instanceof WebAssembly.Module) ||
        typeof value.moduleSha256 !== 'string' ||
        !/^[\da-f]{64}$/u.test(value.moduleSha256) ||
        typeof value.threads !== 'number' ||
        !Number.isSafeInteger(value.threads) ||
        value.threads < 1 ||
        value.threads > SCAN_CLEANUP_ENGINE_MAX_THREADS
    ) {
        return false;
    }
    if (value.maximumMemoryPages !== undefined) {
        if (
            typeof value.maximumMemoryPages !== 'number' ||
            !Number.isSafeInteger(value.maximumMemoryPages) ||
            value.maximumMemoryPages < NATIVE_WASM_THREADS_INITIAL_MEMORY_PAGES ||
            value.maximumMemoryPages > NATIVE_WASM_THREADS_MAXIMUM_MEMORY_PAGES
        ) {
            return false;
        }
    }
    return true;
}

function isFaultCellSet(memory: WebAssembly.Memory, faultPointer: number): boolean {
    if (faultPointer === 0 || faultPointer + 4 > memory.buffer.byteLength) {
        return false;
    }
    return Atomics.load(new Int32Array(memory.buffer), faultPointer >>> 2) !== 0;
}

function startControllerWorker(): void {
    const port = parentPort;
    if (!port) {
        return;
    }

    const server = createScanCleanupEngineCallServer(port);
    if (!isValidControllerWorkerData(workerData)) {
        server.reportStartupFailure('Invalid scan-cleanup threads controller worker payload');
        return;
    }

    try {
        const { moduleSha256 } = workerData;
        const memory = createNativeWasmThreadMemory(workerData.maximumMemoryPages);
        const pendingSpawns: IScanCleanupEngineThreadSpawnDescriptor[] = [];
        const writeOutput = createNativeWasmLineWriter((line) => {
            process.stderr.write(`scan-cleanup-controller: ${line}\n`);
        });

        const instance = new WebAssembly.Instance(
            workerData.module,
            createNativeWasmThreadImports({
                memory,
                writeOutput,
                spawnThread: (startArg: number) => {
                    if (pendingSpawns.length >= workerData.threads) {
                        return -1;
                    }
                    const threadId = pendingSpawns.length + 1;
                    pendingSpawns.push({ threadId, startArg });
                    return threadId;
                },
                onProgress: server.reportProgress,
            }),
        );

        const admitted = admitNativeWasmTool(instance.exports, {
            prefix: 'evb_scan_cleanup',
            runExport: 'run',
            expectedMemory: memory,
            extraFunctions: { _initialize: 0, evb_scan_cleanup_start_threads: 1, evb_scan_cleanup_thread_fault_ptr: 0 },
        });
        if (!admitted.ok) {
            throw new ScanCleanupEngineError('ENGINE_UNAVAILABLE', admitted.reason);
        }
        admitted.extra._initialize();
        const faultPointer = admitted.extra.evb_scan_cleanup_thread_fault_ptr() >>> 0;
        const startedCount = admitted.extra.evb_scan_cleanup_start_threads(workerData.threads);
        if (startedCount !== workerData.threads || pendingSpawns.length !== workerData.threads) {
            throw new ScanCleanupEngineError(
                'ENGINE_UNAVAILABLE',
                `Threaded scan-cleanup WASM started ${startedCount} of ${workerData.threads} Rayon threads`,
            );
        }

        server.attach({
            variant: 'threads',
            exports: admitted.tool,
            moduleSha256,
            isFaulted: () => isFaultCellSet(memory, faultPointer),
        });

        port.postMessage({
            type: 'spawn-threads',
            moduleSha256,
            module: workerData.module,
            memory,
            faultPointer,
            spawns: pendingSpawns,
            linearMemoryBytes: memory.buffer.byteLength,
        } satisfies TScanCleanupEngineThreadsControllerReply);
    } catch (error) {
        server.reportStartupFailure(error);
    }
}

startControllerWorker();
