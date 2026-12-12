import { randomUUID } from 'node:crypto';
import * as fs from 'node:fs';
import { open, unlink } from 'node:fs/promises';
import { dirname, join } from 'node:path';
import { fileURLToPath } from 'node:url';
import { NATIVE_ERROR_CODES, type TNativeErrorCode } from '@contracts/nativeErrors';
import { readWasmLinearMemorySample, type IWasmLinearMemorySample } from '@contracts/wasmLinearMemory';
import type { TQpdfCommand } from '@pdf-core/qpdfCommands';
import { createTempSiblingPath, PdfPageOpsNativeError } from '@node-runtime/pdfPageOpsHost';
import {
    getDesktopQpdfOutputPath,
    resolveDesktopQpdfMjsPath,
    resolveDesktopQpdfWasmPath,
    type IDesktopQpdfResult,
    type IExecuteDesktopQpdfOptions,
} from '@node-runtime/qpdfWasmRunner';
import type { IJobResourceVector } from '@electron/resources/jobBroker';
import {
    createDesktopWasmWorkerPool,
    DESKTOP_WASM_WORKER_MEMORY_FLOOR_BYTES,
    runWasmJob,
    type IDesktopWasmExchange,
    type IDesktopWasmLane,
    type IDesktopWasmRunOptions,
    type IDesktopWasmTask,
} from '@electron/native-tools/desktopWasmWorkerPool';
import { cancelCommandGroupAndWait } from '@electron/native-tools/commandCancellationScope';
import { getAppTempDir } from '@electron/utils/appTempDir';
import { captureManagedScratchTerminationProofSink } from '@electron/utils/managedScratchTemp';
import type { IAppendExtentManifest } from '@node-runtime/pdfAppendExtents';
import type { WasmJob } from '@wasm-runtime/wasmJobTelemetry';

const __dirname = dirname(fileURLToPath(import.meta.url));
const DEFAULT_MAX_STDOUT_BYTES = 16 * 1024 * 1024;
const DEFAULT_MAX_STDERR_BYTES = 1 * 1024 * 1024;
function readFsConstants(): typeof fs.constants {
    const constants = (fs as { constants?: typeof fs.constants }).constants;
    if (!constants) {
        throw new Error('node:fs constants are unavailable');
    }
    return constants;
}

function getNoFollowFlag(constants: typeof fs.constants): number {
    return typeof constants.O_NOFOLLOW === 'number' ? constants.O_NOFOLLOW : 0;
}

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

interface IQpdfStagedStreamReply extends IDesktopQpdfResult {
    stdoutFilePath?: string;
    stdoutByteLength?: number;
    stderrFilePath?: string;
    stderrByteLength?: number;
}

