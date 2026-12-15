import {
    BROWSER_OCR_ENGINE_IMAGE_PATH,
    BROWSER_OCR_ENGINE_MAX_STDERR_CHARACTERS,
    BROWSER_OCR_ENGINE_TESSDATA_PATH,
    type IBrowserOcrEngineResult,
    type IOcrPassPlan,
} from '@contracts/browserOcrEngine';
import type { TOcrModelCode } from '@contracts/ocrLanguages';
import { isBilevelPnm, reducePnmForReread } from '@ocr-core/ppmRaster';
import { buildTesseractPassArgv, tesseractPassOutputPath } from '@ocr-core/tesseractRecipe';

/**
 * The exact sorted union of models a request's passes mount, keeping worker
 * loading and desktop pool admission on one source of truth.
 */
export function resolveTesseractRequestModels(request: Pick<IOcrEngineRequest<unknown>, 'passes'>): TOcrModelCode[] {
    return [...new Set(request.passes.flatMap((pass) => pass.models))].sort();
}

/** The part of the Emscripten module a pass uses (`scripts/build-tesseract-wasm.sh`). */
interface ITesseractModule {
    callMain(args: string[]): number;
    /** `callMain` copies argv onto the stack and never pops it, so each call restores the pointer. */
    stackSave(): number;
    stackRestore(pointer: number): void;
    FS: {
        mkdirTree(path: string): void;
        writeFile(path: string, data: Uint8Array, options?: { canOwn: boolean }): void;
        readFile(path: string): Uint8Array;
        unlink(path: string): void;
    };
    wasmMemory?: WebAssembly.Memory;
    HEAPU8?: Uint8Array;
    PThread?: {
        terminateAllThreads?: () => void;
    };
}

export interface ITesseractEngine {
    (request: IOcrEngineRequest): Promise<IOcrEngineResult>;
    /** Retained WebAssembly linear-memory size in bytes for the warm instance, or 0 when none is live. */
    getWasmMemoryBytes: () => number;
    /** Drops any warm instance and terminates its Emscripten pthread workers if present. */
    dispose: () => void;
}

function findWasmMemory(instance: WebAssembly.Instance | null, imports?: WebAssembly.Imports): WebAssembly.Memory | null {
    if (instance) {
        for (const value of Object.values(instance.exports)) {
            if (value instanceof WebAssembly.Memory) {
                return value;
            }
        }
    }
    if (imports) {
        for (const namespace of Object.values(imports)) {
            if (typeof namespace === 'object' && namespace !== null) {
                for (const value of Object.values(namespace)) {
                    if (value instanceof WebAssembly.Memory) {
                        return value;
                    }
                }
            }
        }
    }
    return null;
}

function readWasmMemoryBytes(memory: WebAssembly.Memory | null, module: ITesseractModule | null): number {
    if (memory) {
        return memory.buffer.byteLength;
    }
    if (module?.wasmMemory instanceof WebAssembly.Memory) {
        return module.wasmMemory.buffer.byteLength;
    }
    if (module?.HEAPU8 instanceof Uint8Array) {
        return module.HEAPU8.buffer.byteLength;
    }
    return 0;
}

export type TTesseractModuleFactory = (options: {
    evbPthreadPoolSize?: number | undefined;
    instantiateWasm: (
        imports: WebAssembly.Imports,
        receive: (instance: WebAssembly.Instance, module: WebAssembly.Module) => void,
    ) => object;
    print: (line: string) => void;
    printErr: (line: string) => void;
}) => Promise<ITesseractModule>;

/** One page's Tesseract passes over a PNM raster. */
export interface IOcrEngineRequest<TImage = Uint8Array> {
    image: TImage;
    passes: IOcrPassPlan[];
    /** Requested intra-page LSTM worker threads (clamped to the engine instance's pool size). */
    threads?: number | undefined;
}

export type IOcrEngineResult = IBrowserOcrEngineResult;

