import { Worker } from 'node:worker_threads';
import { getErrorMessage } from '@contracts/getErrorMessage';
import { markUnprovenNativeTermination } from '@contracts/nativeErrors';
import {
    NATIVE_WASM_THREADS_INITIAL_MEMORY_PAGES,
    NATIVE_WASM_THREADS_MAXIMUM_MEMORY_PAGES,
    reportNativeWasmThreadFault,
} from '@contracts/nativeWasmThreadHost';
import { isRecord } from '@contracts/runtimeGuards';
import { loadVerifiedWasmModule } from '@node-runtime/verifiedWasmLoader';
import {
    DesktopEngineHostProtocolError,
    type IDesktopEngineGroupAdapter,
    type IDesktopEngineGroupLaneContext,
    type IDesktopEngineGroupLaneInstance,
} from '@electron/utils/desktopEngineHostProtocol';
import { SCAN_CLEANUP_ENGINE_MAX_THREADS } from '@electron/features/scan-cleanup/engine/scanCleanupEngineBudget';
import {
    ScanCleanupEngineError,
    type IScanCleanupEngineHostCallMessage,
    type IScanCleanupEngineLaneReadyDetails,
    type IScanCleanupEngineThreadsControllerWorkerData,
    type IScanCleanupEngineThreadSpawnDescriptor,
    type IScanCleanupEngineThreadWorkerData,
    type IScanCleanupEngineWorkerData,
    type TScanCleanupEngineHostReply,
    type TScanCleanupEngineThreadsControllerReply,
    type TScanCleanupEngineThreadWorkerReply,
    type TScanCleanupEngineVariant,
    type TScanCleanupEngineWorkerReply,
} from '@electron/features/scan-cleanup/engine/scanCleanupEngineProtocol';

export interface IScanCleanupEngineHostAdapterWorkerFactories {
    single?: ((workerPath: string, workerData: IScanCleanupEngineWorkerData) => Worker) | undefined;
    controller?: ((workerPath: string, workerData: IScanCleanupEngineThreadsControllerWorkerData) => Worker) | undefined;
    thread?: ((workerPath: string, workerData: IScanCleanupEngineThreadWorkerData) => Worker) | undefined;
}

export interface IScanCleanupEngineHostAdapterOptions {
    workerFactories?: IScanCleanupEngineHostAdapterWorkerFactories | undefined;
    loadWasmModule?: typeof loadVerifiedWasmModule | undefined;
}

interface IAdapterWorkerEntry {
    readonly worker: Worker;
    exited: boolean;
    terminationAttempt: Promise<{ proven: boolean; error?: unknown }> | null;
}

interface IValidatedThreadedStartConfig {
    readonly threads: number;
    readonly maximumMemoryPages: number | undefined;
}

const UNPROVEN_TERMINATION_DETAIL = 'Scan-cleanup engine worker termination could not be confirmed';

function validateThreadedStartConfig(
    context: IDesktopEngineGroupLaneContext,
    workerData: Record<string, unknown> | undefined,
): IValidatedThreadedStartConfig {
    if (!isRecord(workerData)) {
        throw new DesktopEngineHostProtocolError(
            context.family,
            'Threaded scan-cleanup lane requires workerData with a valid thread count',
            { lane: context.lane },
        );
    }
    const rawThreads = workerData.threads;
    if (
        typeof rawThreads !== 'number' ||
        !Number.isSafeInteger(rawThreads) ||
        rawThreads < 1 ||
        rawThreads > SCAN_CLEANUP_ENGINE_MAX_THREADS
    ) {
        throw new DesktopEngineHostProtocolError(
            context.family,
            `Threaded scan-cleanup lane thread count out of range: ${String(rawThreads)}`,
            { lane: context.lane },
        );
    }
    let maximumMemoryPages: number | undefined;
    if (workerData.maximumMemoryPages !== undefined) {
        const rawPages = workerData.maximumMemoryPages;
        if (
            typeof rawPages !== 'number' ||
            !Number.isSafeInteger(rawPages) ||
            rawPages < NATIVE_WASM_THREADS_INITIAL_MEMORY_PAGES ||
            rawPages > NATIVE_WASM_THREADS_MAXIMUM_MEMORY_PAGES
        ) {
            throw new DesktopEngineHostProtocolError(
                context.family,
                `Threaded scan-cleanup lane maximumMemoryPages out of range: ${String(rawPages)}`,
                { lane: context.lane },
            );
        }
        maximumMemoryPages = rawPages;
    }
    return { threads: rawThreads, maximumMemoryPages };
}

