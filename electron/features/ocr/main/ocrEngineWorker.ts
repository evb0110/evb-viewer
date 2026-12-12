import { loadVerifiedWasmModule, isWasmIntegrityError } from '@node-runtime/verifiedWasmLoader';
import { join } from 'node:path';
import { pathToFileURL } from 'node:url';
import { parentPort, workerData } from 'node:worker_threads';
import { createTesseractEngine, type TTesseractModuleFactory } from '@ocr-core/tesseractEngine';
import type { IOcrEngineLaneReply, IOcrEngineLaneRequest } from '@electron/features/ocr/main/ocrEngineHostProtocol';
import { readFileBytes, readOcrEngineImage } from '@electron/features/ocr/main/ocrEngineImage';

/** Where the engine and the installed models are; the pool passes it to each worker. */
export interface IOcrEngineWorkerData {
    engineDir: string;
    tessdataDir: string;
}

const { engineDir, tessdataDir } = workerData as IOcrEngineWorkerData;

/** Desktop's host for the browser's engine: the same module and models, read from disk. */
const recognize = createTesseractEngine({
    loadEngine: async () => {
        const [imported, module] = await Promise.all([
            import(pathToFileURL(join(engineDir, 'evb-tesseract.mjs')).href) as Promise<{ default: TTesseractModuleFactory }>,
            loadVerifiedWasmModule({ role: 'ocr', filePath: join(engineDir, 'evb-tesseract.wasm') }).then(({ module }) => module),
        ]);
        return {
            factory: imported.default,
            module,
        };
    },
    loadModel: (code) => readFileBytes(join(tessdataDir, `${code}.traineddata`)),
});

if (!parentPort) {
    throw new Error('OCR engine worker requires a parentPort');
}
const port = parentPort;

async function handleLaneRequest({ id, request }: IOcrEngineLaneRequest) {
    try {
        const result = await recognize({
            ...request,
            image: await readOcrEngineImage(request.image),
        });
        port.postMessage(
            {
                id,
                ok: true,
                result,
                wasmMemoryBytes: recognize.getWasmMemoryBytes(),
            } satisfies IOcrEngineLaneReply,
            result.passes.flatMap((pass) => pass.outputs.map((output) => output.buffer as ArrayBuffer)),
        );
    } catch (error) {
        port.postMessage({
            id,
            ok: false,
            ...(isWasmIntegrityError(error) ? { errorCode: error.code } : {}),
            error: error instanceof Error ? error.message : String(error),
            wasmMemoryBytes: recognize.getWasmMemoryBytes(),
        } satisfies IOcrEngineLaneReply);
    }
}

port.on('message', (message: IOcrEngineLaneRequest) => {
    void handleLaneRequest(message).catch((error: unknown) => {
        port.postMessage({
            id: message.id,
            ok: false,
            ...(isWasmIntegrityError(error) ? { errorCode: error.code } : {}),
            error: error instanceof Error ? error.message : String(error),
            wasmMemoryBytes: recognize.getWasmMemoryBytes(),
        } satisfies IOcrEngineLaneReply);
    });
});
