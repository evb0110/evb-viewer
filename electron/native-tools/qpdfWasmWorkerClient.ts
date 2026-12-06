import {existsSync, renameSync} from 'node:fs';
import {unlink} from 'node:fs/promises';
import {dirname, join} from 'node:path';
import {fileURLToPath} from 'node:url';
import {Worker} from 'node:worker_threads';
import {WORKER_BUNDLES_BY_ID} from '@electron-worker-bundles/electronWorkerBundles.js';
import {isAbortError} from '@contracts/isAbortError';
import {NATIVE_ERROR_CODES, type TNativeErrorCode} from '@contracts/nativeErrors';
import {readWasmLinearMemorySample, type IWasmLinearMemorySample} from '@contracts/wasmLinearMemory';
import type {TQpdfCommand} from '@pdf-core/qpdfCommands';
import {createTempSiblingPath, PdfPageOpsNativeError} from '@node-runtime/pdfPageOpsWasmRunner';
import {
    executeDesktopQpdfCommand,
    getDesktopQpdfOutputPath,
    loadQpdfModuleFactory,
    loadQpdfWasmModule,
    resolveDesktopQpdfMjsPath,
    resolveDesktopQpdfWasmPath,
    type IDesktopQpdfResult,
    type IExecuteDesktopQpdfOptions,
} from '@node-runtime/qpdfWasmRunner';
import {
    getActiveJobBrokerLease,
    getConfiguredMainJobBroker,
    mergeTerminationProofSinks,
    type IJobBrokerParkedMemory,
    type IJobBrokerRunContext,
    type JobBroker,
    type IJobResourceVector,
    type TTerminationProofSink,
} from '@electron/resources/jobBroker';
import {
    DesktopWasmLaneMemory,
    DESKTOP_WASM_WORKER_MEMORY_FLOOR_BYTES,
    resolveDesktopWasmLaneBroker,
} from '@electron/native-tools/desktopWasmLaneMemory';
import {createAbortError} from '@electron/utils/abort';
import {
    cancelCommandGroup,
    cancelCommandGroupAndWait,
    isCommandCancelGroupCanceled,
    registerCommandCancelBatchHook,
    registerCommandCancelHandler,
    trackCommandExitProof,
} from '@electron/native-tools/commandCancellationScope';
import {attachUnprovenTerminationMarker, markUnprovenNativeTermination} from '@electron/utils/nativeTerminationProof';
import {captureManagedScratchTerminationProofSink} from '@electron/utils/managedScratchTemp';
import type {IAppendExtentManifest} from '@node-runtime/pdfAppendExtents';
import {resolveUnpackedWorkerPath} from '@electron/utils/workerTask';
import {WasmJob} from '@wasm-runtime/wasmJobTelemetry';

const __dirname = dirname(fileURLToPath(import.meta.url));
const MAX_WARM_WORKERS = 2;
const WORKER_IDLE_TTL_MS = 30_000;
const DEFAULT_QPDF_TIMEOUT_MS = 15 * 60 * 1_000;
const QPDF_WASM_RESOURCES: Readonly<IJobResourceVector> = {
    cpuTokens: 1,
    estimatedResidentBytes: 128 * 1024 * 1024,
    nativeProcesses: 0,
    ioWeight: 1,
};

/** The engine a desktop qpdf command last ran on, as admitted. Read by the local replay receipt only. */
export interface IDesktopQpdfEngineAdmission {
    mode: 'desktop-node-wasm';
    /** CPU tokens the job broker admits a qpdf job with; the engine runs one thread per token. */
    threads: number;
    wasmPath: string;
}

let lastEngineAdmission: IDesktopQpdfEngineAdmission | null = null;

function recordEngineAdmission(wasmPath: string) {
    lastEngineAdmission = {
        mode: 'desktop-node-wasm',
        threads: QPDF_WASM_RESOURCES.cpuTokens,
        wasmPath,
    };
}

interface IWorkerReply extends Partial<IWasmLinearMemorySample> {
    id: number;
    ok: boolean;
    data?: IDesktopQpdfResult;
    error?: string;
    nativeErrorCode?: TNativeErrorCode;
    exitCode?: number;
    telemetry?: unknown;
}

interface IWarmQpdfWorker {
    wasmPath: string;
    worker: Worker;
    busy: boolean;
    closed: boolean;
    exited: boolean;
    memory: DesktopWasmLaneMemory;
    idleTimer: NodeJS.Timeout | null;
    terminationPromise: Promise<boolean> | null;
}

export interface IRunDesktopQpdfWasmOptions {
    wasmPath?: string;
    allowedExitCodes?: readonly number[];
    cwd?: string;
    signal?: AbortSignal;
    timeoutMs?: number;
    cancelGroup?: string;
    commandLabel?: string;
    maxStdoutBytes?: number;
    maxStderrBytes?: number;
    rejectOnStdoutTruncation?: boolean;
    brokerRun?: IJobBrokerRunContext;
    onTerminationProof?: TTerminationProofSink;
    /** Optimize's final rewrite reads its single input in place from this append extent chain. */
    appendExtentInput?: IAppendExtentManifest;
}

