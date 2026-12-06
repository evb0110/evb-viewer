import {renameSync} from 'node:fs';
import {unlink} from 'node:fs/promises';
import {dirname} from 'node:path';
import {fileURLToPath} from 'node:url';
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
import type {IJobResourceVector} from '@electron/resources/jobBroker';
import {
    createDesktopWasmWorkerPool,
    DESKTOP_WASM_WORKER_MEMORY_FLOOR_BYTES,
    resolveDesktopWasmWorkerScript,
    runWasmJob,
    type IDesktopWasmExchange,
    type IDesktopWasmLane,
    type IDesktopWasmRunOptions,
    type IDesktopWasmTask,
} from '@electron/native-tools/desktopWasmWorkerPool';
import {cancelCommandGroupAndWait} from '@electron/native-tools/commandCancellationScope';
import {captureManagedScratchTerminationProofSink} from '@electron/utils/managedScratchTemp';
import type {IAppendExtentManifest} from '@node-runtime/pdfAppendExtents';
import type {WasmJob} from '@wasm-runtime/wasmJobTelemetry';

const __dirname = dirname(fileURLToPath(import.meta.url));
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

export interface IRunDesktopQpdfWasmOptions extends IDesktopWasmRunOptions {
    wasmPath?: string;
    allowedExitCodes?: readonly number[];
    cwd?: string;
    maxStdoutBytes?: number;
    maxStderrBytes?: number;
    rejectOnStdoutTruncation?: boolean;
    /** Optimize's final rewrite reads its single input in place from this append extent chain. */
    appendExtentInput?: IAppendExtentManifest;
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

interface IQpdfTask extends IDesktopWasmTask<IDesktopQpdfResult> {
    command: TQpdfCommand;
    options: IRunDesktopQpdfWasmOptions;
}

function openQpdfExchange(lane: IDesktopWasmLane, task: IQpdfTask): IDesktopWasmExchange<IDesktopQpdfResult> {
    recordEngineAdmission(lane.wasmPath);
    const outputPath = getDesktopQpdfOutputPath(task.command, task.options.cwd);
    const stagedOutputPath = outputPath === null ? undefined : createTempSiblingPath(outputPath);
    const cleanup = () => cleanupStagedOutput(stagedOutputPath);
    return {
        post: (id) =>
            lane.worker.postMessage({
                id,
                command: task.command,
                options: buildWorkerExecuteOptions(task.options, stagedOutputPath, stagedOutputPath !== undefined),
            }),
        rollback: cleanup,
        discard: cleanup,
        onReply(reply: IWorkerReply, dispatch) {
            const {job} = task;
            job.merge(reply.telemetry);
            const memory = readWasmLinearMemorySample(reply, 'qpdf');
            let retire = memory === null;
            if (memory !== null) {
                lane.memory.bytes = Math.max(DESKTOP_WASM_WORKER_MEMORY_FLOOR_BYTES, lane.memory.bytes, memory.peakLinearBytes);
                retire = task.accountMemory?.(lane, lane.memory.bytes) ?? false;
            }
            const data = reply.ok ? reply.data : undefined;
            if (data !== undefined) {
                dispatch.commit(retire, () => {
                    dispatch.assertCurrent();
                    if (outputPath !== null && stagedOutputPath) {
                        renameSync(stagedOutputPath, outputPath);
                    }
                    return data;
                });
                return;
            }
            job.markFailure(job.didTrap ? 'trap' : 'native-error');
            // A settled pilot runner cleans only the exclusive file it created.
            void dispatch.fail(decodeWorkerError(reply), retire, task.options.appendExtentInput === undefined);
        },
    };
}

const qpdfWorkerPool = createDesktopWasmWorkerPool<IQpdfTask, IDesktopQpdfResult>({
    kind: 'qpdf',
    label: 'qpdf',
    workerName: 'qpdf WASM worker',
    shutdownMessage: 'qpdf WASM worker pool shut down',
    order: 'fifo',
    resources: () => QPDF_WASM_RESOURCES,
    loadModule: (task) => loadQpdfWasmModule(task.wasmPath),
    workerData: (task, wasmModule) => ({kind: 'qpdf', wasmModule, mjsPath: resolveDesktopQpdfMjsPath(task.wasmPath)}),
    open: openQpdfExchange,
});

async function runInlineFallback(task: IQpdfTask): Promise<IDesktopQpdfResult> {
    const {job, options, wasmPath} = task;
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
            task.command,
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

function runQpdfJob(command: TQpdfCommand, options: IRunDesktopQpdfWasmOptions, job: WasmJob): Promise<IDesktopQpdfResult> {
    const wasmPath =
        options.wasmPath ??
        resolveDesktopQpdfWasmPath({
            currentDir: __dirname,
            isPackaged: __dirname.includes('app.asar'),
        });
    if (!wasmPath) {
        return Promise.reject(new PdfPageOpsNativeError('native-failure', 'evb-qpdf.wasm was not found'));
    }
    const task: IQpdfTask = {
        ...qpdfWorkerPool.createTaskLease(wasmPath, options, job),
        command: structuredClone(command),
        options: {
            ...options,
            ...(options.appendExtentInput === undefined ? {} : {appendExtentInput: structuredClone(options.appendExtentInput)}),
        },
    };
    const workerScript = resolveDesktopWasmWorkerScript();
    if (workerScript.exists) {
        return qpdfWorkerPool.run(task);
    }
    if (process.env.VITEST === 'true' && !__dirname.includes('app.asar')) {
        return qpdfWorkerPool.run(task, () => runInlineFallback(task));
    }
    return Promise.reject(new Error(`evb-qpdf.wasm worker is missing: ${workerScript.path}`));
}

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
    return runWasmJob('qpdf', (job) => runQpdfJob(command, {...options, ...(onTerminationProof ? {onTerminationProof} : {})}, job));
}

export function readDesktopQpdfEngineAdmission(): IDesktopQpdfEngineAdmission | null {
    return lastEngineAdmission === null ? null : {...lastEngineAdmission};
}

export function cancelDesktopQpdfWasmGroupAndWait(cancelGroup: string): Promise<boolean | null> {
    return cancelCommandGroupAndWait(cancelGroup);
}

export function shutdownQpdfWasmWorkers(): Promise<void> {
    return qpdfWorkerPool.shutdown();
}
