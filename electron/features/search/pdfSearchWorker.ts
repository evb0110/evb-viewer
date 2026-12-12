import { parentPort, workerData } from 'node:worker_threads';
import { hasNativeErrorCode } from '@contracts/nativeErrors';
import { createPdfSearchWasmRunner } from '@electron/features/search/pdfSearchWasmRunner';
import {
    createPdfSearchWorkerIndexCache,
    executePdfSearchWorkerCommand,
    type IWorkerIndexFileStamp,
    type TPdfSearchWorkerDirectCommand,
} from '@electron/features/search/pdfSearchWorkerOps';
import { getErrorMessage } from '@electron/utils/error';
import { WasmJobCollector } from '@wasm-runtime/wasmJobTelemetry';

interface IPdfSearchWorkerData {
    wasmModule: WebAssembly.Module;
}

type TWorkerMessage =
    | {
          control: 'evict';
          indexPath?: string;
      }
    | {
          control: 'commitPending';
          pendingCacheToken: string;
          indexPath: string;
          fileStamp?: IWorkerIndexFileStamp;
      }
    | {
          control: 'discardPending';
          pendingCacheToken?: string;
      }
    | {
          type: 'cancel';
          requestId?: number;
          reason?: string;
      }
    | {
          id: number;
          command: TPdfSearchWorkerDirectCommand;
      };

if (
    !parentPort ||
    !workerData ||
    typeof workerData !== 'object' ||
    !('wasmModule' in workerData) ||
    !((workerData as { wasmModule?: unknown }).wasmModule instanceof WebAssembly.Module)
) {
    throw new Error('Invalid PDF search worker startup payload');
}
const port = parentPort;

const runner = createPdfSearchWasmRunner((workerData as IPdfSearchWorkerData).wasmModule);
const indexCache = createPdfSearchWorkerIndexCache();

async function handleDirectCommand(id: number, command: TPdfSearchWorkerDirectCommand) {
    const telemetry = new WasmJobCollector();
    runner.beginRequest(telemetry);
    telemetry.begin('executeMs');
    try {
        const data = await executePdfSearchWorkerCommand(runner, command, { indexCache, telemetry });
        telemetry.end('executeMs');
        port.postMessage({
            id,
            ok: true,
            data,
            ...runner.finishRequest(),
            telemetry: telemetry.summary(),
        });
    } catch (error) {
        telemetry.end('executeMs');
        port.postMessage({
            id,
            ok: false,
            error: getErrorMessage(error),
            ...runner.finishRequest(),
            telemetry: telemetry.summary(),
            ...(hasNativeErrorCode(error) ? { nativeErrorCode: error.code } : {}),
        });
    }
}

port.on('message', (message: TWorkerMessage) => {
    if (!message || typeof message !== 'object') {
        return;
    }
    if ('control' in message) {
        if (message.control === 'evict') {
            indexCache.evict(message.indexPath);
        } else if (message.control === 'commitPending') {
            indexCache.commitPending(message.pendingCacheToken, message.indexPath, message.fileStamp);
        } else if (message.control === 'discardPending') {
            indexCache.discardPending(message.pendingCacheToken);
        }
        return;
    }
    if ('type' in message) {
        return;
    }
    const { id, command } = message;
    void handleDirectCommand(id, command).catch((error: unknown) => {
        port.postMessage({
            id,
            ok: false,
            error: getErrorMessage(error),
            ...runner.finishRequest(),
            ...(hasNativeErrorCode(error) ? { nativeErrorCode: error.code } : {}),
        });
    });
});
