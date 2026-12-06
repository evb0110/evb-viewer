/// <reference lib="webworker" />

import {parseBrowserOcrEngineRequest, type IBrowserOcrEngineResult, type TBrowserOcrRecognizeRequest} from '@contracts/browserOcrEngine';
import {OCR_LANGUAGE_MODEL_BYTES, type TOcrModelCode} from '@contracts/ocrLanguages';
import {BROWSER_OCR_ENGINE_GLUE_PATH, BROWSER_OCR_ENGINE_WASM_PATH} from '@app/platform/browser/browserToolWasmPaths';
import {compileWasmWithDeadline, handlePrecompiledWasmModuleMessage, resolveWasmUrl} from '@app/platform/browser/loadWasmWithDeadline';
import {assembleBrowserPdfRasterPpm} from '@app/platform/browser-api/assembleBrowserPdfRasterPpm';
import {isBrowserOcrStorageFullError, readCachedOcrModel} from '@app/platform/browser-api/browserOcrModels';
import {getBrowserPageOpsWorkerRequestId} from '@contracts/browserPageOpsWorker';
import {getErrorMessage} from '@app/utils/error';
import type {TOcrErrorCode} from '@contracts/electronApiOcr';
import type {ISerializableErrorEnvelope} from '@contracts/serializableError';
import {createTesseractEngine, type TTesseractModuleFactory} from '@ocr-core/tesseractEngine';

declare const self: DedicatedWorkerGlobalScope;

let peakWasmMemoryBytes = 0;
let cachedModelBytes = 0;
const requestedModels = new Set<TOcrModelCode>();
const recognizeWithEngine = createTesseractEngine({
    loadEngine: async () => {
        // Load the glue and binary from the same immutable cohort.
        const [imported, module] = await Promise.all([
            import(/* @vite-ignore */ resolveWasmUrl(BROWSER_OCR_ENGINE_GLUE_PATH)) as Promise<{default: TTesseractModuleFactory}>,
            compileWasmWithDeadline(resolveWasmUrl(BROWSER_OCR_ENGINE_WASM_PATH)),
        ]);
        return {
            factory: imported.default,
            module,
        };
    },
    // Charge the pinned model's backing even if another model fails while it is still loading.
    loadModel: (code) => {
        if (!requestedModels.has(code)) {
            requestedModels.add(code);
            cachedModelBytes += OCR_LANGUAGE_MODEL_BYTES[code];
        }
        return readCachedOcrModel(code);
    },
    observeWasmMemoryBytes: (bytes) => {
        peakWasmMemoryBytes = Math.max(peakWasmMemoryBytes, bytes);
    },
});

const readMemory = () => ({
    wasmMemoryBytes: recognizeWithEngine.getWasmMemoryBytes(),
    residentBytes: peakWasmMemoryBytes + cachedModelBytes,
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
    if (handlePrecompiledWasmModuleMessage(event.data)) {
        return;
    }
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
                ...readMemory(),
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
            ...readMemory(),
        });
    } finally {
        if (!(request.payload.image instanceof Uint8Array)) {
            request.payload.image.tiles.forEach((tile) => tile.close());
        }
    }
});