function validateSpawnThreadsDescriptors(spawns: unknown, expectedThreads: number): spawns is IScanCleanupEngineThreadSpawnDescriptor[] {
    if (!Array.isArray(spawns) || spawns.length !== expectedThreads) {
        return false;
    }
    const seenThreadIds = new Set<number>();
    for (const item of spawns) {
        if (!isRecord(item)) {
            return false;
        }
        const { threadId, startArg } = item;
        if (
            typeof threadId !== 'number' ||
            !Number.isSafeInteger(threadId) ||
            threadId <= 0 ||
            typeof startArg !== 'number' ||
            !Number.isSafeInteger(startArg)
        ) {
            return false;
        }
        if (seenThreadIds.has(threadId)) {
            return false;
        }
        seenThreadIds.add(threadId);
    }
    return true;
}

function isValidFaultPointer(memory: WebAssembly.Memory, faultPointer: unknown): faultPointer is number {
    return (
        typeof faultPointer === 'number' &&
        Number.isSafeInteger(faultPointer) &&
        faultPointer > 0 &&
        (faultPointer & 3) === 0 &&
        faultPointer + 4 <= memory.buffer.byteLength
    );
}

function isHostCallMessage(value: unknown): value is IScanCleanupEngineHostCallMessage {
    return (
        isRecord(value) &&
        value.type === 'call' &&
        typeof value.callId === 'number' &&
        Number.isSafeInteger(value.callId) &&
        isRecord(value.request)
    );
}

/**
 * Utility-process group adapter for Scan Cleanup (`scan-cleanup-serial` and
 * `scan-cleanup-threaded` lanes). Owns verified WASM compilation/caching inside
 * the utility process, the shared `WebAssembly.Memory` and fault cell, all N+1
 * inner worker threads, and all-members exit proof before emitting `exited`.
 * Never sends `WebAssembly.Module`, `WebAssembly.Memory`, `SharedArrayBuffer`,
 * or typed arrays back across the utility IPC seam.
 */
