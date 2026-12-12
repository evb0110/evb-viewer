import {
    detectBrowserEngine,
    isMobileBrowserUserAgent,
    readNavigatorBrowserMemoryEnvironment,
    type IBrowserMemoryEnvironment,
} from '@app/utils/performanceProfile';
import { HOST_TIER_LOW_CPU_MAX } from '@contracts/hostResourceProfile';
import {
    isPrecompiledWasmModuleMessage,
    isRealWasmModule,
    parsePrecompiledWasmModuleMessage,
    PRECOMPILED_WASM_MODULE_MESSAGE_TYPE,
    type IPrecompiledWasmModuleMessage,
} from '@contracts/precompiledWasmModule';
import type { WasmJobCollector } from '@wasm-runtime/wasmJobTelemetry';
export { PRECOMPILED_WASM_MODULE_MESSAGE_TYPE, type IPrecompiledWasmModuleMessage } from '@contracts/precompiledWasmModule';

const DEFAULT_WASM_STALL_TIMEOUT_MS = 30_000;
const MIB = 1024 * 1024;
export const WASM_MEMORY_HIGH_WATER_LOW_BYTES = 128 * MIB;
export const WASM_MEMORY_HIGH_WATER_WEBKIT_BYTES = 192 * MIB;
export const WASM_MEMORY_HIGH_WATER_HIGH_BYTES = 256 * MIB;

/**
 * The linear memory above which a thread lets go of its cached instance of a WASM tool once a request on it
 * ends. WebAssembly memory never shrinks, so without this one large document's heap growth stays held for the
 * rest of the session.
 *
 * Differentiates explicit low memory (`deviceMemory <= 4`, mobile, or `<= 2` cores -> 128 MiB) from
 * `deviceMemory === undefined` (Safari/Firefox intentionally omit `navigator.deviceMemory`): desktop Firefox
 * uses 256 MiB like Chromium `> 4 GiB`, while desktop WebKit (and unknown desktop browsers omitting
 * `deviceMemory`) uses 192 MiB to avoid constant WASM churn on 16+ GiB Macs while respecting WebKit's
 * tighter per-tab WASM linear-memory ceiling.
 */
export function wasmMemoryHighWaterBytes(deviceMemory?: number, environment?: Omit<IBrowserMemoryEnvironment, 'deviceMemory'>) {
    const nav = environment ? undefined : readNavigatorBrowserMemoryEnvironment();
    const resolvedDeviceMemory = deviceMemory !== undefined ? deviceMemory : nav?.deviceMemory;
    const userAgent = environment?.userAgent ?? nav?.userAgent;
    const resolvedMaxTouchPoints = environment?.maxTouchPoints ?? nav?.maxTouchPoints;
    const maxTouchPoints = resolvedMaxTouchPoints ?? 0;
    const explicitMobile = environment?.mobile ?? nav?.mobile;
    const mobile = explicitMobile ?? (environment?.userAgent !== undefined ? isMobileBrowserUserAgent(userAgent, maxTouchPoints) : false);
    if (mobile) {
        return WASM_MEMORY_HIGH_WATER_LOW_BYTES;
    }
    const hardwareConcurrency = environment?.hardwareConcurrency ?? nav?.hardwareConcurrency;
    if (
        typeof hardwareConcurrency === 'number' &&
        Number.isFinite(hardwareConcurrency) &&
        hardwareConcurrency > 0 &&
        hardwareConcurrency <= HOST_TIER_LOW_CPU_MAX
    ) {
        return WASM_MEMORY_HIGH_WATER_LOW_BYTES;
    }
    if (typeof resolvedDeviceMemory === 'number' && Number.isFinite(resolvedDeviceMemory) && resolvedDeviceMemory > 0) {
        return resolvedDeviceMemory > 4 ? WASM_MEMORY_HIGH_WATER_HIGH_BYTES : WASM_MEMORY_HIGH_WATER_LOW_BYTES;
    }
    const engine = detectBrowserEngine(userAgent);
    if (engine === 'firefox') {
        return WASM_MEMORY_HIGH_WATER_HIGH_BYTES;
    }
    // WebKit WorkerNavigator omits `maxTouchPoints`, so a Macintosh user agent in a
    // worker cannot distinguish macOS Safari from desktop-UA iPadOS Safari; keep the
    // conservative 128 MiB floor unless desktop WebKit is confirmed.
    if (
        engine === 'webkit' &&
        userAgent !== undefined &&
        /Macintosh/u.test(userAgent) &&
        explicitMobile !== false &&
        typeof resolvedMaxTouchPoints !== 'number'
    ) {
        return WASM_MEMORY_HIGH_WATER_LOW_BYTES;
    }
    return WASM_MEMORY_HIGH_WATER_WEBKIT_BYTES;
}