interface IQueuedQpdfTask {
    wasmPath: string;
    laneBroker?: JobBroker | null;
    lane?: IWarmQpdfWorker;
    brokerRun?: IJobBrokerRunContext | undefined;
    accountMemory?: (entry: IWarmQpdfWorker, bytes: number) => boolean;
    command: TQpdfCommand;
    options: IRunDesktopQpdfWasmOptions;
    deadlineMs: number | null;
    effectiveTimeoutMs: number;
    deadlineTimer: NodeJS.Timeout | null;
    timedOut: boolean;
    cancelActive: ((reason: unknown) => Promise<boolean>) | null;
    resolve: (value: IDesktopQpdfResult) => void;
    reject: (reason: unknown) => void;
    onAbort?: () => void;
    onCancelGroup?: () => Promise<boolean>;
    job: WasmJob;
}

function getAbortReason(signal: AbortSignal) {
    return signal.reason instanceof Error
        ? signal.reason
        : createAbortError(typeof signal.reason === 'string' ? signal.reason : 'The operation was aborted');
}

function decodeWorkerError(reply: IWorkerReply) {
    const message = typeof reply.error === 'string' && reply.error.length > 0 ? reply.error : 'evb-qpdf.wasm worker failed';
    if (typeof reply.nativeErrorCode === 'string' && (NATIVE_ERROR_CODES as readonly string[]).includes(reply.nativeErrorCode)) {
        return new PdfPageOpsNativeError(reply.nativeErrorCode, message);
    }
    const error = new Error(message) as Error & {
        exitCode?: number;
        code?: number;
    };
    if (typeof reply.exitCode === 'number') {
        error.exitCode = reply.exitCode;
        error.code = reply.exitCode;
    }
    return error;
}

async function cleanupStagedOutput(stagedOutputPath: string | undefined) {
    if (!stagedOutputPath) {
        return;
    }
    try {
        await unlink(stagedOutputPath);
    } catch {
        // Staging file may not have been created or already renamed.
    }
}

function buildWorkerExecuteOptions(
    options: IRunDesktopQpdfWasmOptions,
    stagedOutputPath: string | undefined,
    deferPublish: boolean,
): IExecuteDesktopQpdfOptions {
    return {
        ...(options.allowedExitCodes === undefined ? {} : {allowedExitCodes: [...options.allowedExitCodes]}),
        ...(options.commandLabel === undefined ? {} : {commandLabel: options.commandLabel}),
        ...(options.cwd === undefined ? {} : {cwd: options.cwd}),
        ...(deferPublish ? {deferPublish: true} : {}),
        ...(options.maxStdoutBytes === undefined ? {} : {maxStdoutBytes: options.maxStdoutBytes}),
        ...(options.maxStderrBytes === undefined ? {} : {maxStderrBytes: options.maxStderrBytes}),
        ...(options.rejectOnStdoutTruncation === undefined ? {} : {rejectOnStdoutTruncation: options.rejectOnStdoutTruncation}),
        ...(stagedOutputPath === undefined ? {} : {stagedOutputPath}),
        ...(options.appendExtentInput === undefined ? {} : {appendExtentInput: options.appendExtentInput}),
    };
}

