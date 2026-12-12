import {BrowserWasmIdentityError, type TObserveWasmIdentity} from '@app/platform/browser/wasmEngineIdentity';
import {getErrorMessage} from '@app/utils/error';
import {
    loadWasmWithDeadline,
    readWasmModuleDigest,
    resolveWasmUrl,
    wasmMemoryHighWaterBytes,
} from '@app/platform/browser/loadWasmWithDeadline';
import {
    createNativeWasmThreadedInstances,
    NativeWasmThreadStartError,
    type INativeWasmThreadsDescriptor,
} from '@app/platform/browser/nativeWasmThreadedTool';
import type {INativeErrorEnvelope} from '@contracts/nativeErrors';
import type {IWasmLinearMemorySample} from '@contracts/wasmLinearMemory';
import {
    callNativeWasmTool,
    callNativeWasmToolWithWriter,
    exceedsNativeWasmHighWater,
    isWasmRuntimeError,
    readNativeWasmTool,
    type ICallNativeWasmToolOptions,
    type INativeWasmCallLimits,
    type INativeWasmTool,
    type INativeWasmToolAbi,
    type TNativeWasmCallResult,
    type TNativeWasmRequestInput,
    type TNativeWasmRequestWriter,
} from '@wasm-runtime/nativeWasmTool';
import type {WasmJobCollector} from '@wasm-runtime/wasmJobTelemetry';

export {
    callNativeWasmTool,
    callNativeWasmToolWithWriter,
    callNativeWasmToolWithWriterAndConsumer,
    isWasmRuntimeError,
    NATIVE_WASM_ENGINE_FAULT,
    readNativeWasmTool,
    type ICallNativeWasmToolOptions,
    type INativeWasmTool,
    type TNativeWasmCallResult,
    type TNativeWasmOutputConsumer,
    type TNativeWasmRequestWriter,
} from '@wasm-runtime/nativeWasmTool';

/** Another request entry point of the same module: its own run export under the shared allocation and result slots. */
export interface INativeWasmToolEntry extends INativeWasmCallLimits {
    runExport: string;
}

export interface INativeWasmToolDescriptor extends INativeWasmToolAbi {
    /** Public path of the module, such as `/wasm/evb-scan-cleanup.wasm`. */
    path: string;
    /** Names the tool in failure messages. */
    label: string;
    maxRequestBytes: number;
    maxOutputBytes: number;
    /** Builds host imports; `getMemory` resolves to the instantiated tool's linear memory once loaded. */
    imports?: (getMemory: () => WebAssembly.Memory) => WebAssembly.Imports;
    /** Error code surfaced when a WebAssembly RuntimeError traps inside `run`. Defaults to `'panic'`. */
    trapErrorCode?: INativeErrorEnvelope['code'];
    /**
     * Runs the tool's threaded build instead of the module at `path`. Its
     * imports are the threads host's, not `imports`.
     */
    threads?: INativeWasmThreadsDescriptor;
    /** Further entry points `callLoaded` runs by name on the same instance. */
    entries?: Readonly<Record<string, INativeWasmToolEntry>>;
}

export interface ICallLoadedNativeWasmToolOptions extends ICallNativeWasmToolOptions {
    /** Runs this named entry of the descriptor instead of `runExport`. */
    entry?: string;
}

/** One request's view of a loader across its calls: the highest linear memory seen and its local telemetry. */
export interface INativeWasmRequestObserver {
    readonly telemetry: WasmJobCollector | null;
    peakLinearBytes: number;
}

function observeCapacity(observer: INativeWasmRequestObserver | undefined, tool: INativeWasmTool) {
    if (observer !== undefined) {
        observer.peakLinearBytes = Math.max(observer.peakLinearBytes, tool.memory.buffer.byteLength);
    }
}

function failure(code: INativeErrorEnvelope['code'], message: string): TNativeWasmCallResult {
    return {
        status: 'failed',
        error: {
            code,
            message,
        },
    };
}

/**
 * Loads a native WASM tool once per thread. A failed load is forgotten so the
 * next call loads again, `discard` drops an instance that trapped or faulted,
 * and a call that leaves its instance's memory past the high-water mark drops
 * it too. A descriptor with `threads` runs the threaded build: its module is
 * compiled once and kept, and each instance starts its own threads.
 */