export function createScanCleanupEngineHostAdapter(options: IScanCleanupEngineHostAdapterOptions = {}): IDesktopEngineGroupAdapter {
    const loadWasmModule = options.loadWasmModule ?? loadVerifiedWasmModule;

    return {
        startLane(context: IDesktopEngineGroupLaneContext): IDesktopEngineGroupLaneInstance {
            const { start, callbacks } = context;
            if (start.kind !== 'scan-cleanup-serial' && start.kind !== 'scan-cleanup-threaded') {
                throw new DesktopEngineHostProtocolError(context.family, `Scan-cleanup adapter cannot start lane kind "${start.kind}"`, {
                    lane: context.lane,
                });
            }
            const variant: TScanCleanupEngineVariant = start.kind === 'scan-cleanup-threaded' ? 'threads' : 'single';
            const expectedRole = variant === 'threads' ? 'scan-cleanup-threads' : 'scan-cleanup';
            if (start.wasm === undefined || start.wasm.role !== expectedRole) {
                throw new DesktopEngineHostProtocolError(
                    context.family,
                    `Lane kind "${start.kind}" requires verified WASM role "${expectedRole}"`,
                    { lane: context.lane },
                );
            }
            const wasmDescriptor = start.wasm;
            const threadedConfig = variant === 'threads' ? validateThreadedStartConfig(context, start.workerData) : null;
            const threads = threadedConfig?.threads ?? 1;

            let ended = false;
            let exitedEmitted = false;
            let readyEmitted = false;
            let spawningActive = false;
            let faulted = false;
            let faultReason: string | null = null;
            let memory: WebAssembly.Memory | null = null;
            let faultPointer = 0;
            let activeCallId: number | null = null;
            let finalExitCode = 0;
            let controllerEntry: IAdapterWorkerEntry | null = null;
            const threadEntries: IAdapterWorkerEntry[] = [];
            const pendingRuns: IScanCleanupEngineHostCallMessage[] = [];
            const startupCleanups: Array<() => void> = [];
            const allExitedDeferred = Promise.withResolvers<void>();

            const notifyFaultCell = () => {
                if (memory === null || faultPointer === 0) {
                    return;
                }
                try {
                    reportNativeWasmThreadFault(memory, faultPointer);
                } catch {
                    // Best-effort fault-cell notification when shared memory is unavailable.
                }
            };

            const allEntries = (): IAdapterWorkerEntry[] => (controllerEntry ? [controllerEntry, ...threadEntries] : [...threadEntries]);

            const hasLiveWorkers = (): boolean => allEntries().some((entry) => !entry.exited);

            const runStartupCleanups = () => {
                for (const fn of startupCleanups.splice(0)) {
                    fn();
                }
            };

            const maybeEmitAllExited = () => {
                if (exitedEmitted || spawningActive || !ended || hasLiveWorkers()) {
                    return;
                }
                exitedEmitted = true;
                // Release the shared WebAssembly.Memory reference only after all N+1 threads have exited.
                memory = null;
                faultPointer = 0;
                allExitedDeferred.resolve();
                callbacks.emitExited(finalExitCode);
            };

            let teardownPromise: Promise<void> | null = null;
            let unprovenEmitted = false;

            const terminateEntry = (entry: IAdapterWorkerEntry): Promise<{ proven: boolean; error?: unknown }> => {
                if (entry.exited) {
                    return Promise.resolve({ proven: true });
                }
                if (entry.terminationAttempt !== null) {
                    return entry.terminationAttempt;
                }
                entry.terminationAttempt = new Promise<{ proven: boolean; error?: unknown }>((resolveAttempt) => {
                    let done = false;
                    const settle = (result: { proven: boolean; error?: unknown }) => {
                        if (done) {
                            return;
                        }
                        done = true;
                        entry.worker.off('exit', onExit);
                        resolveAttempt(result);
                    };
                    const onExit = () => settle({ proven: true });
                    entry.worker.once('exit', onExit);
                    if (entry.exited) {
                        settle({ proven: true });
                        return;
                    }
                    Promise.resolve()
                        .then(() => entry.worker.terminate())
                        .then(
                            () => {
                                if (entry.exited) {
                                    settle({ proven: true });
                                }
                            },
                            (error: unknown) => {
                                settle(entry.exited ? { proven: true } : { proven: false, error });
                            },
                        );
                });
                return entry.terminationAttempt;
            };

            const terminateAll = (exitCode: number): Promise<void> => {
                if (!ended) {
                    ended = true;
                    finalExitCode = exitCode;
                }
                pendingRuns.length = 0;
                runStartupCleanups();
                notifyFaultCell();
                const entries = allEntries();
                const attempts = entries.map((entry) => terminateEntry(entry));
                if (teardownPromise === null && attempts.length > 0) {
                    teardownPromise = Promise.all(attempts).then((results) => {
                        const failed = results.find((result) => !result.proven);
                        if (failed && !exitedEmitted && !unprovenEmitted && hasLiveWorkers()) {
                            unprovenEmitted = true;
                            const unproven = markUnprovenNativeTermination(
                                new ScanCleanupEngineError(
                                    'ENGINE_FAILED',
                                    `Scan-cleanup engine worker termination failed: ${getErrorMessage(failed.error)}`,
                                ),
                                UNPROVEN_TERMINATION_DETAIL,
                            );
                            callbacks.emitError(unproven);
                        }
                    });
                }
                maybeEmitAllExited();
                return allExitedDeferred.promise;
            };

            const failAndTerminate = (error: unknown, exitCode = 1) => {
                if (!exitedEmitted) {
                    callbacks.emitError(error);
                }
                void terminateAll(exitCode);
            };

            const registerWorkerEntry = (worker: Worker): IAdapterWorkerEntry => {
                const entry: IAdapterWorkerEntry = {
                    worker,
                    exited: false,
                    terminationAttempt: null,
                };
                worker.once('exit', () => {
                    entry.exited = true;
                    maybeEmitAllExited();
                });
                return entry;
            };

            const postCallToController = (message: IScanCleanupEngineHostCallMessage) => {
                if (ended || faulted || controllerEntry === null || controllerEntry.exited) {
                    callbacks.emitError(
                        new ScanCleanupEngineError('ENGINE_FAILED', faultReason ?? 'Scan-cleanup engine lane is no longer available'),
                        { requestId: message.callId },
                    );
                    return;
                }
                activeCallId = message.callId;
                try {
                    controllerEntry.worker.postMessage(message);
                } catch (error) {
                    activeCallId = null;
                    failAndTerminate(new ScanCleanupEngineError('ENGINE_FAILED', getErrorMessage(error)), 1);
                }
            };

            const attachPersistentControllerListeners = (controllerWorker: Worker) => {
                controllerWorker.on('message', (reply: TScanCleanupEngineWorkerReply) => {
                    if (exitedEmitted || !readyEmitted || !isRecord(reply)) {
                        return;
                    }
                    if (reply.type === 'progress') {
                        callbacks.emitReply(
                            {
                                type: 'progress',
                                callId: reply.callId,
                                stage: reply.stage,
                                completed: reply.completed,
                                total: reply.total,
                            } satisfies TScanCleanupEngineHostReply,
                            { requestId: reply.callId, progress: true },
                        );
                        return;
                    }
                    if (reply.type === 'call-result') {
                        if (activeCallId === reply.callId) {
                            activeCallId = null;
                        }
                        if (!reply.ok) {
                            const message =
                                (reply.faulted === true || faulted) && faultReason !== null
                                    ? `${reply.error}: ${faultReason}`
                                    : reply.error;
                            callbacks.emitReply(
                                {
                                    type: 'call-result',
                                    callId: reply.callId,
                                    ok: false,
                                    code: reply.code,
                                    error: message,
                                    ...(reply.nativeErrorCode === undefined ? {} : { nativeErrorCode: reply.nativeErrorCode }),
                                    ...(reply.faulted === true || faulted ? { faulted: true } : {}),
                                } satisfies TScanCleanupEngineHostReply,
                                { requestId: reply.callId },
                            );
                            return;
                        }
                        callbacks.emitReply(
                            {
                                type: 'call-result',
                                callId: reply.callId,
                                ok: true,
                                result: reply.result,
                            } satisfies TScanCleanupEngineHostReply,
                            { requestId: reply.callId },
                        );
                    }
                });

                controllerWorker.on('error', (error: unknown) => {
                    if (ended || !readyEmitted) {
                        return;
                    }
                    faulted = true;
                    faultReason ??= getErrorMessage(error);
                    notifyFaultCell();
                    failAndTerminate(new ScanCleanupEngineError('ENGINE_FAILED', getErrorMessage(error)), 1);
                });

                controllerWorker.on('exit', (code: number) => {
                    if (ended || !readyEmitted) {
                        return;
                    }
                    faulted = true;
                    faultReason ??=
                        variant === 'threads'
                            ? 'Scan-cleanup threaded controller worker exited unexpectedly'
                            : 'Scan-cleanup worker exited unexpectedly';
                    notifyFaultCell();
                    const exitCode = code !== 0 ? code : 1;
                    failAndTerminate(
                        new ScanCleanupEngineError('ENGINE_FAILED', `Scan-cleanup engine worker exited unexpectedly (${code})`),
                        exitCode,
                    );
                });
            };

            const attachPersistentThreadListeners = (threadWorker: Worker, threadId: number) => {
                const recordThreadFault = (reason: string, exitCode = 1) => {
                    faulted = true;
                    faultReason ??= reason;
                    notifyFaultCell();
                    if (readyEmitted && !ended && !exitedEmitted) {
                        callbacks.emitReply({ type: 'faulted', reason: faultReason } satisfies TScanCleanupEngineHostReply);
                        if (activeCallId === null) {
                            void terminateAll(exitCode);
                        }
                    }
                };

                threadWorker.on('message', (threadReply: TScanCleanupEngineThreadWorkerReply) => {
                    if (!isRecord(threadReply)) {
                        return;
                    }
                    if (threadReply.type === 'fault') {
                        recordThreadFault(threadReply.message);
                    }
                });

                threadWorker.on('error', (error: unknown) => {
                    if (!ended) {
                        recordThreadFault(getErrorMessage(error));
                    }
                });

                threadWorker.on('exit', (code: number) => {
                    if (!ended) {
                        recordThreadFault(`Scan-cleanup thread worker ${threadId} exited unexpectedly (${code})`, code !== 0 ? code : 1);
                    }
                });
            };

            const markReady = (details: IScanCleanupEngineLaneReadyDetails) => {
                if (ended || readyEmitted) {
                    return;
                }
                readyEmitted = true;
                runStartupCleanups();
                callbacks.emitReady({ ...details });
                for (const queued of pendingRuns.splice(0)) {
                    if (ended || faulted) {
                        break;
                    }
                    postCallToController(queued);
                }
            };

            const startSerialWorker = (loaded: { module: WebAssembly.Module; sha256: string }) => {
                const workerPath = context.resolveWorkerPath('scan-cleanup-engine');
                const workerData: IScanCleanupEngineWorkerData = {
                    module: loaded.module,
                    moduleSha256: loaded.sha256,
                };
                let worker: Worker;
                try {
                    worker = options.workerFactories?.single
                        ? options.workerFactories.single(workerPath, workerData)
                        : new Worker(workerPath, {
                              workerData,
                              ...(start.resourceLimits !== undefined ? { resourceLimits: start.resourceLimits } : {}),
                          });
                } catch (error) {
                    failAndTerminate(new ScanCleanupEngineError('ENGINE_UNAVAILABLE', getErrorMessage(error)), 1);
                    return;
                }

                controllerEntry = registerWorkerEntry(worker);
                if (ended) {
                    terminateEntry(controllerEntry);
                    maybeEmitAllExited();
                    return;
                }
                attachPersistentControllerListeners(worker);

                const onStartupMessage = (reply: TScanCleanupEngineWorkerReply) => {
                    if (ended || readyEmitted || !isRecord(reply)) {
                        return;
                    }
                    if (reply.type === 'ready') {
                        if (reply.moduleSha256 !== loaded.sha256) {
                            failAndTerminate(
                                new ScanCleanupEngineError(
                                    'ENGINE_UNAVAILABLE',
                                    'Scan-cleanup WASM module digest mismatch between main and worker',
                                ),
                                1,
                            );
                            return;
                        }
                        markReady({
                            variant: 'single',
                            moduleSha256: loaded.sha256,
                            linearMemoryBytes: reply.linearMemoryBytes,
                            threads: 1,
                        });
                        return;
                    }
                    if (reply.type === 'result' && reply.ok === false) {
                        failAndTerminate(new ScanCleanupEngineError('ENGINE_UNAVAILABLE', reply.error), 1);
                    }
                };
                const onStartupError = (error: unknown) => {
                    if (!readyEmitted) {
                        failAndTerminate(new ScanCleanupEngineError('ENGINE_UNAVAILABLE', getErrorMessage(error)), 1);
                    }
                };
                const onStartupExit = (code: number) => {
                    if (!readyEmitted && !ended) {
                        failAndTerminate(
                            new ScanCleanupEngineError('ENGINE_UNAVAILABLE', `Scan-cleanup engine worker exited during startup (${code})`),
                            code !== 0 ? code : 1,
                        );
                    }
                };

                worker.on('message', onStartupMessage);
                worker.on('error', onStartupError);
                worker.on('exit', onStartupExit);
                startupCleanups.push(() => {
                    worker.off('message', onStartupMessage);
                    worker.off('error', onStartupError);
                    worker.off('exit', onStartupExit);
                });
            };

            const startThreadedWorkers = (loaded: { module: WebAssembly.Module; sha256: string }) => {
                const controllerWorkerPath = context.resolveWorkerPath('scan-cleanup-engine-threads-controller');
                const threadWorkerPath = context.resolveWorkerPath('scan-cleanup-engine-thread');
                const controllerWorkerData: IScanCleanupEngineThreadsControllerWorkerData = {
                    module: loaded.module,
                    moduleSha256: loaded.sha256,
                    threads,
                    ...(threadedConfig?.maximumMemoryPages === undefined ? {} : { maximumMemoryPages: threadedConfig.maximumMemoryPages }),
                };

                let controllerWorker: Worker;
                try {
                    controllerWorker = options.workerFactories?.controller
                        ? options.workerFactories.controller(controllerWorkerPath, controllerWorkerData)
                        : new Worker(controllerWorkerPath, {
                              workerData: controllerWorkerData,
                              ...(start.resourceLimits !== undefined ? { resourceLimits: start.resourceLimits } : {}),
                          });
                } catch (error) {
                    failAndTerminate(new ScanCleanupEngineError('ENGINE_UNAVAILABLE', getErrorMessage(error)), 1);
                    return;
                }

                controllerEntry = registerWorkerEntry(controllerWorker);
                if (ended) {
                    terminateEntry(controllerEntry);
                    maybeEmitAllExited();
                    return;
                }
                attachPersistentControllerListeners(controllerWorker);

                let spawnsInitiated = false;
                let startedCount = 0;

                const onControllerStartupMessage = (reply: TScanCleanupEngineThreadsControllerReply) => {
                    if (ended || readyEmitted || !isRecord(reply)) {
                        return;
                    }
                    if (reply.type === 'ready') {
                        if (reply.moduleSha256 !== loaded.sha256) {
                            failAndTerminate(
                                new ScanCleanupEngineError(
                                    'ENGINE_UNAVAILABLE',
                                    'Scan-cleanup threaded WASM module digest mismatch between main and controller',
                                ),
                                1,
                            );
                        }
                        return;
                    }
                    if (reply.type === 'result' && reply.ok === false) {
                        failAndTerminate(new ScanCleanupEngineError('ENGINE_UNAVAILABLE', reply.error), 1);
                        return;
                    }
                    if (reply.type !== 'spawn-threads' || spawnsInitiated) {
                        return;
                    }
                    spawnsInitiated = true;

                    if (reply.moduleSha256 !== loaded.sha256) {
                        failAndTerminate(
                            new ScanCleanupEngineError(
                                'ENGINE_UNAVAILABLE',
                                'Scan-cleanup threaded WASM module digest mismatch between main and controller',
                            ),
                            1,
                        );
                        return;
                    }
                    if (
                        !(reply.module instanceof WebAssembly.Module) ||
                        !(reply.memory instanceof WebAssembly.Memory) ||
                        !(reply.memory.buffer instanceof SharedArrayBuffer) ||
                        !isValidFaultPointer(reply.memory, reply.faultPointer) ||
                        !validateSpawnThreadsDescriptors(reply.spawns, threads)
                    ) {
                        failAndTerminate(
                            new ScanCleanupEngineError(
                                'ENGINE_UNAVAILABLE',
                                'Threaded scan-cleanup controller returned invalid thread spawn payload',
                            ),
                            1,
                        );
                        return;
                    }

                    memory = reply.memory;
                    faultPointer = reply.faultPointer;
                    const linearMemoryBytes = reply.linearMemoryBytes;

                    spawningActive = true;
                    try {
                        for (const spawn of reply.spawns) {
                            if (ended) {
                                return;
                            }
                            const threadWorkerData: IScanCleanupEngineThreadWorkerData = {
                                module: reply.module,
                                memory: reply.memory,
                                threadId: spawn.threadId,
                                startArg: spawn.startArg,
                                faultPointer: reply.faultPointer,
                            };
                            let threadWorker: Worker;
                            try {
                                threadWorker = options.workerFactories?.thread
                                    ? options.workerFactories.thread(threadWorkerPath, threadWorkerData)
                                    : new Worker(threadWorkerPath, {
                                          workerData: threadWorkerData,
                                          ...(start.resourceLimits !== undefined ? { resourceLimits: start.resourceLimits } : {}),
                                      });
                            } catch (error) {
                                failAndTerminate(
                                    new ScanCleanupEngineError(
                                        'ENGINE_UNAVAILABLE',
                                        `Failed to spawn scan-cleanup thread worker ${spawn.threadId}: ${getErrorMessage(error)}`,
                                    ),
                                    1,
                                );
                                return;
                            }

                            const threadEntry = registerWorkerEntry(threadWorker);
                            threadEntries.push(threadEntry);
                            attachPersistentThreadListeners(threadWorker, spawn.threadId);

                            let threadStarted = false;
                            const onThreadStartupMessage = (threadReply: TScanCleanupEngineThreadWorkerReply) => {
                                if (ended || readyEmitted || !isRecord(threadReply)) {
                                    return;
                                }
                                if (!threadStarted && threadReply.type === 'started' && threadReply.threadId === spawn.threadId) {
                                    threadStarted = true;
                                    startedCount += 1;
                                    if (startedCount === threads) {
                                        markReady({
                                            variant: 'threads',
                                            moduleSha256: loaded.sha256,
                                            linearMemoryBytes,
                                            threads,
                                        });
                                    }
                                    return;
                                }
                                if (threadReply.type === 'failed') {
                                    failAndTerminate(
                                        new ScanCleanupEngineError(
                                            'ENGINE_UNAVAILABLE',
                                            `Scan-cleanup thread worker ${spawn.threadId} failed to start: ${threadReply.message}`,
                                        ),
                                        1,
                                    );
                                    return;
                                }
                                if (threadReply.type === 'result' && threadReply.ok === false) {
                                    failAndTerminate(new ScanCleanupEngineError('ENGINE_UNAVAILABLE', threadReply.error), 1);
                                    return;
                                }
                                if (threadReply.type === 'fault') {
                                    failAndTerminate(
                                        new ScanCleanupEngineError(
                                            'ENGINE_UNAVAILABLE',
                                            `Scan-cleanup thread worker ${spawn.threadId} trapped during startup: ${threadReply.message}`,
                                        ),
                                        1,
                                    );
                                }
                            };
                            const onThreadStartupError = (error: unknown) => {
                                if (!readyEmitted && !ended) {
                                    failAndTerminate(
                                        new ScanCleanupEngineError(
                                            'ENGINE_UNAVAILABLE',
                                            `Scan-cleanup thread worker ${spawn.threadId} error during startup: ${getErrorMessage(error)}`,
                                        ),
                                        1,
                                    );
                                }
                            };
                            const onThreadStartupExit = (code: number) => {
                                if (!readyEmitted && !ended) {
                                    failAndTerminate(
                                        new ScanCleanupEngineError(
                                            'ENGINE_UNAVAILABLE',
                                            `Scan-cleanup thread worker ${spawn.threadId} exited during startup (${code})`,
                                        ),
                                        code !== 0 ? code : 1,
                                    );
                                }
                            };

                            threadWorker.on('message', onThreadStartupMessage);
                            threadWorker.on('error', onThreadStartupError);
                            threadWorker.on('exit', onThreadStartupExit);
                            startupCleanups.push(() => {
                                threadWorker.off('message', onThreadStartupMessage);
                                threadWorker.off('error', onThreadStartupError);
                                threadWorker.off('exit', onThreadStartupExit);
                            });
                        }
                    } finally {
                        spawningActive = false;
                        if (ended) {
                            for (const entry of allEntries()) {
                                terminateEntry(entry);
                            }
                            maybeEmitAllExited();
                        }
                    }
                };

                const onControllerStartupError = (error: unknown) => {
                    if (!readyEmitted) {
                        failAndTerminate(new ScanCleanupEngineError('ENGINE_UNAVAILABLE', getErrorMessage(error)), 1);
                    }
                };
                const onControllerStartupExit = (code: number) => {
                    if (!readyEmitted && !ended) {
                        failAndTerminate(
                            new ScanCleanupEngineError(
                                'ENGINE_UNAVAILABLE',
                                `Scan-cleanup threads controller exited during startup (${code})`,
                            ),
                            code !== 0 ? code : 1,
                        );
                    }
                };

                controllerWorker.on('message', onControllerStartupMessage);
                controllerWorker.on('error', onControllerStartupError);
                controllerWorker.on('exit', onControllerStartupExit);
                startupCleanups.push(() => {
                    controllerWorker.off('message', onControllerStartupMessage);
                    controllerWorker.off('error', onControllerStartupError);
                    controllerWorker.off('exit', onControllerStartupExit);
                });
            };

            // Defer startup I/O until after startLane returns so desktopEngineHost attaches the controller first.
            queueMicrotask(() => {
                if (ended) {
                    maybeEmitAllExited();
                    return;
                }
                void loadWasmModule({
                    role: wasmDescriptor.role,
                    filePath: wasmDescriptor.filePath,
                    expectedSha256: wasmDescriptor.expectedSha256,
                    expectedFileIdentity: wasmDescriptor.expectedFileIdentity,
                    cache: wasmDescriptor.cache ?? true,
                }).then(
                    (loaded) => {
                        if (ended) {
                            maybeEmitAllExited();
                            return;
                        }
                        if (variant === 'threads') {
                            startThreadedWorkers(loaded);
                        } else {
                            startSerialWorker(loaded);
                        }
                    },
                    (error: unknown) => {
                        if (ended) {
                            maybeEmitAllExited();
                            return;
                        }
                        failAndTerminate(error, 1);
                    },
                );
            });

            return {
                run(message, runOptions) {
                    if (ended) {
                        return;
                    }
                    if (!isHostCallMessage(message)) {
                        callbacks.emitError(
                            new DesktopEngineHostProtocolError(context.family, 'Invalid scan-cleanup engine call message', {
                                lane: context.lane,
                            }),
                            { requestId: runOptions?.requestId },
                        );
                        return;
                    }
                    if (!readyEmitted) {
                        pendingRuns.push(message);
                        return;
                    }
                    postCallToController(message);
                },
                cancel() {
                    void terminateAll(1);
                },
                terminate() {
                    return terminateAll(0);
                },
            };
        },
    };
}

export const scanCleanupEngineHostAdapter: IDesktopEngineGroupAdapter = createScanCleanupEngineHostAdapter();