function createQpdfWorkerPool() {
    const workers = new Set<IWarmQpdfWorker>();
    const unregisterReclaimers = new Map<JobBroker, () => void>();

    function ownWorkerMemory(broker: JobBroker) {
        if (!unregisterReclaimers.has(broker)) {
            unregisterReclaimers.set(
                broker,
                broker.registerMemoryReclaimer(() => {
                    const oldest = [...workers].find(
                        (entry) => entry.memory.broker === broker && !entry.busy && entry.memory.token?.pinned === false,
                    );
                    if (oldest !== undefined) {
                        void destroyWorker(oldest);
                    }
                }),
            );
        }
    }

    let startingWorkers = 0;
    let shuttingDown = false;
    let suspendPumpDepth = 0;
    const activeAdmissionCancels = new Set<(reason: unknown) => Promise<boolean>>();
    const activeStartupCancels = new Set<(reason: unknown) => Promise<boolean>>();
    const activeDispatchCancels = new Set<(reason: unknown) => Promise<boolean>>();
    const pendingCleanupPromises = new Set<Promise<unknown>>();
    const queue: IQueuedQpdfTask[] = [];
    const cancelRegistrations = new Map<() => Promise<boolean>, () => void>();
    let nextRequestId = 0;
    // One group cancellation runs all its handlers before anything queued behind them starts.
    registerCommandCancelBatchHook({
        begin: () => {
            suspendPumpDepth += 1;
        },
        end: () => {
            suspendPumpDepth -= 1;
            if (suspendPumpDepth === 0) {
                pumpQueue();
            }
        },
    });

    function trackPendingCleanup<T>(promise: Promise<T>): Promise<T> {
        pendingCleanupPromises.add(promise);
        void promise.finally(() => {
            pendingCleanupPromises.delete(promise);
        });
        return promise;
    }

    function clearTaskDeadline(task: IQueuedQpdfTask) {
        if (task.deadlineTimer !== null) {
            clearTimeout(task.deadlineTimer);
            task.deadlineTimer = null;
        }
    }

    function isTaskExpired(task: IQueuedQpdfTask): boolean {
        return task.timedOut || (task.deadlineMs !== null && Date.now() >= task.deadlineMs);
    }

    function createTaskTimeoutError(task: Pick<IQueuedQpdfTask, 'options' | 'effectiveTimeoutMs'>) {
        return new Error(`${task.options.commandLabel ?? 'qpdf'} timed out after ${task.effectiveTimeoutMs}ms`);
    }

    function trackPendingGroupProof(cancelGroup: string | undefined, proof: Promise<boolean>) {
        trackCommandExitProof(cancelGroup, proof);
    }

    function registerCancel(cancelGroup: string | undefined, handler: () => Promise<boolean>) {
        if (!cancelGroup) {
            return;
        }
        cancelRegistrations.get(handler)?.();
        cancelRegistrations.set(
            handler,
            registerCommandCancelHandler(cancelGroup, () => handler()),
        );
    }

    function unregisterCancel(_cancelGroup: string | undefined, handler: () => Promise<boolean>) {
        cancelRegistrations.get(handler)?.();
        cancelRegistrations.delete(handler);
    }

    function resolveWorkerScriptPath() {
        const fileName = WORKER_BUNDLES_BY_ID['pdf-page-ops'].fileName;
        const primary = resolveUnpackedWorkerPath(__dirname, fileName);
        if (existsSync(primary) || __dirname.includes('app.asar')) {
            return primary;
        }
        const devBundle = join(process.cwd(), 'dist-electron', fileName);
        return existsSync(devBundle) ? devBundle : primary;
    }

    function clearIdleTimer(entry: IWarmQpdfWorker) {
        if (entry.idleTimer !== null) {
            clearTimeout(entry.idleTimer);
            entry.idleTimer = null;
        }
    }

    function destroyWorker(entry: IWarmQpdfWorker): Promise<boolean> {
        if (entry.closed) {
            return entry.terminationPromise ?? Promise.resolve(true);
        }
        entry.closed = true;
        clearIdleTimer(entry);
        workers.delete(entry);
        const termination = trackPendingCleanup(
            entry.worker.terminate().then(
                () => {
                    entry.memory.release();
                    return true;
                },
                () => false,
            ),
        );
        entry.terminationPromise = termination;
        return termination;
    }

    function scheduleIdleEviction(entry: IWarmQpdfWorker) {
        clearIdleTimer(entry);
        if (entry.closed || entry.busy) {
            return;
        }
        entry.worker.unref();
        entry.idleTimer = setTimeout(() => {
            if (!entry.busy) {
                void destroyWorker(entry);
            }
        }, WORKER_IDLE_TTL_MS);
        entry.idleTimer.unref();
    }

    function pumpQueue() {
        if (shuttingDown || suspendPumpDepth > 0) {
            return;
        }
        while (!shuttingDown && suspendPumpDepth === 0 && queue.length > 0) {
            const next = queue[0]!;
            const broker = resolveDesktopWasmLaneBroker(next.options.brokerRun);
            const idleSamePath = [...workers].find(
                (entry) => entry.memory.broker === broker && !entry.busy && !entry.closed && entry.wasmPath === next.wasmPath,
            );
            const idleAny = idleSamePath ?? [...workers].find((entry) => !entry.busy && !entry.closed);
            const activeSlots = workers.size + startingWorkers;
            if (!idleSamePath && activeSlots >= MAX_WARM_WORKERS) {
                if (idleAny) {
                    void destroyWorker(idleAny);
                } else {
                    return;
                }
            }
            queue.shift();
            next.cancelActive = null;
            if (next.onAbort) {
                next.options.signal?.removeEventListener('abort', next.onAbort);
            }
            if (next.onCancelGroup) {
                unregisterCancel(next.options.cancelGroup, next.onCancelGroup);
            }
            if (next.timedOut) {
                continue;
            }
            if (isTaskExpired(next)) {
                next.timedOut = true;
                clearTaskDeadline(next);
                next.reject(createTaskTimeoutError(next));
                continue;
            }
            if (next.options.signal?.aborted) {
                clearTaskDeadline(next);
                next.reject(getAbortReason(next.options.signal));
                continue;
            }
            if (idleSamePath) {
                launch(next, idleSamePath);
                continue;
            }
            launch(next);
        }
    }

    function launch(task: IQueuedQpdfTask, warm?: IWarmQpdfWorker) {
        if (warm === undefined) {
            startingWorkers += 1;
        } else {
            task.lane = warm;
            warm.busy = true;
            clearIdleTimer(warm);
        }
        const options = task.options;
        const {resolve, reject} = task;
        let started = false;
        const broker = resolveDesktopWasmLaneBroker(options.brokerRun);
        const pending = runWithBrokerAdmission(
            options,
            task.effectiveTimeoutMs,
            task.deadlineMs,
            task.job,
            (proof, context) => {
                if (isTaskExpired(task)) {
                    task.timedOut = true;
                    throw createTaskTimeoutError(task);
                }
                task.laneBroker = context?.broker ?? null;
                if (proof !== undefined) {
                    task.options.onTerminationProof = proof;
                }
                let retiring: Promise<boolean> | undefined;
                if (context !== undefined) {
                    ownWorkerMemory(context.broker);
                    const enclosed = context === options.brokerRun;
                    const budget = Math.min(QPDF_WASM_RESOURCES.estimatedResidentBytes, context.lease.resources.estimatedResidentBytes);
                    // A covered owner can take an idle lane directly, even
                    // when its previous parent still holds its own reservation.
                    if (
                        enclosed &&
                        warm !== undefined &&
                        !warm.closed &&
                        !warm.exited &&
                        warm.memory.attach(context, budget, warm.memory.bytes)
                    ) {
                        retiring = destroyWorker(warm);
                        proof?.(retiring);
                        trackPendingGroupProof(task.options.cancelGroup, retiring);
                    }
                    task.accountMemory = (entry, bytes) => entry.memory.stage(context, budget, enclosed, bytes);
                }
                return new Promise<IDesktopQpdfResult>((complete, fail) => {
                    task.resolve = complete;
                    task.reject = fail;
                    started = true;
                    if (warm !== undefined && !warm.closed && !warm.exited) {
                        dispatchToWorker(warm, task);
                        return;
                    }
                    if (warm !== undefined) {
                        workers.delete(warm);
                        warm.closed = true;
                        // The token was released on exit. Use this admission
                        // for a cold replacement within the same deadline.
                        startingWorkers += 1;
                    }
                    void startWorkerAndDispatch(task, retiring);
                });
            },
            warm?.memory.token,
        );
        const releaseLane = () => {
            clearTaskDeadline(task);
            if (!started && warm === undefined) {
                startingWorkers -= 1;
            }
            const entry = task.lane;
            if (entry !== undefined && !entry.closed && !entry.exited) {
                entry.busy = false;
                // Reclaim the worker that has been idle longest first.
                workers.delete(entry);
                workers.add(entry);
                scheduleIdleEviction(entry);
                broker?.recheck();
            }
            pumpQueue();
        };
        void pending.then(
            (value) => {
                releaseLane();
                resolve(value);
            },
            (error: unknown) => {
                releaseLane();
                reject(error);
            },
        );
    }

    async function startWorkerAndDispatch(task: IQueuedQpdfTask, retiring?: Promise<boolean>) {
        const {job} = task;
        job.end('queueMs');
        const workerPath = resolveWorkerScriptPath();
        let entry: IWarmQpdfWorker | null = null;
        let slotReleased = false;
        let startupSettled = false;

        const releaseStartupSlot = () => {
            if (!slotReleased) {
                slotReleased = true;
                startingWorkers = Math.max(0, startingWorkers - 1);
            }
        };

        const cleanupStartupCancel = () => {
            activeStartupCancels.delete(cancelDuringStartup);
            if (task.cancelActive === cancelDuringStartup) {
                task.cancelActive = null;
            }
            task.options.signal?.removeEventListener('abort', onStartupAbort);
            unregisterCancel(task.options.cancelGroup, onStartupCancelGroup);
        };

        const cancelDuringStartup = (reason: unknown): Promise<boolean> => {
            if (startupSettled) {
                return Promise.resolve(true);
            }
            startupSettled = true;
            clearTaskDeadline(task);
            cleanupStartupCancel();
            releaseStartupSlot();
            const proof = retiring ?? Promise.resolve(true);
            task.options.onTerminationProof?.(proof);
            task.reject(reason);
            pumpQueue();
            return proof;
        };

        const onStartupAbort = () => {
            void cancelDuringStartup(getAbortReason(task.options.signal!));
        };

        const onStartupCancelGroup = () => cancelDuringStartup(createAbortError('Operation canceled'));

        task.cancelActive = cancelDuringStartup;
        activeStartupCancels.add(cancelDuringStartup);
        registerCancel(task.options.cancelGroup, onStartupCancelGroup);
        if (isTaskExpired(task) || shuttingDown) {
            const expired = isTaskExpired(task);
            if (expired) {
                task.timedOut = true;
            }
            void cancelDuringStartup(expired ? createTaskTimeoutError(task) : new Error('qpdf WASM worker pool shut down'));
            return;
        }
        if (task.options.signal) {
            if (task.options.signal.aborted) {
                onStartupAbort();
                return;
            }
            task.options.signal.addEventListener('abort', onStartupAbort, {once: true});
        }

        try {
            if (retiring !== undefined) {
                if (!(await retiring)) {
                    throw markUnprovenNativeTermination(
                        new Error('Warm qpdf worker termination could not be confirmed'),
                        'WASM worker termination could not be confirmed',
                    );
                }
                if (startupSettled) {
                    return;
                }
            }
            job.begin('compileReadyMs');
            const wasmModule = await loadQpdfWasmModule(task.wasmPath);
            job.end('compileReadyMs');
            if (startupSettled || shuttingDown || isTaskExpired(task)) {
                if (!startupSettled) {
                    const expired = isTaskExpired(task);
                    if (expired) {
                        task.timedOut = true;
                    }
                    void cancelDuringStartup(expired ? createTaskTimeoutError(task) : new Error('qpdf WASM worker pool shut down'));
                }
                return;
            }
            if (task.options.signal?.aborted) {
                onStartupAbort();
                return;
            }
            const worker = new Worker(workerPath, {
                workerData: {
                    kind: 'qpdf',
                    wasmModule,
                    mjsPath: resolveDesktopQpdfMjsPath(task.wasmPath),
                },
            });
            // Keep a worker-lifetime error listener so late errors emitted while
            // terminating after cleanup() never become uncaught host exceptions.
            worker.on('error', () => undefined);
            entry = {
                wasmPath: task.wasmPath,
                worker,
                busy: true,
                closed: false,
                exited: false,
                idleTimer: null,
                terminationPromise: null,
                memory: new DesktopWasmLaneMemory(task.laneBroker ?? null),
            };
            task.lane = entry;
            const lane = entry;
            worker.once('exit', () => {
                lane.exited = true;
                lane.memory.release();
                if (!lane.busy && !lane.closed) {
                    lane.closed = true;
                    clearIdleTimer(lane);
                    workers.delete(lane);
                    pumpQueue();
                }
            });
            startupSettled = true;
            cleanupStartupCancel();
            workers.add(entry);
            releaseStartupSlot();
            dispatchToWorker(entry, task);
        } catch (error) {
            if (startupSettled) {
                if (entry) {
                    void destroyWorker(entry);
                }
                return;
            }
            startupSettled = true;
            job.markFailure('startup-error');
            clearTaskDeadline(task);
            cleanupStartupCancel();
            releaseStartupSlot();
            if (entry) {
                void destroyWorker(entry);
            }
            task.reject(error);
            pumpQueue();
        }
    }

    function dispatchToWorker(entry: IWarmQpdfWorker, task: IQueuedQpdfTask) {
        entry.busy = true;
        entry.worker.ref();
        clearIdleTimer(entry);
        const {job} = task;
        job.end('queueMs');
        job.setIfUnset('compileReadyMs', 0);
        recordEngineAdmission(entry.wasmPath);
        const requestId = ++nextRequestId;
        const outputPath = getDesktopQpdfOutputPath(task.command, task.options.cwd);
        const stagedOutputPath = outputPath === null ? undefined : createTempSiblingPath(outputPath);
        let settled = false;
        let terminationProofPromise: Promise<boolean> | null = null;

        const cleanup = () => {
            clearTaskDeadline(task);
            activeDispatchCancels.delete(cancelDispatched);
            if (task.cancelActive === cancelDispatched) {
                task.cancelActive = null;
            }
            entry.worker.off('message', onMessage);
            entry.worker.off('error', onError);
            entry.worker.off('exit', onExit);
            task.options.signal?.removeEventListener('abort', onAbort);
            unregisterCancel(task.options.cancelGroup, onCancelGroup);
        };

        const finishSuccess = (data: IDesktopQpdfResult, retire: boolean) => {
            if (settled) {
                return;
            }
            if (task.options.signal?.aborted) {
                void finishError(getAbortReason(task.options.signal), false);
                return;
            }
            if (isTaskExpired(task)) {
                task.timedOut = true;
                void finishError(createTaskTimeoutError(task), false);
                return;
            }
            if (shuttingDown) {
                void finishError(new Error('qpdf WASM worker pool shut down'), true);
                return;
            }
            if (retire) {
                // The reply has settled the command. Only the retirement proof
                // can fail it now, while cancellation can still block publication.
                entry.worker.off('message', onMessage);
                entry.worker.off('error', onError);
                entry.worker.off('exit', onExit);
                const proof = destroyWorker(entry);
                job.releaseAfter(proof);
                task.options.onTerminationProof?.(proof);
                trackPendingGroupProof(task.options.cancelGroup, proof);
                void proof.then((terminated) => {
                    if (terminated) {
                        finishSuccess(data, false);
                    } else {
                        const error = new Error('qpdf WASM worker retirement termination could not be confirmed');
                        markUnprovenNativeTermination(error, error.message);
                        void finishError(error, true);
                    }
                });
                return;
            }
            if (outputPath !== null && stagedOutputPath) {
                try {
                    renameSync(stagedOutputPath, outputPath);
                } catch (error) {
                    void finishError(error, false);
                    return;
                }
            }
            settled = true;
            job.begin('releaseMs');
            cleanup();
            job.end('releaseMs');
            task.resolve(data);
        };

        const finishError = (error: unknown, terminateWorker: boolean, cleanupStage = true): Promise<boolean> => {
            if (settled) {
                return terminationProofPromise ?? Promise.resolve(true);
            }
            settled = true;
            cleanup();
            if (terminateWorker) {
                const exitProof = destroyWorker(entry);
                job.releaseAfter(exitProof);
                const proof = trackPendingCleanup(
                    exitProof.then(async (terminated) => {
                        if (terminated && cleanupStage) {
                            await cleanupStagedOutput(stagedOutputPath);
                        }
                        return terminated;
                    }),
                );
                terminationProofPromise = proof;
                trackPendingGroupProof(task.options.cancelGroup, proof);
                task.options.onTerminationProof?.(proof);
                // Without proof of exit the worker may still hold the stage and its inputs: the marker keeps scratch quarantined.
                void proof.then(
                    (terminated) => {
                        task.reject(
                            terminated
                                ? error
                                : attachUnprovenTerminationMarker(error, 'qpdf WASM worker termination could not be confirmed'),
                        );
                        pumpQueue();
                    },
                    (proofError: unknown) => {
                        task.reject(
                            attachUnprovenTerminationMarker(
                                error,
                                `qpdf WASM worker termination check failed: ${proofError instanceof Error ? proofError.message : String(proofError)}`,
                            ),
                        );
                        pumpQueue();
                    },
                );
                return proof;
            }
            const proof = cleanupStage
                ? trackPendingCleanup(cleanupStagedOutput(stagedOutputPath).then(() => true))
                : Promise.resolve(true);
            terminationProofPromise = proof;
            job.begin('releaseMs');
            job.end('releaseMs');
            void proof.finally(() => {
                task.reject(error);
                pumpQueue();
            });
            return proof;
        };

        const cancelDispatched = (reason: unknown) => finishError(reason, true);

        const onMessage = (reply: IWorkerReply) => {
            if (entry.closed || !reply || typeof reply !== 'object' || reply.id !== requestId) {
                return;
            }
            job.merge(reply.telemetry);
            const memory = readWasmLinearMemorySample(reply, 'qpdf');
            let retire = memory === null;
            if (memory !== null) {
                entry.memory.bytes = Math.max(DESKTOP_WASM_WORKER_MEMORY_FLOOR_BYTES, entry.memory.bytes, memory.peakLinearBytes);
                retire = task.accountMemory?.(entry, entry.memory.bytes) ?? false;
            }
            if (reply.ok && reply.data) {
                finishSuccess(reply.data, retire);
            } else {
                job.markFailure(job.didTrap ? 'trap' : 'native-error');
                // A settled pilot runner cleans only the exclusive file it created.
                void finishError(decodeWorkerError(reply), retire, task.options.appendExtentInput === undefined);
            }
        };

        const onError = (error: Error) => {
            job.markFailure('worker-exit');
            void finishError(error, true);
        };

        const onExit = (code: number) => {
            job.markFailure('worker-exit');
            void finishError(new Error(`evb-qpdf.wasm worker exited unexpectedly with code ${code}`), true);
        };

        const onAbort = () => {
            void finishError(getAbortReason(task.options.signal!), true);
        };

        const onCancelGroup = () => finishError(createAbortError('Operation canceled'), true);

        task.cancelActive = cancelDispatched;
        activeDispatchCancels.add(cancelDispatched);
        entry.worker.on('message', onMessage);
        entry.worker.on('error', onError);
        entry.worker.on('exit', onExit);
        registerCancel(task.options.cancelGroup, onCancelGroup);
        if (isTaskExpired(task) || shuttingDown) {
            const expired = isTaskExpired(task);
            if (expired) {
                task.timedOut = true;
            }
            void finishError(expired ? createTaskTimeoutError(task) : new Error('qpdf WASM worker pool shut down'), true);
            return;
        }
        if (task.options.signal) {
            if (task.options.signal.aborted) {
                onAbort();
                return;
            }
            task.options.signal.addEventListener('abort', onAbort, {once: true});
        }

        try {
            entry.worker.postMessage({
                id: requestId,
                command: task.command,
                options: buildWorkerExecuteOptions(task.options, stagedOutputPath, stagedOutputPath !== undefined),
            });
        } catch (error) {
            void finishError(error, true);
        }
    }

    async function runInlineFallback(
        wasmPath: string,
        command: TQpdfCommand,
        options: IRunDesktopQpdfWasmOptions,
        job: WasmJob,
    ): Promise<IDesktopQpdfResult> {
        options.signal?.throwIfAborted();
        job.end('queueMs');
        job.begin('compileReadyMs');
        const [wasmModule, factory] = await Promise.all([
            loadQpdfWasmModule(wasmPath),
            loadQpdfModuleFactory(resolveDesktopQpdfMjsPath(wasmPath)),
        ]);
        job.end('compileReadyMs');
        options.signal?.throwIfAborted();
        recordEngineAdmission(wasmPath);
        job.begin('executeMs');
        let result: IDesktopQpdfResult;
        try {
            result = await executeDesktopQpdfCommand(
                wasmModule,
                factory,
                command,
                buildWorkerExecuteOptions(options, undefined, false),
                undefined,
                job,
            );
        } catch (error) {
            if (!isAbortError(error)) {
                job.markFailure(job.didTrap ? 'trap' : 'native-error');
            }
            throw error;
        } finally {
            job.end('executeMs');
        }
        options.signal?.throwIfAborted();
        return result;
    }

    async function runWithBrokerAdmission(
        options: IRunDesktopQpdfWasmOptions,
        effectiveTimeoutMs: number,
        deadlineMs: number | null,
        job: WasmJob,
        execute: (
            effectiveTerminationProof: TTerminationProofSink | undefined,
            context?: IJobBrokerRunContext,
        ) => Promise<IDesktopQpdfResult>,
        resumeParked?: IJobBrokerParkedMemory,
    ): Promise<IDesktopQpdfResult> {
        const configuredBroker = getConfiguredMainJobBroker();
        const heldLease = getActiveJobBrokerLease(options.brokerRun, configuredBroker ?? undefined);
        const callerTerminationProof =
            heldLease === undefined
                ? options.onTerminationProof
                : mergeTerminationProofSinks(options.brokerRun?.onTerminationProof, options.onTerminationProof);
        if (heldLease !== undefined || configuredBroker === null) {
            return execute(callerTerminationProof, heldLease === undefined ? undefined : options.brokerRun);
        }
        if (shuttingDown) {
            throw new Error('qpdf WASM worker pool shut down');
        }
        if (options.signal?.aborted) {
            throw getAbortReason(options.signal);
        }
        const admissionController = new AbortController();
        let admitted = false;
        let admissionSettled = false;
        let admissionTimer: NodeJS.Timeout | null = null;
        const onExternalAbort = () => {
            if (!admissionSettled) {
                admissionController.abort(getAbortReason(options.signal!));
            }
        };
        const cleanupAdmission = () => {
            if (admissionTimer !== null) {
                clearTimeout(admissionTimer);
                admissionTimer = null;
            }
            activeAdmissionCancels.delete(cancelDuringAdmission);
            options.signal?.removeEventListener('abort', onExternalAbort);
            unregisterCancel(options.cancelGroup, onCancelGroup);
        };
        const cancelDuringAdmission = (reason: unknown): Promise<boolean> => {
            if (admissionSettled) {
                return Promise.resolve(true);
            }
            admissionSettled = true;
            cleanupAdmission();
            admissionController.abort(reason);
            const proof = Promise.resolve(true);
            callerTerminationProof?.(proof);
            return proof;
        };
        const onCancelGroup = () => cancelDuringAdmission(createAbortError('Operation canceled'));
        activeAdmissionCancels.add(cancelDuringAdmission);
        registerCancel(options.cancelGroup, onCancelGroup);
        options.signal?.addEventListener('abort', onExternalAbort, {once: true});
        if (deadlineMs !== null) {
            const waitMs = Math.max(0, deadlineMs - Date.now());
            admissionTimer = setTimeout(() => {
                job.markFailure('timeout');
                void cancelDuringAdmission(new Error(`${options.commandLabel ?? 'qpdf'} timed out after ${effectiveTimeoutMs}ms`));
            }, waitMs);
            admissionTimer.unref();
        }
        try {
            return await configuredBroker.run(
                {
                    ownerId: `qpdf:${options.cancelGroup ?? options.commandLabel ?? 'wasm'}`,
                    kind: 'qpdf',
                    priority: 'user',
                    admissionClass: 'leaf',
                    resources: QPDF_WASM_RESOURCES,
                    signal: admissionController.signal,
                    ...(resumeParked === undefined ? {} : {resumeParked}),
                },
                (context) => {
                    admitted = true;
                    admissionSettled = true;
                    cleanupAdmission();
                    return execute(mergeTerminationProofSinks(context.onTerminationProof, callerTerminationProof), context);
                },
            );
        } catch (error) {
            if (!admitted) {
                admissionSettled = true;
                cleanupAdmission();
                if (options.signal?.aborted) {
                    throw getAbortReason(options.signal);
                }
                if (admissionController.signal.aborted) {
                    throw admissionController.signal.reason instanceof Error
                        ? admissionController.signal.reason
                        : createAbortError('Operation canceled');
                }
            }
            throw error;
        }
    }

    function run(command: TQpdfCommand, options: IRunDesktopQpdfWasmOptions = {}): Promise<IDesktopQpdfResult> {
        const job = new WasmJob('qpdf', 'desktop');
        job.begin('queueMs');
        const pending = runJob(command, options, job);
        void pending.then(
            () => job.finish('ok'),
            (error: unknown) => job.finish(job.failureOutcome(isAbortError(error) ? 'canceled' : 'startup-error')),
        );
        return pending;
    }

    function runJob(command: TQpdfCommand, options: IRunDesktopQpdfWasmOptions, job: WasmJob): Promise<IDesktopQpdfResult> {
        if (shuttingDown) {
            return Promise.reject(new Error('qpdf WASM worker pool shut down'));
        }
        if (options.signal?.aborted) {
            return Promise.reject(getAbortReason(options.signal));
        }
        if (isCommandCancelGroupCanceled(options.cancelGroup)) {
            return Promise.reject(createAbortError('Operation canceled'));
        }
        const commandSnapshot = structuredClone(command);
        const wasmPath =
            options.wasmPath ??
            resolveDesktopQpdfWasmPath({
                currentDir: __dirname,
                isPackaged: __dirname.includes('app.asar'),
            });
        if (!wasmPath) {
            return Promise.reject(new PdfPageOpsNativeError('native-failure', 'evb-qpdf.wasm was not found'));
        }
        const workerPath = resolveWorkerScriptPath();
        const effectiveTimeoutMs = options.timeoutMs === undefined ? DEFAULT_QPDF_TIMEOUT_MS : options.timeoutMs;
        const deadlineMs = effectiveTimeoutMs > 0 ? Date.now() + effectiveTimeoutMs : null;
        if (shuttingDown) {
            return Promise.reject(new Error('qpdf WASM worker pool shut down'));
        }
        if (options.signal?.aborted) {
            return Promise.reject(getAbortReason(options.signal));
        }
        if (deadlineMs !== null && Date.now() >= deadlineMs) {
            job.markFailure('timeout');
            return Promise.reject(new Error(`${options.commandLabel ?? 'qpdf'} timed out after ${effectiveTimeoutMs}ms`));
        }
        if (!existsSync(workerPath)) {
            if (process.env.VITEST === 'true' && !__dirname.includes('app.asar')) {
                return runWithBrokerAdmission(options, effectiveTimeoutMs, deadlineMs, job, (proof) =>
                    runInlineFallback(
                        wasmPath,
                        commandSnapshot,
                        {...options, ...(proof === undefined ? {} : {onTerminationProof: proof})},
                        job,
                    ),
                );
            }
            return Promise.reject(new Error(`evb-qpdf.wasm worker is missing: ${workerPath}`));
        }
        return new Promise<IDesktopQpdfResult>((resolve, rejectJob) => {
            const reject = (reason: unknown) => {
                if (task.timedOut) {
                    job.markFailure('timeout');
                }
                rejectJob(reason);
            };
            const task: IQueuedQpdfTask = {
                wasmPath,
                command: commandSnapshot,
                options: {
                    ...options,
                    ...(options.appendExtentInput === undefined ? {} : {appendExtentInput: structuredClone(options.appendExtentInput)}),
                },
                deadlineMs,
                effectiveTimeoutMs,
                deadlineTimer: null,
                timedOut: false,
                cancelActive: null,
                resolve,
                reject,
                job,
            };
            const removeFromQueue = (reason: unknown): Promise<boolean> => {
                const index = queue.indexOf(task);
                if (index >= 0) {
                    queue.splice(index, 1);
                    clearTaskDeadline(task);
                    task.cancelActive = null;
                    if (task.onAbort) {
                        task.options.signal?.removeEventListener('abort', task.onAbort);
                    }
                    if (task.onCancelGroup) {
                        unregisterCancel(task.options.cancelGroup, task.onCancelGroup);
                    }
                    const proof = Promise.resolve(true);
                    task.options.onTerminationProof?.(proof);
                    reject(reason);
                    return proof;
                }
                return Promise.resolve(true);
            };
            task.cancelActive = removeFromQueue;
            if (deadlineMs !== null) {
                const remainingMs = Math.max(1, deadlineMs - Date.now());
                task.deadlineTimer = setTimeout(() => {
                    task.timedOut = true;
                    task.deadlineTimer = null;
                    const timeoutError = new Error(`${options.commandLabel ?? 'qpdf'} timed out after ${effectiveTimeoutMs}ms`);
                    void task.cancelActive?.(timeoutError);
                }, remainingMs);
                task.deadlineTimer.unref();
            }
            if (options.signal) {
                task.onAbort = () => {
                    void removeFromQueue(getAbortReason(options.signal!));
                };
                options.signal.addEventListener('abort', task.onAbort, {once: true});
            }
            if (options.cancelGroup) {
                task.onCancelGroup = () => removeFromQueue(createAbortError('Operation canceled'));
                registerCancel(options.cancelGroup, task.onCancelGroup);
            }
            queue.push(task);
            pumpQueue();
        });
    }

    async function shutdown(): Promise<void> {
        shuttingDown = true;
        for (const unregister of unregisterReclaimers.values()) {
            unregister();
        }
        unregisterReclaimers.clear();
        const shutdownError = new Error('qpdf WASM worker pool shut down');
        const cleanupPromises: Array<Promise<unknown>> = [];
        // Drain admission waiters and queued tasks before canceling in-flight work
        // so nothing waiting can be promoted during shutdown.
        for (const cancelAdmission of [...activeAdmissionCancels]) {
            cleanupPromises.push(cancelAdmission(shutdownError));
        }
        for (const task of queue.splice(0)) {
            clearTaskDeadline(task);
            task.cancelActive = null;
            if (task.onAbort) {
                task.options.signal?.removeEventListener('abort', task.onAbort);
            }
            if (task.onCancelGroup) {
                unregisterCancel(task.options.cancelGroup, task.onCancelGroup);
            }
            const proof = Promise.resolve(true);
            task.options.onTerminationProof?.(proof);
            task.reject(shutdownError);
        }
        for (const cancelStartup of [...activeStartupCancels]) {
            cleanupPromises.push(cancelStartup(shutdownError));
        }
        for (const cancelDispatched of [...activeDispatchCancels]) {
            cleanupPromises.push(cancelDispatched(shutdownError));
        }
        for (const entry of [...workers]) {
            cleanupPromises.push(destroyWorker(entry));
        }
        while (cleanupPromises.length > 0 || pendingCleanupPromises.size > 0) {
            const batch = [...cleanupPromises.splice(0), ...pendingCleanupPromises];
            await Promise.allSettled(batch);
        }
        shuttingDown = false;
    }

    return {
        run,
        shutdown,
    };
}

