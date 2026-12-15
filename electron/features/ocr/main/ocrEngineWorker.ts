import { loadVerifiedWasmModule, isWasmIntegrityError } from '@node-runtime/verifiedWasmLoader';
import { existsSync } from 'node:fs';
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
    /** Maximum intra-page threads this lane may use (1 keeps zero child pthreads). */
    maxThreads?: number | undefined;
}

const { engineDir, tessdataDir, maxThreads } = workerData as IOcrEngineWorkerData;
const resolvedMaxThreads = typeof maxThreads === 'number' && Number.isSafeInteger(maxThreads) && maxThreads > 1 ? maxThreads : 1;
const threadedWasmPath = join(engineDir, 'evb-tesseract-threads.wasm');
const threadedMjsPath = join(engineDir, 'evb-tesseract-threads.mjs');
const useThreadedEngine = existsSync(threadedWasmPath) && existsSync(threadedMjsPath);

/** Desktop's host for the OCR engine: threaded Relaxed-SIMD V8 build when staged, else universal SIMD128. */
const recognize = createTesseractEngine({
    maxThreads: useThreadedEngine ? resolvedMaxThreads : 1,
    loadEngine: async () => {
        if (useThreadedEngine) {
            const [imported, module] = await Promise.all([
                import(pathToFileURL(threadedMjsPath).href) as Promise<{ default: TTesseractModuleFactory }>,
                loadVerifiedWasmModule({ role: 'ocr-threads', filePath: threadedWasmPath }).then(({ module }) => module),
            ]);
            return {
                factory: imported.default,
                module,
            };
        }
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