interface IWorkerReply extends Partial<IWasmLinearMemorySample> {
    id: number;
    ok: boolean;
    data?: IQpdfStagedStreamReply;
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

async function unlinkQuietly(filePath: string | undefined) {
    if (!filePath) {
        return;
    }
    try {
        await unlink(filePath);
    } catch {
        // Staging file may not have been created or already renamed/removed.
    }
}

async function readBoundedStagedStream(
    reportedPath: unknown,
    reportedLength: unknown,
    expectedPath: string,
    maxBytes: number,
    streamLabel: 'stdout' | 'stderr',
): Promise<string> {
    if (
        reportedPath !== expectedPath ||
        typeof reportedLength !== 'number' ||
        !Number.isSafeInteger(reportedLength) ||
        reportedLength < 0 ||
        reportedLength > maxBytes
    ) {
        throw new PdfPageOpsNativeError('native-failure', `evb-qpdf.wasm returned an out-of-bounds staged ${streamLabel} receipt`);
    }
    const fsConstants = readFsConstants();
    const handle = await open(expectedPath, fsConstants.O_RDONLY | getNoFollowFlag(fsConstants));
    try {
        const st = await handle.stat();
        if (!st.isFile() || st.size !== reportedLength || st.size > maxBytes) {
            throw new PdfPageOpsNativeError('io', `Staged qpdf ${streamLabel} file size did not match worker receipt`);
        }
        const buffer = Buffer.allocUnsafe(st.size);
        let offset = 0;
        while (offset < buffer.byteLength) {
            const { bytesRead } = await handle.read(buffer, offset, buffer.byteLength - offset, offset);
            if (bytesRead <= 0) {
                throw new PdfPageOpsNativeError('io', `Short read while reading staged qpdf ${streamLabel}`);
            }
            offset += bytesRead;
        }
        return buffer.toString('utf8');
    } finally {
        await handle.close();
    }
}

function buildWorkerExecuteOptions(
    options: IRunDesktopQpdfWasmOptions,
    stagedOutputPath: string | undefined,
    deferPublish: boolean,
): IExecuteDesktopQpdfOptions {
    return {
        ...(options.allowedExitCodes === undefined ? {} : { allowedExitCodes: [...options.allowedExitCodes] }),
        ...(options.commandLabel === undefined ? {} : { commandLabel: options.commandLabel }),
        ...(options.cwd === undefined ? {} : { cwd: options.cwd }),
        ...(deferPublish ? { deferPublish: true } : {}),
        ...(options.maxStdoutBytes === undefined ? {} : { maxStdoutBytes: options.maxStdoutBytes }),
        ...(options.maxStderrBytes === undefined ? {} : { maxStderrBytes: options.maxStderrBytes }),
        ...(options.rejectOnStdoutTruncation === undefined ? {} : { rejectOnStdoutTruncation: options.rejectOnStdoutTruncation }),
        ...(stagedOutputPath === undefined ? {} : { stagedOutputPath }),
        ...(options.appendExtentInput === undefined ? {} : { appendExtentInput: options.appendExtentInput }),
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
    const streamDir = getAppTempDir();
    const token = `${process.pid}-${randomUUID()}`;
    const stagedStdoutPath = join(streamDir, `.evb-qpdf-stdout-${token}.tmp`);
    const stagedStderrPath = join(streamDir, `.evb-qpdf-stderr-${token}.tmp`);
    const maxStdoutBytes = task.options.maxStdoutBytes ?? DEFAULT_MAX_STDOUT_BYTES;
    const maxStderrBytes = task.options.maxStderrBytes ?? DEFAULT_MAX_STDERR_BYTES;
    let streamsCleaned = false;
    const cleanupStreams = async () => {
        if (streamsCleaned) {
            return;
        }
        streamsCleaned = true;
        await Promise.all([unlinkQuietly(stagedStdoutPath), unlinkQuietly(stagedStderrPath)]);
    };
    const cleanupAll = async () => {
        await Promise.all([unlinkQuietly(stagedOutputPath), cleanupStreams()]);
    };
    return {
        post: (id) =>
            lane.worker.postMessage(
                {
                    id,
                    command: task.command,
                    options: buildWorkerExecuteOptions(task.options, stagedOutputPath, stagedOutputPath !== undefined),
                    stagedStdoutPath,
                    stagedStderrPath,
                },
                { requestId: id },
            ),
        rollback: cleanupAll,
        discard: cleanupAll,
        onReply(reply: IWorkerReply, dispatch) {
            const { job } = task;
            job.merge(reply.telemetry);
            const memory = readWasmLinearMemorySample(reply, 'qpdf');
            let retire = memory === null;
            if (memory !== null) {
                lane.memory.bytes = Math.max(DESKTOP_WASM_WORKER_MEMORY_FLOOR_BYTES, lane.memory.bytes, memory.peakLinearBytes);
                retire = task.accountMemory?.(lane, lane.memory.bytes) ?? false;
            }
            const data = reply.ok ? reply.data : undefined;
            if (data !== undefined) {
                dispatch.commit(retire, async () => {
                    try {
                        dispatch.assertCurrent();
                        let stdout = data.stdout;
                        let stderr = data.stderr;
                        if (data.stdoutFilePath !== undefined) {
                            stdout = await readBoundedStagedStream(
                                data.stdoutFilePath,
                                data.stdoutByteLength,
                                stagedStdoutPath,
                                maxStdoutBytes,
                                'stdout',
                            );
                        }
                        if (data.stderrFilePath !== undefined) {
                            stderr = await readBoundedStagedStream(
                                data.stderrFilePath,
                                data.stderrByteLength,
                                stagedStderrPath,
                                maxStderrBytes,
                                'stderr',
                            );
                        }
                        if (data.stdoutFilePath !== undefined || data.stderrFilePath !== undefined) {
                            await cleanupStreams();
                        } else {
                            streamsCleaned = true;
                        }
                        dispatch.assertCurrent();
                        if (outputPath !== null && stagedOutputPath) {
                            fs.renameSync(stagedOutputPath, outputPath);
                        }
                        const {
                            stdoutFilePath: _stdoutFilePath,
                            stdoutByteLength: _stdoutByteLength,
                            stderrFilePath: _stderrFilePath,
                            stderrByteLength: _stderrByteLength,
                            ...rest
                        } = data;
                        return {
                            ...rest,
                            stdout,
                            stderr,
                        };
                    } finally {
                        if (!streamsCleaned) {
                            await cleanupStreams();
                        }
                    }
                });
                return;
            }
            job.markFailure(job.didTrap ? 'trap' : 'native-error');
            // A settled pilot runner cleans only the exclusive file it created.
            void dispatch.fail(decodeWorkerError(reply), retire, task.options.appendExtentInput === undefined).finally(cleanupStreams);
        },
    };
}

const qpdfWorkerPool = createDesktopWasmWorkerPool<IQpdfTask, IDesktopQpdfResult>({
    family: 'qpdf',
    kind: 'qpdf',
    label: 'qpdf',
    workerName: 'qpdf WASM worker',
    shutdownMessage: 'qpdf WASM worker pool shut down',
    order: 'fifo',
    resources: () => QPDF_WASM_RESOURCES,
    startDescriptor: (task) => ({
        kind: 'pdf-qpdf',
        wasm: {
            role: 'qpdf',
            filePath: task.wasmPath,
        },
        workerData: {
            kind: 'qpdf',
            mjsPath: resolveDesktopQpdfMjsPath(task.wasmPath),
        },
    }),
    open: openQpdfExchange,
});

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
            ...(options.appendExtentInput === undefined ? {} : { appendExtentInput: structuredClone(options.appendExtentInput) }),
        },
    };
    return qpdfWorkerPool.run(task);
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
 * pooled hosted utility-process `evb-qpdf.wasm` runner with virtual paths only.
 */
export function runDesktopQpdfWasm(command: TQpdfCommand, options: IRunDesktopQpdfWasmOptions = {}) {
    const onTerminationProof = options.onTerminationProof ?? captureManagedScratchTerminationProofSink();
    return runWasmJob('qpdf', (job) => runQpdfJob(command, { ...options, ...(onTerminationProof ? { onTerminationProof } : {}) }, job));
}

export function readDesktopQpdfEngineAdmission(): IDesktopQpdfEngineAdmission | null {
    return lastEngineAdmission === null ? null : { ...lastEngineAdmission };
}

export function cancelDesktopQpdfWasmGroupAndWait(cancelGroup: string): Promise<boolean | null> {
    return cancelCommandGroupAndWait(cancelGroup);
}

export function shutdownQpdfWasmWorkers(): Promise<void> {
    return qpdfWorkerPool.shutdown();
}