/** How a host supplies the engine and the pinned models to the worker that runs them. */
export interface ITesseractEngineSource {
    loadEngine: () => Promise<{
        factory: TTesseractModuleFactory;
        module: WebAssembly.Module;
    }>;
    loadModel: (code: TOcrModelCode) => Promise<Uint8Array>;
    /** Maximum intra-page threads this engine instance pre-spawns in its pthread pool (default 1). */
    maxThreads?: number | undefined;
    /** Samples a pass before its instance can be replaced or dropped on error. */
    observeWasmMemoryBytes?: (bytes: number) => void;
}

/**
 * The OCR engine as each worker runs it, in the browser and on desktop: the
 * pinned Tesseract compiled to WebAssembly, run as its command-line program
 * with the arguments `tesseractRecipe` builds from each pass's plan. A worker
 * keeps one warm instance, keyed by the pass's `initKey`; the host only
 * decides where the engine and models come from.
 */
export function createTesseractEngine(source: ITesseractEngineSource): ITesseractEngine {
    let enginePromise: ReturnType<ITesseractEngineSource['loadEngine']> | null = null;
    const models = new Map<TOcrModelCode, Promise<Uint8Array>>();
    let activeInstance: {
        key: string;
        module: ITesseractModule;
        memory: WebAssembly.Memory | null;
        log: { stderr: string };
    } | null = null;

    const loadEngine = () => {
        if (!enginePromise) {
            const loading = source.loadEngine();
            loading.catch(() => {
                enginePromise = null;
            });
            enginePromise = loading;
        }
        return enginePromise;
    };

    const loadModel = (code: TOcrModelCode) => {
        let model = models.get(code);
        if (!model) {
            model = source.loadModel(code);
            model.catch(() => models.delete(code));
            models.set(code, model);
        }
        return model;
    };

    const maxThreads =
        typeof source.maxThreads === 'number' && Number.isSafeInteger(source.maxThreads) && source.maxThreads > 1 ? source.maxThreads : 1;

    const dropActiveInstance = () => {
        if (!activeInstance) {
            return;
        }
        const retiring = activeInstance;
        activeInstance = null;
        try {
            retiring.module.PThread?.terminateAllThreads?.();
        } catch {
            // Best-effort cleanup of Emscripten pthread workers on instance replacement/drop.
        }
    };

    const readActiveMemoryBytes = () => (activeInstance ? readWasmMemoryBytes(activeInstance.memory, activeInstance.module) : 0);

    /**
     * Keeps the instance and its model weights across passes with one
     * `initKey`; the `-r3` CLI sets every per-call parameter (dpi, page
     * segmentation, thresholding, outputs) on each call and clears page
     * results, adaptive state and the document dictionary after it. Another
     * key gets a fresh instance.
     */
    const runPass = async (
        engine: Awaited<ReturnType<typeof loadEngine>>,
        image: Uint8Array,
        bilevel: boolean,
        threads: number,
        modelBytes: ReadonlyMap<TOcrModelCode, Uint8Array>,
        pass: IOcrPassPlan,
    ) => {
        if (activeInstance?.key !== pass.initKey) {
            dropActiveInstance();
            const log = { stderr: '' };
            let memory: WebAssembly.Memory | null = null;
            // The factory waits for `receive` and never learns that instantiation
            // failed, so its failure settles this promise instead of stalling it.
            // A failed engine is not retained: the next call loads it again.
            const module = await new Promise<ITesseractModule>((resolve, reject) => {
                engine
                    .factory({
                        ...(maxThreads > 1 ? { evbPthreadPoolSize: maxThreads - 1 } : {}),
                        instantiateWasm(imports, receive) {
                            WebAssembly.instantiate(engine.module, imports)
                                .then((created) => {
                                    memory = findWasmMemory(created, imports);
                                    receive(created, engine.module);
                                })
                                .catch(reject);
                            return {};
                        },
                        print: () => {},
                        printErr: (line) => {
                            if (log.stderr.length < BROWSER_OCR_ENGINE_MAX_STDERR_CHARACTERS) {
                                log.stderr = `${log.stderr}${line}\n`.slice(0, BROWSER_OCR_ENGINE_MAX_STDERR_CHARACTERS);
                            }
                        },
                    })
                    .then(resolve, reject);
            }).catch((error: unknown) => {
                enginePromise = null;
                throw error;
            });
            module.FS.mkdirTree('/work');
            for (const code of pass.models) {
                module.FS.writeFile(`${BROWSER_OCR_ENGINE_TESSDATA_PATH}/${code}.traineddata`, modelBytes.get(code)!, { canOwn: true });
            }
            activeInstance = {
                key: pass.initKey,
                module,
                memory,
                log,
            };
        }
        const { module: instance, log } = activeInstance;
        log.stderr = '';
        const outputPath = tesseractPassOutputPath(pass);
        // This input can serve several early-print passes, so MEMFS borrows it.
        instance.FS.writeFile(BROWSER_OCR_ENGINE_IMAGE_PATH, image, { canOwn: true });
        const effectiveThreads = Math.min(Math.max(1, threads), maxThreads);
        const exitCode = callTesseractMain(instance, buildTesseractPassArgv(pass, { bilevel, threads: effectiveThreads }));
        if (exitCode !== 0) {
            throw new Error(`Tesseract exited with code ${exitCode}: ${log.stderr.trim()}`);
        }
        let hocr: Uint8Array;
        try {
            hocr = instance.FS.readFile(outputPath);
        } catch {
            throw new Error(`Tesseract did not write ${outputPath}: ${log.stderr.trim()}`);
        }
        for (const path of [BROWSER_OCR_ENGINE_IMAGE_PATH, outputPath]) {
            instance.FS.unlink(path);
        }
        return {
            stderr: log.stderr,
            outputs: [hocr],
        };
    };

    /** Runs one page's passes in order; a failed page drops the instance it may have left in a bad state. */
    const recognize: ITesseractEngine = Object.assign(
        async function recognize(request: IOcrEngineRequest): Promise<IOcrEngineResult> {
            try {
                // Each pass mounts only its own sub-language closure, so e.g.
                // early-print ita_old/fra passes do not mount unrelated 100+ MiB models.
                const codes = resolveTesseractRequestModels(request);
                const [engine, ...loaded] = await Promise.all([loadEngine(), ...codes.map(loadModel)]);
                const modelBytes = new Map(codes.map((code, index) => [code, loaded[index]!]));
                // Sauvola thresholding is for gray and color pages; the raster's own samples decide.
                const bilevel = request.passes.some((pass) => pass.runtime.thresholdingMethod === 'sauvola') && isBilevelPnm(request.image);
                const requestedThreads =
                    typeof request.threads === 'number' && Number.isSafeInteger(request.threads) && request.threads > 1
                        ? request.threads
                        : 1;
                const passes: IOcrEngineResult['passes'] = [];
                for (const pass of request.passes) {
                    try {
                        const image = pass.runtime.reducedRaster ? reducePnmForReread(request.image) : request.image;
                        const useBilevel =
                            image === request.image ? bilevel : pass.runtime.thresholdingMethod === 'sauvola' && isBilevelPnm(image);
                        passes.push(await runPass(engine, image, useBilevel, requestedThreads, modelBytes, pass));
                    } finally {
                        source.observeWasmMemoryBytes?.(readActiveMemoryBytes());
                    }
                }
                return { passes };
            } catch (error) {
                dropActiveInstance();
                throw error;
            }
        },
        { getWasmMemoryBytes: readActiveMemoryBytes, dispose: dropActiveInstance },
    );
    return recognize;
}

/**
 * Runs the program's main once. `callMain` copies argv onto the stack and
 * never pops it, so each call restores the stack pointer.
 */
export function callTesseractMain(module: Pick<ITesseractModule, 'callMain' | 'stackSave' | 'stackRestore'>, args: readonly string[]) {
    const stackPointer = module.stackSave();
    try {
        return module.callMain([...args]);
    } finally {
        module.stackRestore(stackPointer);
    }
}