const qpdfWorkerPool = createQpdfWorkerPool();

export function resolveDesktopQpdfPath() {
    const wasmPath = resolveDesktopQpdfWasmPath({
        currentDir: __dirname,
        isPackaged: __dirname.includes('app.asar'),
    });
    if (!wasmPath) {
        throw new PdfPageOpsNativeError('native-failure', 'evb-qpdf.wasm was not found');
    }
    return wasmPath;
}

/**
 * Single desktop entry point for executing named qpdf commands through the
 * pooled worker-backed `evb-qpdf.wasm` runner with virtual paths only.
 */
export function runDesktopQpdfWasm(command: TQpdfCommand, options: IRunDesktopQpdfWasmOptions = {}) {
    const onTerminationProof = options.onTerminationProof ?? captureManagedScratchTerminationProofSink();
    return qpdfWorkerPool.run(command, {...options, ...(onTerminationProof ? {onTerminationProof} : {})});
}

export function readDesktopQpdfEngineAdmission(): IDesktopQpdfEngineAdmission | null {
    return lastEngineAdmission === null ? null : {...lastEngineAdmission};
}

export function cancelDesktopQpdfWasmGroup(cancelGroup: string) {
    return cancelCommandGroup(cancelGroup);
}

export function cancelDesktopQpdfWasmGroupAndWait(cancelGroup: string): Promise<boolean | null> {
    return cancelCommandGroupAndWait(cancelGroup);
}

export function shutdownQpdfWasmWorkers(): Promise<void> {
    return qpdfWorkerPool.shutdown();
}