/** Whether an instance's memory grew past `wasmMemoryHighWaterBytes`, so its thread should load a fresh one. */
export const exceedsWasmMemoryHighWater = (memory: WebAssembly.Memory) => memory.buffer.byteLength > wasmMemoryHighWaterBytes();

interface IReadyWasmModule {
    module: WebAssembly.Module;
    digest: string;
    speculative?: { expiresAt: number; drop: () => void };
}

const moduleDigests = new WeakMap<WebAssembly.Module, Promise<string>>();
const readyModules = new Map<string, IReadyWasmModule>();
const latestLoads = new Map<string, { digest?: Promise<string> }>();
const sharedCompiledWasmPromises = new Map<string, Promise<IReadyWasmModule>>();

export function readWasmModuleDigest(module: WebAssembly.Module) {
    return moduleDigests.get(module);
}

export function registerPrecompiledWasmModule(path: string, module: WebAssembly.Module, digest: string) {
    const ready = parsePrecompiledWasmModuleMessage({ type: PRECOMPILED_WASM_MODULE_MESSAGE_TYPE, path, module, digest });
    if (ready && !moduleDigests.has(module)) {
        moduleDigests.set(module, Promise.resolve(ready.digest));
        const key = wasmCacheKey(path);
        readyModules.get(key)?.speculative?.drop();
        readyModules.set(key, ready);
    }
}

export function hasPrecompiledWasmModule(path: string) {
    return readyModules.has(wasmCacheKey(path));
}

/** A speculative backing is held only until its lease ends or a worker claims it. */
export function retainSpeculativeWasmModule(
    path: string,
    message: Pick<IPrecompiledWasmModuleMessage, 'module' | 'digest'>,
    expiresAt: number,
    onDrop: () => void,
) {
    const key = wasmCacheKey(path);
    const ready = parsePrecompiledWasmModuleMessage({ type: PRECOMPILED_WASM_MODULE_MESSAGE_TYPE, path, ...message });
    if (!ready || readyModules.has(key) || sharedCompiledWasmPromises.has(key)) {
        return null;
    }
    const drop = () => {
        if (readyModules.get(key)?.speculative?.drop === drop) {
            readyModules.delete(key);
            onDrop();
        }
    };
    readyModules.set(key, { ...ready, speculative: { expiresAt, drop } });
    return drop;
}

/** Consumes preload control messages even when their payload is invalid. */
export function handlePrecompiledWasmModuleMessage(data: unknown): boolean {
    if (!isPrecompiledWasmModuleMessage(data)) {
        return false;
    }
    const parsed = parsePrecompiledWasmModuleMessage(data);
    if (parsed) {
        registerPrecompiledWasmModule(parsed.path, parsed.module, parsed.digest);
    }
    return true;
}

export function resolveWasmUrl(path: string) {
    const baseHref = globalThis.location?.href ?? (globalThis as { self?: { location?: { href?: string } } }).self?.location?.href;
    return baseHref ? new URL(path, baseHref).toString() : path;
}