export function createNativeWasmToolLoader(descriptor: INativeWasmToolDescriptor) {
    type TLoadedTool = INativeWasmTool & {digest: Promise<string> | undefined};
    let pending: Promise<TLoadedTool> | null = null;
    let loaded: TLoadedTool | null = null;
    const threaded = descriptor.threads === undefined ? null : createNativeWasmThreadedInstances(descriptor, descriptor.threads);
    /** Instances this loader bound; zero until the first. */
    let generation = 0;
    /** Each instance's entry runs, read when it is admitted. */
    const entryRuns = new WeakMap<INativeWasmTool, ReadonlyMap<string, INativeWasmTool['run']>>();

    async function instantiate(telemetry: WasmJobCollector | null): Promise<TLoadedTool> {
        if (typeof WebAssembly === 'undefined' || typeof fetch !== 'function') {
            throw new Error('This browser cannot run WebAssembly');
        }
        if (threaded !== null) {
            telemetry?.begin('compileReadyMs');
            try {
                const tool = await threaded.instantiate();
                generation += 1;
                return tool;
            } finally {
                telemetry?.end('compileReadyMs');
            }
        }
        let memory: WebAssembly.Memory | null = null;
        const instantiated = await loadWasmWithDeadline(
            resolveWasmUrl(descriptor.path),
            descriptor.imports?.(() => memory!) ?? {},
            undefined,
            telemetry,
        );
        const instance = 'instance' in instantiated ? instantiated.instance : instantiated;
        const tool = readNativeWasmTool(instance.exports, descriptor);
        if (!tool) {
            throw new Error(`The ${descriptor.label} does not match this version of the app`);
        }
        const runs = new Map<string, INativeWasmTool['run']>();
        for (const [name, entry] of Object.entries(descriptor.entries ?? {})) {
            const run = readNativeWasmTool(instance.exports, {...descriptor, runExport: entry.runExport})?.run;
            if (!run) {
                throw new Error(`The ${entry.label} does not match this version of the app`);
            }
            runs.set(name, run);
        }
        memory = tool.memory;
        generation += 1;
        const loadedTool = {...tool, digest: 'module' in instantiated ? readWasmModuleDigest(instantiated.module) : undefined};
        entryRuns.set(loadedTool, runs);
        return loadedTool;
    }

    /**
     * The request that starts a load records its download and compile; one
     * that waits on another's load records its own wait, and one that finds
     * the tool ready records zero.
     */
    function load(observer?: INativeWasmRequestObserver, observeIdentity?: TObserveWasmIdentity) {
        const telemetry = observer?.telemetry ?? null;
        if (pending === null) {
            pending = instantiate(telemetry);
        } else if (telemetry !== null && !telemetry.has('compileReadyMs') && !telemetry.isOpen('compileReadyMs')) {
            if (loaded === null) {
                telemetry.begin('compileReadyMs');
                const endWait = () => telemetry.end('compileReadyMs');
                void pending.then(endWait, endWait);
            } else {
                telemetry.setIfUnset('compileReadyMs', 0);
            }
        }
        const current = pending;
        // Registered before any caller awaits the load, so the instance is known as this thread's before its first call.
        current.then(
            (tool) => {
                if (pending === current) {
                    loaded = tool;
                } else {
                    tool.dispose?.();
                }
            },
            () => {
                if (pending === current) {
                    pending = null;
                }
            },
        );
        return observeIdentity
            ? current.then(async (tool) => {
                  await observeIdentity(tool.digest);
                  return tool;
              })
            : current;
    }

    /**
     * Drops the thread's cached instance. When `target` is given, only drops
     * if `target` is still this thread's current instance so a retired instance
     * finishing late leaves its replacement untouched.
     */
    function discard(target?: INativeWasmTool) {
        if (target !== undefined && loaded !== target) {
            return;
        }
        const tool = loaded;
        pending = null;
        loaded = null;
        tool?.dispose?.();
    }

    function releaseIfAboveHighWater(tool: INativeWasmTool) {
        if (loaded === tool && threaded === null && exceedsNativeWasmHighWater(tool.memory, wasmMemoryHighWaterBytes())) {
            discard(tool);
        }
    }

    /** Runs one request synchronously on an already-loaded `tool` instance; `observer` samples it before any discard. */
    function callLoaded(
        tool: INativeWasmTool,
        request: TNativeWasmRequestInput,
        options?: ICallLoadedNativeWasmToolOptions,
        observer?: INativeWasmRequestObserver,
    ): TNativeWasmCallResult {
        let target = tool;
        let limits: INativeWasmCallLimits = descriptor;
        if (options?.entry !== undefined) {
            const entry = descriptor.entries?.[options.entry];
            const run = entryRuns.get(tool)?.get(options.entry);
            if (!entry || !run) {
                return failure('invalid-request', `The ${descriptor.label} has no entry ${options.entry}`);
            }
            // The instance stays `tool`: a trap or high-water release below drops it whichever entry ran.
            target = {...tool, run};
            limits = entry;
        }
        observeCapacity(observer, tool);
        try {
            const result =
                request instanceof Uint8Array
                    ? callNativeWasmTool(target, limits, request, options)
                    : callNativeWasmToolWithWriter(target, limits, request.byteLength, request.writeInto, options);
            observeCapacity(observer, tool);
            // The call has ended; whoever still holds the instance finishes on it.
            // A threaded instance is kept past the high-water mark: its memory
            // is reserved in full when created, so a new one would only add a
            // reservation until the old is collected. It ends with its worker.
            if (result.status === 'failed' && result.error.code === 'panic') {
                discard(tool);
            } else if (!options?.skipHighWaterRelease) {
                releaseIfAboveHighWater(tool);
            }
            return result;
        } catch (error) {
            observeCapacity(observer, tool);
            if (isWasmRuntimeError(error)) {
                if (typeof WebAssembly.RuntimeError === 'function' && error instanceof WebAssembly.RuntimeError) {
                    observer?.telemetry?.recordTrap(error);
                }
                // A trap leaves the instance's allocator and result slots unknown.
                discard(tool);
                const trapCode = descriptor.trapErrorCode ?? 'panic';
                return failure(
                    trapCode,
                    trapCode === 'too-large'
                        ? `The ${limits.label} ran out of memory: ${getErrorMessage(error)}`
                        : `The ${limits.label} failed: ${getErrorMessage(error)}`,
                );
            }
            releaseIfAboveHighWater(tool);
            if (options?.rethrowNonTrapErrors) {
                throw error;
            }
            discard(tool);
            return failure('invalid-request', `The ${limits.label} failed: ${getErrorMessage(error)}`);
        }
    }

    /** Loads the tool if needed and runs one request through it. */
    async function call(
        request: TNativeWasmRequestInput,
        options?: ICallNativeWasmToolOptions,
        observer?: INativeWasmRequestObserver,
        observeIdentity?: TObserveWasmIdentity,
    ): Promise<TNativeWasmCallResult> {
        let tool: INativeWasmTool;
        try {
            tool = await load(observer, observeIdentity);
        } catch (error) {
            // The page decides what runs instead of a threaded build that cannot start.
            if (error instanceof NativeWasmThreadStartError || error instanceof BrowserWasmIdentityError) {
                throw error;
            }
            return failure(
                error instanceof Error && error.name === 'TimeoutError' ? 'timeout' : 'io',
                `The ${descriptor.label} could not be loaded: ${getErrorMessage(error)}`,
            );
        }
        let result = callLoaded(tool, request, options, observer);
        if (result.status === 'failed' && result.error.code === 'panic' && tool.readFault) {
            const reason = await tool.readFault();
            if (reason !== null) {
                result = failure('panic', `${result.error.message}: ${reason}`);
            }
        }
        return result;
    }

    /** Loads the tool if needed and writes one request directly into WASM linear memory. */
    function invokeWithWriter(
        byteLength: number,
        writeInto: TNativeWasmRequestWriter,
        options?: ICallNativeWasmToolOptions,
        observer?: INativeWasmRequestObserver,
        observeIdentity?: TObserveWasmIdentity,
    ): Promise<TNativeWasmCallResult> {
        return call({byteLength, writeInto}, options, observer, observeIdentity);
    }

    return {
        call,
        callLoaded,
        invokeWithWriter,
        discard,
        load,
        releaseIfAboveHighWater,
        /** Starts one request's observation; its peak starts at the held instance's capacity. */
        beginRequest(telemetry: WasmJobCollector | null = null): INativeWasmRequestObserver {
            return {telemetry, peakLinearBytes: loaded?.memory.buffer.byteLength ?? 0};
        },
        /** The request's memory sample; retained is what the loader still holds after it. */
        readMemorySample(observer: INativeWasmRequestObserver, scope: IWasmLinearMemorySample['scope']): IWasmLinearMemorySample {
            const retainedLinearBytes = loaded?.memory.buffer.byteLength ?? 0;
            return {
                peakLinearBytes: Math.max(observer.peakLinearBytes, retainedLinearBytes),
                retainedLinearBytes,
                generation,
                scope,
            };
        },
    };
}
