/// <reference lib="webworker" />

import {
    BROWSER_OCR_ENGINE_REVISION,
    parseBrowserOcrEngineRequest,
    type IBrowserOcrEngineResult,
    type TBrowserOcrRecognizeRequest,
} from '@contracts/browserOcrEngine';
import {assembleBrowserPdfRasterPpm} from '@app/platform/browser-api/assembleBrowserPdfRasterPpm';
import {isBrowserOcrStorageFullError, readCachedOcrModel} from '@app/platform/browser-api/browserOcrModels';
import {getBrowserPageOpsWorkerRequestId} from '@contracts/browserPageOpsWorker';
import {getErrorMessage} from '@app/utils/error';
import type {TOcrErrorCode} from '@contracts/electronApiOcr';
import type {ISerializableErrorEnvelope} from '@contracts/serializableError';
import {createTesseractEngine, type TTesseractModuleFactory} from '@ocr-core/tesseractEngine';

declare const self: DedicatedWorkerGlobalScope;

const recognizeWithEngine = createTesseractEngine({
    loadEngine: async () => {
        // Each revision's pair has its own immutable names (scripts/wasm-artifacts.mjs),
        // so a deploy never pairs this module with another revision's binary.
        const enginePath = `/wasm/evb-tesseract-${BROWSER_OCR_ENGINE_REVISION}`;
        const [imported, module] = await Promise.all([
            import(/* @vite-ignore */ new URL(`${enginePath}.mjs`, self.location.href).href) as Promise<{default: TTesseractModuleFactory}>,
            WebAssembly.compileStreaming(fetch(new URL(`${enginePath}.wasm`, self.location.href))),
        ]);
        return {
            factory: imported.default,
            module,
        };
    },
    loadModel: readCachedOcrModel,
});

function readRaster(image: TBrowserOcrRecognizeRequest['payload']['image']) {
    return image instanceof Uint8Array ? image : assembleBrowserPdfRasterPpm(image);
}

function recognize(payload: TBrowserOcrRecognizeRequest['payload']): Promise<IBrowserOcrEngineResult> {
    return recognizeWithEngine({
        ...payload,
        image: readRaster(payload.image),
    });
}

self.addEventListener('message', async (event: MessageEvent<unknown>) => {
    const request = parseBrowserOcrEngineRequest(event.data);
    if (request === null || request.type !== 'recognize') {
        const id = getBrowserPageOpsWorkerRequestId(event.data);
        if (id !== null) {
            self.postMessage({
                id,
                ok: false,
                error: 'Invalid browser OCR engine request',
            });
        }
        return;
    }
    try {
        const data = await recognize(request.payload);
        self.postMessage(
            {
                id: request.id,
                ok: true,
                type: request.type,
                data,
                wasmMemoryBytes: recognizeWithEngine.getWasmMemoryBytes(),
            },
            data.passes.flatMap((pass) => pass.outputs.map((output) => output.buffer)),
        );
    } catch (error) {
        const message = getErrorMessage(error);
        self.postMessage({
            id: request.id,
            ok: false,
            error: message,
            // A model this worker repaired but could not store ends the job, as one the page stores does.
            ...(isBrowserOcrStorageFullError(error)
                ? {
                      errorEnvelope: {
                          code: 'OCR_STORAGE_QUOTA_EXCEEDED',
                          message,
                          retryable: false,
                      } satisfies ISerializableErrorEnvelope<TOcrErrorCode>,
                  }
                : {}),
            wasmMemoryBytes: recognizeWithEngine.getWasmMemoryBytes(),
        });
    } finally {
        if (!(request.payload.image instanceof Uint8Array)) {
            request.payload.image.tiles.forEach((tile) => tile.close());
        }
    }
});