/**
 * Compiles `path` once in this context and caches the resulting `WebAssembly.Module`
 * and SHA-256 digest for sharing across worker pool clones. A failed compile is
 * evicted so the next caller retries.
 */
export function compileWasmModuleOnce(path: string, stallTimeoutMs = DEFAULT_WASM_STALL_TIMEOUT_MS) {
    const key = wasmCacheKey(path);
    const existing = sharedCompiledWasmPromises.get(key);
    if (existing) {
        return existing;
    }
    const pending = (async () => {
        const url = resolveWasmUrl(path);
        const module = await compileWasmWithDeadline(url, stallTimeoutMs);
        const digest = await readWasmModuleDigest(module);
        if (digest === undefined) {
            throw new Error('The WebAssembly module has no SHA-256');
        }
        return { module, digest };
    })();
    sharedCompiledWasmPromises.set(key, pending);
    pending.catch(() => {
        if (sharedCompiledWasmPromises.get(key) === pending) {
            sharedCompiledWasmPromises.delete(key);
        }
    });
    return pending;
}

/**
 * Posts already-compiled `WebAssembly.Module` instances for `paths` to `worker`
 * synchronously via structured clone so subsequent worker clones never recompile.
 * Cold modules compile off the main thread inside the first worker and report
 * their compiled module back to the parent thread, keeping the UI thread free
 * of fetch, SHA-256 hashing, and WASM compilation work.
 */
export function postPrecompiledWasmModules(worker: Worker, paths: readonly string[]) {
    if (typeof WebAssembly === 'undefined' || typeof WebAssembly.Module !== 'function') {
        return;
    }
    for (const path of paths) {
        const resolvedUrl = resolveWasmUrl(path);
        const ready = readyModules.get(wasmCacheKey(resolvedUrl));
        if (!ready || !isRealWasmModule(ready.module)) {
            continue;
        }
        if (ready.speculative && ready.speculative.expiresAt <= Date.now()) {
            ready.speculative.drop();
            continue;
        }
        try {
            worker.postMessage({
                type: PRECOMPILED_WASM_MODULE_MESSAGE_TYPE,
                path: resolvedUrl,
                module: ready.module,
                digest: ready.digest,
            } satisfies IPrecompiledWasmModuleMessage);
        } catch {
            // The worker can compile the binary itself if the clone fails.
        } finally {
            ready.speculative?.drop();
        }
    }
}

function reportCompiledWasmModuleToParent(url: string, module: WebAssembly.Module, digest: string) {
    if (
        typeof window !== 'undefined' ||
        typeof self === 'undefined' ||
        typeof self.postMessage !== 'function' ||
        !isRealWasmModule(module)
    ) {
        return;
    }
    try {
        self.postMessage({
            type: PRECOMPILED_WASM_MODULE_MESSAGE_TYPE,
            path: url,
            module,
            digest,
        } satisfies IPrecompiledWasmModuleMessage);
    } catch {
        // Non-dedicated worker context or structured-clone unavailable; ignore.
    }
}

function readReadyModule(key: string) {
    const ready = readyModules.get(key);
    if (ready?.speculative) {
        return undefined;
    }
    if (ready) {
        latestLoads.set(key, { digest: moduleDigests.get(ready.module)! });
    }
    return ready;
}

function observeLoad<TResult>(
    url: string,
    stallTimeoutMs: number,
    build: IWasmBuild<TResult>,
    moduleOf: (result: TResult) => WebAssembly.Module | undefined,
    telemetry: WasmJobCollector | null,
) {
    const key = wasmCacheKey(url);
    const load: { digest?: Promise<string> } = {};
    latestLoads.set(key, load);
    return fetchWasmWithDeadline(url, stallTimeoutMs, build, telemetry).then(({ result, digest }) => {
        load.digest = digest;
        const module = moduleOf(result);
        if (module) {
            moduleDigests.set(module, digest);
            void digest.then(
                (sha256) => {
                    if (isRealWasmModule(module) && latestLoads.get(key) === load) {
                        readyModules.get(key)?.speculative?.drop();
                        readyModules.set(key, { module, digest: sha256 });
                        reportCompiledWasmModuleToParent(resolveWasmUrl(url), module, sha256);
                    }
                },
                () => undefined,
            );
        }
        return result;
    });
}

