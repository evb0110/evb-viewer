import { parentPort, workerData } from 'worker_threads';
import { admitNativeWasmTool } from '@contracts/admitNativeWasmTool';
import { isRecord } from '@contracts/runtimeGuards';
import { createScanCleanupEngineCallServer } from '@electron/features/scan-cleanup/engine/scanCleanupEngineCallCore';
import {
    ScanCleanupEngineError,
    type IScanCleanupEngineWorkerData,
    type TScanCleanupEngineWorkerReply,
} from '@electron/features/scan-cleanup/engine/scanCleanupEngineProtocol';

function isValidWorkerData(value: unknown): value is IScanCleanupEngineWorkerData {
    return (
        isRecord(value) &&
        value.module instanceof WebAssembly.Module &&
        typeof value.moduleSha256 === 'string' &&
        /^[\da-f]{64}$/u.test(value.moduleSha256)
    );
}

function startWorker() {
    const port = parentPort;
    if (!port) {
        return;
    }

    const server = createScanCleanupEngineCallServer(port);
    if (!isValidWorkerData(workerData)) {
        server.reportStartupFailure('Invalid scan-cleanup engine worker payload');
        return;
    }

    try {
        const { moduleSha256 } = workerData;
        const instance = new WebAssembly.Instance(workerData.module, {
            env: {
                evb_now_ms: () => performance.now(),
                evb_progress: server.reportProgress,
            },
        });
        const admitted = admitNativeWasmTool(instance.exports, { prefix: 'evb_scan_cleanup', runExport: 'run' });
        if (!admitted.ok) {
            throw new ScanCleanupEngineError('ENGINE_UNAVAILABLE', admitted.reason);
        }
        const exports = admitted.tool;
        server.attach({ variant: 'single', exports, moduleSha256 });
        port.postMessage({
            type: 'ready',
            moduleSha256,
            linearMemoryBytes: exports.memory.buffer.byteLength,
        } satisfies TScanCleanupEngineWorkerReply);
    } catch (error) {
        server.reportStartupFailure(error);
    }
}

startWorker();
