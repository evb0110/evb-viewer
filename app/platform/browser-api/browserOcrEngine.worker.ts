/// <reference lib="webworker" />

import '@app/platform/legacyBrowserBuiltins';
import {
    BROWSER_OCR_CANONICAL_RASTER_MISSING_CODE,
    parseBrowserOcrEngineRequest,
    parseBrowserOcrReleaseRasterControl,
    type IBrowserOcrEngineResult,
    type TBrowserOcrImage,
    type TBrowserOcrRecognizeRequest,
} from '@contracts/browserOcrEngine';
import { OCR_LANGUAGE_MODEL_BYTES, type TOcrModelCode } from '@contracts/ocrLanguages';
import { BROWSER_OCR_ENGINE_GLUE_PATH, BROWSER_OCR_ENGINE_WASM_PATH } from '@app/platform/browser/browserToolWasmPaths';
import { compileWasmWithDeadline, handlePrecompiledWasmModuleMessage, resolveWasmUrl } from '@app/platform/browser/loadWasmWithDeadline';
import { assembleBrowserPdfRasterPpm } from '@app/platform/browser-api/assembleBrowserPdfRasterPpm';
import { isBrowserOcrStorageFullError, readCachedOcrModel } from '@app/platform/browser-api/browserOcrModels';
import { getBrowserPageOpsWorkerRequestId } from '@contracts/browserPageOpsWorker';
import { getErrorMessage } from '@app/utils/error';
import type { TOcrErrorCode } from '@contracts/electronApiOcr';
import type { ISerializableErrorEnvelope } from '@contracts/serializableError';
import { createTesseractEngine, type TTesseractModuleFactory } from '@ocr-core/tesseractEngine';

declare const self: DedicatedWorkerGlobalScope;

let peakWasmMemoryBytes = 0;
let cachedModelBytes = 0;
let retainedRaster: { id: string; ppm: Uint8Array } | null = null;
const requestedModels = new Set<TOcrModelCode>();
const recognizeWithEngine = createTesseractEngine({
    loadEngine: async () => {
        // Load the glue and binary from the same immutable cohort.
        const [imported, module] = await Promise.all([
            import(/* @vite-ignore */ resolveWasmUrl(BROWSER_OCR_ENGINE_GLUE_PATH)) as Promise<{ default: TTesseractModuleFactory }>,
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
    retainedRasterBytes: retainedRaster?.ppm.byteLength ?? 0,
});

class CanonicalRasterMissingError extends Error {
    public constructor(rasterId: string) {
        super(`Canonical raster "${rasterId}" is not retained in this worker`);
        this.name = 'CanonicalRasterMissingError';
    }
}

function readRaster(image: TBrowserOcrImage) {
    return image instanceof Uint8Array ? image : assembleBrowserPdfRasterPpm(image);
}

async function recognize(payload: TBrowserOcrRecognizeRequest['payload']): Promise<IBrowserOcrEngineResult> {
    if ('cachedRasterId' in payload) {
        if (retainedRaster === null || retainedRaster.id !== payload.cachedRasterId) {
            throw new CanonicalRasterMissingError(payload.cachedRasterId);
        }
        return await recognizeWithEngine({
            passes: payload.passes,
            image: retainedRaster.ppm,
        });
    }
    const ppm = readRaster(payload.image);
    if (payload.retainRasterId !== undefined) {
        retainedRaster = { id: payload.retainRasterId, ppm };
    }
    try {
        return await recognizeWithEngine({
            passes: payload.passes,
            image: ppm,
        });
    } catch (error) {
        if (payload.retainRasterId !== undefined && retainedRaster?.id === payload.retainRasterId) {
            retainedRaster = null;
        }
        throw error;
    }
}

self.addEventListener('message', async (event: MessageEvent<unknown>) => {
    if (handlePrecompiledWasmModuleMessage(event.data)) {
        return;
    }
    const releaseControl = parseBrowserOcrReleaseRasterControl(event.data);
    if (releaseControl !== null) {
        if (releaseControl.payload.rasterId === undefined || retainedRaster?.id === releaseControl.payload.rasterId) {
            retainedRaster = null;
        }
        return;
    }
    const request = parseBrowserOcrEngineRequest(event.data);
    if (request === null || (request.type !== 'recognize' && request.type !== 'take-raster')) {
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
    if (request.type === 'take-raster') {
        if (retainedRaster !== null && retainedRaster.id === request.payload.rasterId) {
            const { ppm } = retainedRaster;
            retainedRaster = null;
            self.postMessage(
                {
                    id: request.id,
                    ok: true,
                    type: request.type,
                    data: { image: ppm },
                    ...readMemory(),
                },
                [ppm.buffer],
            );
            return;
        }
        self.postMessage({
            id: request.id,
            ok: true,
            type: request.type,
            data: { image: null },
            ...readMemory(),
        });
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
        const errorEnvelope: ISerializableErrorEnvelope<string> | undefined =
            error instanceof CanonicalRasterMissingError
                ? {
                      code: BROWSER_OCR_CANONICAL_RASTER_MISSING_CODE,
                      message,
                      retryable: true,
                  }
                : isBrowserOcrStorageFullError(error)
                  ? ({
                        code: 'OCR_STORAGE_QUOTA_EXCEEDED',
                        message,
                        retryable: false,
                    } satisfies ISerializableErrorEnvelope<TOcrErrorCode>)
                  : undefined;
        self.postMessage({
            id: request.id,
            ok: false,
            error: message,
            ...(errorEnvelope === undefined ? {} : { errorEnvelope }),
            ...readMemory(),
        });
    } finally {
        if ('image' in request.payload && !(request.payload.image instanceof Uint8Array)) {
            request.payload.image.tiles.forEach((tile) => tile.close());
        }
    }
});