function joinWasmChunks(chunks: readonly Uint8Array[]) {
    const bytes = new Uint8Array(chunks.reduce((total, chunk) => total + chunk.byteLength, 0));
    let offset = 0;
    for (const chunk of chunks) {
        bytes.set(chunk, offset);
        offset += chunk.byteLength;
    }
    return bytes.buffer;
}

async function sha256Hex(bytes: ArrayBuffer) {
    const digest = new Uint8Array(await crypto.subtle.digest('SHA-256', bytes));
    return Array.from(digest, (byte) => byte.toString(16).padStart(2, '0')).join('');
}

const wasmCacheKey = (url: string) => {
    const baseHref =
        globalThis.location?.href ??
        (globalThis as { self?: { location?: { href?: string } } }).self?.location?.href ??
        'https://evb.local/';
    try {
        const resolved = new URL(url, baseHref);
        resolved.hash = '';
        return resolved.toString();
    } catch {
        return url;
    }
};

/** The SHA-256 of the module last compiled from `url` in this context, if any. */
export function readLoadedWasmDigest(url: string) {
    return latestLoads.get(wasmCacheKey(url))?.digest ?? null;
}
const WASM_CONTENT_TYPE = 'application/wasm';

function servesWasmContentType(response: Response) {
    const contentType = response.headers.get('content-type') ?? '';
    return contentType.split(';', 1)[0]?.trim().toLowerCase() === WASM_CONTENT_TYPE;
}

function createWasmStallError(timeoutMs: number) {
    const error = new Error(`The WASM module download stalled: no data arrived for ${timeoutMs}ms`);
    error.name = 'TimeoutError';
    return error;
}

interface IWasmBuild<TResult> {
    /** Undefined where the browser lacks the streaming call; the build then buffers. */
    streaming: ((response: Response) => Promise<TResult>) | undefined;
    buffered: (bytes: ArrayBuffer) => Promise<TResult>;
}

/**
 * Fetches and instantiates a WASM module. The load is abandoned only when the
 * server sends nothing for `stallTimeoutMs`. A slow connection that keeps
 * delivering bytes finishes however long the whole download takes; compiling
 * after the last byte has no deadline. `telemetry` belongs to the request
 * that started this load and records its download, compile and binding.
 */
export function loadWasmWithDeadline(
    url: string,
    imports: WebAssembly.Imports = {},
    stallTimeoutMs = DEFAULT_WASM_STALL_TIMEOUT_MS,
    telemetry: WasmJobCollector | null = null,
) {
    const ready = readReadyModule(wasmCacheKey(url));
    if (ready) {
        telemetry?.setIfUnset('compileReadyMs', 0);
        return instantiateCompiledWasm(ready.module, imports, telemetry);
    }
    if (telemetry !== null) {
        return compileWasmWithDeadline(url, stallTimeoutMs, telemetry).then((module) =>
            instantiateCompiledWasm(module, imports, telemetry),
        );
    }
    return observeLoad(
        url,
        stallTimeoutMs,
        {
            streaming:
                typeof WebAssembly.instantiateStreaming === 'function'
                    ? (response) => WebAssembly.instantiateStreaming(response, imports)
                    : undefined,
            buffered: (bytes) => WebAssembly.instantiate(bytes, imports),
        },
        (result) => result.module,
        telemetry,
    );
}

async function instantiateCompiledWasm(module: WebAssembly.Module, imports: WebAssembly.Imports, telemetry: WasmJobCollector | null) {
    telemetry?.begin('instantiateMs');
    try {
        return { instance: await WebAssembly.instantiate(module, imports), module };
    } finally {
        telemetry?.end('instantiateMs');
    }
}

/** Fetches and compiles a WASM module under the stall deadline for repeated instantiation. */
export function compileWasmWithDeadline(
    url: string,
    stallTimeoutMs = DEFAULT_WASM_STALL_TIMEOUT_MS,
    telemetry: WasmJobCollector | null = null,
) {
    const ready = readReadyModule(wasmCacheKey(url));
    if (ready) {
        telemetry?.setIfUnset('compileReadyMs', 0);
        return Promise.resolve(ready.module);
    }
    return observeLoad(
        url,
        stallTimeoutMs,
        {
            streaming:
                typeof WebAssembly.compileStreaming === 'function' ? (response) => WebAssembly.compileStreaming(response) : undefined,
            buffered: (bytes) => WebAssembly.compile(bytes),
        },
        (module) => module,
        telemetry,
    );
}

/** The fetch owner's `telemetry` records download (to the last observed byte, before hashing) and compile-ready. */
async function fetchWasmWithDeadline<TResult>(
    url: string,
    stallTimeoutMs: number,
    build: IWasmBuild<TResult>,
    telemetry: WasmJobCollector | null,
) {
    const abortController = new AbortController();
    const watch: {
        settled: boolean;
        timer: ReturnType<typeof setTimeout> | null;
        reader: ReadableStreamDefaultReader<Uint8Array> | null;
    } = {
        settled: false,
        timer: null,
        reader: null,
    };
    let rejectStalled: (error: Error) => void = () => undefined;
    const stalled = new Promise<never>((_resolve, reject) => {
        rejectStalled = reject;
    });
    const disarm = () => {
        if (watch.timer !== null) {
            clearTimeout(watch.timer);
        }
        watch.timer = null;
    };
    const arm = () => {
        disarm();
        if (watch.settled) {
            return;
        }
        watch.timer = setTimeout(() => {
            const error = createWasmStallError(stallTimeoutMs);
            abortController.abort(error);
            rejectStalled(error);
        }, stallTimeoutMs);
    };

    arm();
    telemetry?.begin('downloadMs');
    telemetry?.begin('compileReadyMs');
    try {
        return await Promise.race([
            (async () => {
                const response = await fetch(url, { signal: abortController.signal });
                if (!response.ok) {
                    throw new Error(`WASM module request failed with status ${response.status}`);
                }
                // Preserve the original response URL for streaming compilation and the browser's code cache.
                const streaming = servesWasmContentType(response) ? build.streaming : undefined;
                const reader = (streaming ? response.clone() : response).body?.getReader() ?? null;
                watch.reader = reader;
                const bytes = (async () => {
                    if (!reader) {
                        const buffer = await response.arrayBuffer();
                        telemetry?.end('downloadMs');
                        disarm();
                        return buffer;
                    }
                    const chunks: Uint8Array[] = [];
                    for (let chunk = await reader.read(); !chunk.done; chunk = await reader.read()) {
                        chunks.push(chunk.value);
                        arm();
                    }
                    telemetry?.end('downloadMs');
                    disarm();
                    return joinWasmChunks(chunks);
                })();
                if (streaming) {
                    const digest = bytes.then(sha256Hex);
                    void digest.catch(() => undefined);
                    return { result: await streaming(response), digest };
                }
                const buffer = await bytes;
                const digest = sha256Hex(buffer);
                void digest.catch(() => undefined);
                return { result: await build.buffered(buffer), digest };
            })(),
            stalled,
        ]);
    } catch (error) {
        telemetry?.end('downloadMs');
        // Release the observing branch; a failed load leaves it unread. A
        // successful load lets it finish, as it is the module's digest.
        void watch.reader?.cancel().catch(() => undefined);
        throw error;
    } finally {
        telemetry?.end('compileReadyMs');
        watch.settled = true;
        disarm();
    }
}
