import {existsSync, statSync} from 'node:fs';
import {lstat, rename, rm, truncate, unlink} from 'node:fs/promises';
import {dirname, join} from 'node:path';
import {fileURLToPath} from 'node:url';
import {Worker} from 'node:worker_threads';
import {WORKER_BUNDLES_BY_ID} from '@electron-worker-bundles/electronWorkerBundles.js';
import {NATIVE_ERROR_CODES, type TNativeErrorCode} from '@contracts/nativeErrors';
import {
    createPdfPageOpsWasmRunner,
    createTempSiblingPath,
    executeDesktopPageOpsCommand,
    getCloneStagingDirPath,
    inspectDesktopPageOpsWriteTarget,
    loadPdfPageOpsWasmModule,
    MAX_SIDECAR_BYTES,
    PdfPageOpsNativeError,
    readBoundedSidecarBytes,
    type IPdfPageOpsWasmRunner,
} from '@node-runtime/pdfPageOpsWasmRunner';
import type {IProcessResult} from '@electron/native-tools/processResult';
import {
    getActiveJobBrokerLease,
    getConfiguredMainJobBroker,
    mergeTerminationProofSinks,
    type IJobBrokerRunContext,
    type IJobResourceVector,
    type TTerminationProofSink,
} from '@electron/resources/jobBroker';
import {createAbortError} from '@electron/utils/abort';
import {markUnprovenNativeTermination} from '@electron/utils/nativeTerminationProof';
import {resolveUnpackedWorkerPath, runResultWorkerTask} from '@electron/utils/workerTask';

const __dirname = dirname(fileURLToPath(import.meta.url));
const MIB = 1024 * 1024;
const MAX_WARM_WORKERS = 2;
const WORKER_IDLE_TTL_MS = 30_000;
const PAGE_OPS_HIGH_WATER_LINEAR_MEMORY_BYTES = 256 * MIB;
const PAGE_OPS_RASTER_BASE_RESIDENT_BYTES = 64 * MIB;
// Measured 8,000 x 6,000 grayscale scan at 72 DPI: 324 MiB Wasm linear memory, 394 MiB RSS peak (~8.5 B/px).
const PAGE_OPS_OP47_BYTES_PER_PIXEL = 9;
const PAGE_OPS_OP47_FALLBACK_MAX_PIXELS = 48_000_000;
const PAGE_OPS_OP47_MAX_BOUND_PIXELS = 1_000_000_000;
const PAGE_OPS_OP48_BYTES_PER_PIXEL = 9;
const PAGE_OPS_OP48_DEFAULT_MAX_PIXELS = 160_000_000;
const PAGE_OPS_OP48_DEFAULT_MAX_MEMORY_BYTES = 512 * MIB;
const PAGE_OPS_OP48_HARD_MAX_MEMORY_BYTES = 1024 * MIB;
const utf8FatalDecoder = new TextDecoder('utf-8', {fatal: true});
// Matches DEFAULT_NATIVE_COMMAND_TIMEOUT_MS in runNativeCommand.ts (15 minutes).
const DEFAULT_PAGE_OPS_TIMEOUT_MS = 15 * 60 * 1_000;
const PAGE_OPS_WASM_RESOURCES: Readonly<IJobResourceVector> = {
    cpuTokens: 1,
    estimatedResidentBytes: 128 * MIB,
    nativeProcesses: 1,
    ioWeight: 1,
};

interface IAbortedWriteRollback {
    stagedOutputPath?: string;
    stagedOutputPaths?: string[];
    deferredCommit?: {
        stagedPath: string;
        finalPath: string;
    };
    inPlaceTarget?: {
        path: string;
        originalLen: number;
    };
}

interface IWorkerReply {
    id: number;
    ok: boolean;
    data?: IProcessResult;
    error?: string;
    nativeErrorCode?: TNativeErrorCode;
    linearMemoryBytes?: number;
}

interface IWarmPageOpsWorker {
    wasmPath: string;
    worker: Worker;
    busy: boolean;
    closed: boolean;
    idleTimer: NodeJS.Timeout | null;
    terminationPromise: Promise<boolean> | null;
    sessions: Set<string>;
}

interface IQueuedTask {
    wasmPath: string;
    args: string[];
    sessionKey: string | undefined;
    closeSessionKey: string | undefined;
    targetWorker?: IWarmPageOpsWorker;
    signal: AbortSignal | undefined;
    deadlineMs: number | null;
    effectiveTimeoutMs: number;
    deadlineTimer: NodeJS.Timeout | null;
    timedOut: boolean;
    cancelActive: ((reason: unknown) => Promise<boolean>) | null;
    cancelGroup: string | undefined;
    commandLabel: string | undefined;
    maxStdoutBytes: number | undefined;
    rejectOnStdoutTruncation: boolean | undefined;
    onTerminationProof: TTerminationProofSink | undefined;
    resolve: (value: IProcessResult) => void;
    reject: (reason: unknown) => void;
    onAbort?: () => void;
    onCancelGroup?: () => Promise<boolean>;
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

function getWorkerSessionNamespace(command: string | undefined): string | undefined {
    if (command === 'ocr-text-visibility') {
        return 'ocr-visibility';
    }
    if (command === 'inspect-scan-cleanup-pdf' || command === 'render-scan-cleanup-raster' || command === 'extract-mrc-decoded') {
        return 'scan-cleanup-inspect';
    }
    return undefined;
}

function parseWorkerSessionArgs(args: readonly string[]): {
    sessionKey: string | undefined;
    closeSessionKey: string | undefined;
} {
    const namespace = getWorkerSessionNamespace(args[0]);
    if (namespace === undefined) {
        return {
            sessionKey: undefined,
            closeSessionKey: undefined,
        };
    }
    let sessionKey: string | undefined;
    let closeSessionKey: string | undefined;
    for (let i = 1; i + 1 < args.length; i += 1) {
        if (args[i] === '--session-id') {
            const parsed = Number(args[i + 1]);
            if (Number.isSafeInteger(parsed) && parsed > 0) {
                sessionKey = `${namespace}:${String(parsed)}`;
            }
            i += 1;
        } else if (args[i] === '--close-session') {
            const parsed = Number(args[i + 1]);
            if (Number.isSafeInteger(parsed) && parsed > 0) {
                closeSessionKey = `${namespace}:${String(parsed)}`;
            }
            i += 1;
        }
    }
    return {
        sessionKey,
        closeSessionKey,
    };
}

export interface IRunDesktopPageOpsWasmOptions {
    signal?: AbortSignal;
    timeoutMs?: number;
    cancelGroup?: string;
    commandLabel?: string;
    maxStdoutBytes?: number;
    rejectOnStdoutTruncation?: boolean;
    brokerRun?: IJobBrokerRunContext;
    onTerminationProof?: TTerminationProofSink;
}

function getAbortReason(signal: AbortSignal) {
    return signal.reason instanceof Error
        ? signal.reason
        : createAbortError(typeof signal.reason === 'string' ? signal.reason : 'The operation was aborted');
}

function attachUnprovenTerminationMarker(error: unknown, detail: string): unknown {
    if (typeof error === 'object' && error !== null && Object.isExtensible(error)) {
        return markUnprovenNativeTermination(error, detail);
    }
    const wrapped = new Error(error instanceof Error ? error.message : String(error), {cause: error});
    return markUnprovenNativeTermination(wrapped, detail);
}

function isCloseSessionCommandArgs(args: readonly string[]): boolean {
    return args.includes('--close-session');
}

function normalizeBoundedRequestArgs(args: readonly string[]): string[] {
    const command = args[0];
    if ((command !== 'render-scan-cleanup-raster' && command !== 'extract-mrc-decoded') || isCloseSessionCommandArgs(args)) {
        return [...args];
    }
    let hasRequestJson = false;
    let instructionsFile: string | undefined;
    const stripped: string[] = [command];
    for (let i = 1; i < args.length; i += 1) {
        const arg = args[i]!;
        if (arg === '--request-json') {
            hasRequestJson = true;
            stripped.push(arg);
            if (i + 1 < args.length) {
                stripped.push(args[i + 1]!);
                i += 1;
            }
            continue;
        }
        if (arg === '--instructions-file') {
            if (i + 1 >= args.length) {
                throw new PdfPageOpsNativeError('invalid-request', 'Missing value for --instructions-file');
            }
            instructionsFile = args[i + 1]!;
            i += 1;
            continue;
        }
        stripped.push(arg);
    }
    if (instructionsFile === undefined) {
        return [...args];
    }
    if (hasRequestJson) {
        throw new PdfPageOpsNativeError('invalid-request', `${command} cannot combine --instructions-file and --request-json`);
    }
    const label = command === 'render-scan-cleanup-raster' ? 'scan raster request' : 'MRC decoded extraction request';
    const rawBytes = readBoundedSidecarBytes(instructionsFile, label, MAX_SIDECAR_BYTES);
    let rawText: string;
    try {
        rawText = utf8FatalDecoder.decode(rawBytes);
    } catch (error) {
        throw new PdfPageOpsNativeError(
            'invalid-request',
            `Invalid ${label} UTF-8: ${error instanceof Error ? error.message : String(error)}`,
        );
    }
    let parsed: unknown;
    try {
        parsed = JSON.parse(rawText);
    } catch (error) {
        throw new PdfPageOpsNativeError(
            'invalid-request',
            `Invalid ${label} JSON: ${error instanceof Error ? error.message : String(error)}`,
        );
    }
    if (!parsed || typeof parsed !== 'object' || Array.isArray(parsed)) {
        throw new PdfPageOpsNativeError('invalid-request', `Invalid ${label} JSON: Request must be a JSON object`);
    }
    stripped.push('--request-json', JSON.stringify(parsed));
    return stripped;
}

function parseRequestPayloadObject(args: readonly string[]): Record<string, unknown> | null {
    let requestJson: string | undefined;
    for (let i = 1; i + 1 < args.length; i += 1) {
        if (args[i] === '--request-json') {
            requestJson = args[i + 1];
            i += 1;
        }
    }
    if (requestJson === undefined) {
        return null;
    }
    try {
        const parsed = JSON.parse(requestJson) as unknown;
        return parsed && typeof parsed === 'object' && !Array.isArray(parsed) ? (parsed as Record<string, unknown>) : null;
    } catch {
        return null;
    }
}

function readPositiveFiniteNumber(value: unknown): number | undefined {
    return typeof value === 'number' && Number.isFinite(value) && value > 0 ? value : undefined;
}

export function resolvePageOpsWasmResources(args: readonly string[]): Readonly<IJobResourceVector> {
    const command = args[0];
    if (isCloseSessionCommandArgs(args)) {
        return PAGE_OPS_WASM_RESOURCES;
    }
    if (command === 'render-scan-cleanup-raster') {
        const normalizedArgs = normalizeBoundedRequestArgs(args);
        const payload = parseRequestPayloadObject(normalizedArgs);
        const requestedMaxPixels = readPositiveFiniteNumber(payload?.maxPixels) ?? PAGE_OPS_OP47_FALLBACK_MAX_PIXELS;
        const boundedPixels = Math.min(requestedMaxPixels, PAGE_OPS_OP47_MAX_BOUND_PIXELS);
        const estimatedResidentBytes = Math.max(
            PAGE_OPS_WASM_RESOURCES.estimatedResidentBytes,
            Math.ceil(PAGE_OPS_RASTER_BASE_RESIDENT_BYTES + boundedPixels * PAGE_OPS_OP47_BYTES_PER_PIXEL),
        );
        return {
            ...PAGE_OPS_WASM_RESOURCES,
            estimatedResidentBytes,
        };
    }
    if (command === 'extract-mrc-decoded') {
        const normalizedArgs = normalizeBoundedRequestArgs(args);
        const payload = parseRequestPayloadObject(normalizedArgs);
        // Single-layer foreground copy streams unaltered JP2 bytes without pixel decode.
        if (payload?.layer === 'foreground' && !normalizedArgs.includes('--background-output')) {
            return PAGE_OPS_WASM_RESOURCES;
        }
        const boundedPixels = Math.min(
            readPositiveFiniteNumber(payload?.maxPixels) ?? PAGE_OPS_OP48_DEFAULT_MAX_PIXELS,
            PAGE_OPS_OP48_DEFAULT_MAX_PIXELS,
        );
        const boundedMemory = Math.min(
            readPositiveFiniteNumber(payload?.maxMemoryBytes) ?? PAGE_OPS_OP48_DEFAULT_MAX_MEMORY_BYTES,
            PAGE_OPS_OP48_HARD_MAX_MEMORY_BYTES,
        );
        const allocationBound = Math.min(boundedMemory, boundedPixels * PAGE_OPS_OP48_BYTES_PER_PIXEL);
        const estimatedResidentBytes = Math.max(
            PAGE_OPS_WASM_RESOURCES.estimatedResidentBytes,
            Math.ceil(PAGE_OPS_RASTER_BASE_RESIDENT_BYTES + allocationBound),
        );
        return {
            ...PAGE_OPS_WASM_RESOURCES,
            estimatedResidentBytes,
        };
    }
    return PAGE_OPS_WASM_RESOURCES;
}

function decodeWorkerError(reply: IWorkerReply) {
    const message = typeof reply.error === 'string' && reply.error.length > 0 ? reply.error : 'evb-pdf-page-ops worker failed';
    if (typeof reply.nativeErrorCode === 'string' && (NATIVE_ERROR_CODES as readonly string[]).includes(reply.nativeErrorCode)) {
        return new PdfPageOpsNativeError(reply.nativeErrorCode, message);
    }
    return new Error(message);
}

function applyStdoutLimit(
    result: IProcessResult,
    maxStdoutBytes: number | undefined,
    rejectOnStdoutTruncation: boolean | undefined,
    commandLabel: string | undefined,
): IProcessResult {
    if (maxStdoutBytes === undefined) {
        return result;
    }
    const byteLength = Buffer.byteLength(result.stdout, 'utf8');
    if (byteLength <= maxStdoutBytes) {
        return result;
    }
    if (rejectOnStdoutTruncation) {
        throw new Error(`${commandLabel ?? 'evb-pdf-page-ops'} stdout exceeded ${maxStdoutBytes} bytes`);
    }
    return {
        ...result,
        stdout: Buffer.from(result.stdout, 'utf8').subarray(0, maxStdoutBytes).toString('utf8'),
    };
}

function prepareAbortedWriteRollback(args: readonly string[]): IAbortedWriteRollback {
    const target = inspectDesktopPageOpsWriteTarget(args);
    if (!target) {
        return {};
    }
    if (target.kind === 'in-place') {
        try {
            const st = statSync(target.path);
            if (st.isFile()) {
                return {
                    inPlaceTarget: {
                        path: target.path,
                        originalLen: st.size,
                    },
                };
            }
        } catch {
            // File may not exist or be unreadable; worker will fail cleanly.
        }
        return {};
    }
    if (target.kind === 'staged-multi') {
        return {stagedOutputPaths: target.outputPaths.map((p) => createTempSiblingPath(p))};
    }
    const stagedOutputPath = createTempSiblingPath(target.outputPath);
    const command = args[0];
    if ((command === 'render-scan-cleanup-raster' || command === 'extract-mrc-decoded') && !args.includes('--keep-partials')) {
        return {
            stagedOutputPath,
            deferredCommit: {
                stagedPath: stagedOutputPath,
                finalPath: target.outputPath,
            },
        };
    }
    return {stagedOutputPath};
}

async function commitDeferredStagedOutput(rollback: IAbortedWriteRollback) {
    const commit = rollback.deferredCommit;
    if (!commit) {
        return;
    }
    try {
        await lstat(commit.stagedPath);
    } catch (error) {
        if ((error as NodeJS.ErrnoException | undefined)?.code === 'ENOENT') {
            return;
        }
        await cleanupStagedPartials(rollback);
        throw error;
    }
    try {
        const destStat = await lstat(commit.finalPath);
        if (destStat.isSymbolicLink()) {
            await cleanupStagedPartials(rollback);
            throw new PdfPageOpsNativeError('invalid-request', `Refusing to write through symbolic link: ${commit.finalPath}`);
        }
    } catch (error) {
        if ((error as NodeJS.ErrnoException | undefined)?.code !== 'ENOENT') {
            await cleanupStagedPartials(rollback);
            throw error;
        }
    }
    const retryable = new Set(['EPERM', 'EBUSY', 'EACCES']);
    for (let attempt = 0; attempt < 5; attempt += 1) {
        try {
            await rename(commit.stagedPath, commit.finalPath);
            return;
        } catch (error) {
            const code = (error as NodeJS.ErrnoException | undefined)?.code;
            if (!code || !retryable.has(code) || attempt === 4) {
                await cleanupStagedPartials(rollback);
                throw error;
            }
            await new Promise((resolve) => setTimeout(resolve, 25 * (attempt + 1)));
        }
    }
}

async function cleanupStagedPartials(rollback: IAbortedWriteRollback) {
    if (rollback.stagedOutputPath) {
        try {
            await unlink(rollback.stagedOutputPath);
        } catch {
            // Staging file may not have been created or already renamed.
        }
        try {
            await rm(getCloneStagingDirPath(rollback.stagedOutputPath), {recursive: true, force: true});
        } catch {
            // Clone staging directory may not have been created or already removed.
        }
    }
    if (rollback.stagedOutputPaths) {
        for (const stagedPath of rollback.stagedOutputPaths) {
            try {
                await unlink(stagedPath);
            } catch {
                // Staging file may not have been created or already renamed.
            }
        }
    }
}

async function rollbackAbortedWrite(rollback: IAbortedWriteRollback) {
    if (rollback.inPlaceTarget) {
        try {
            await truncate(rollback.inPlaceTarget.path, rollback.inPlaceTarget.originalLen);
        } catch {
            // Best-effort rollback of interrupted in-place append.
        }
    }
    await cleanupStagedPartials(rollback);
}

function createPageOpsWorkerPool() {
    const workers = new Set<IWarmPageOpsWorker>();
    let startingWorkers = 0;
    const activeAdmissionCancels = new Set<(reason: unknown) => Promise<boolean>>();
    const activeStartupCancels = new Set<(reason: unknown) => Promise<boolean>>();
    const pendingGroupProofs = new Map<string, Set<Promise<boolean>>>();
    const queue: IQueuedTask[] = [];
    const activeCancelHandlers = new Map<string, Set<() => Promise<boolean>>>();
    const inlineRunners = new Map<string, Promise<IPdfPageOpsWasmRunner>>();
    let nextRequestId = 0;

    function trackPendingGroupProof(cancelGroup: string | undefined, proof: Promise<boolean>) {
        if (!cancelGroup) {
            return;
        }
        let proofs = pendingGroupProofs.get(cancelGroup);
        if (!proofs) {
            proofs = new Set();
            pendingGroupProofs.set(cancelGroup, proofs);
        }
        proofs.add(proof);
        void proof.finally(() => {
            const current = pendingGroupProofs.get(cancelGroup);
            if (!current) {
                return;
            }
            current.delete(proof);
            if (current.size === 0) {
                pendingGroupProofs.delete(cancelGroup);
            }
        });
    }

    function registerCancel(cancelGroup: string | undefined, handler: () => Promise<boolean>) {
        if (!cancelGroup) {
            return;
        }
        let handlers = activeCancelHandlers.get(cancelGroup);
        if (!handlers) {
            handlers = new Set();
            activeCancelHandlers.set(cancelGroup, handlers);
        }
        handlers.add(handler);
    }

    function unregisterCancel(cancelGroup: string | undefined, handler: () => Promise<boolean>) {
        if (!cancelGroup) {
            return;
        }
        const handlers = activeCancelHandlers.get(cancelGroup);
        if (!handlers) {
            return;
        }
        handlers.delete(handler);
        if (handlers.size === 0) {
            activeCancelHandlers.delete(cancelGroup);
        }
    }

    function clearTaskDeadline(task: IQueuedTask) {
        if (task.deadlineTimer !== null) {
            clearTimeout(task.deadlineTimer);
            task.deadlineTimer = null;
        }
    }

    function isTaskExpired(task: IQueuedTask): boolean {
        return task.timedOut || (task.deadlineMs !== null && Date.now() >= task.deadlineMs);
    }

    function createTaskTimeoutError(task: Pick<IQueuedTask, 'commandLabel' | 'effectiveTimeoutMs'>) {
        return new Error(`${task.commandLabel ?? 'evb-pdf-page-ops'} timed out after ${task.effectiveTimeoutMs}ms`);
    }

    function clearIdleTimer(entry: IWarmPageOpsWorker) {
        if (entry.idleTimer !== null) {
            clearTimeout(entry.idleTimer);
            entry.idleTimer = null;
        }
    }

    function destroyWorker(entry: IWarmPageOpsWorker): Promise<boolean> {
        if (entry.closed) {
            return entry.terminationPromise ?? Promise.resolve(true);
        }
        entry.closed = true;
        entry.sessions.clear();
        clearIdleTimer(entry);
        workers.delete(entry);
        const termination = entry.worker.terminate().then(
            () => true,
            () => false,
        );
        entry.terminationPromise = termination;
        return termination;
    }

    function scheduleIdleEviction(entry: IWarmPageOpsWorker) {
        clearIdleTimer(entry);
        if (entry.closed || entry.busy) {
            return;
        }
        entry.idleTimer = setTimeout(() => {
            if (!entry.busy) {
                void destroyWorker(entry);
            }
        }, WORKER_IDLE_TTL_MS);
        entry.idleTimer.unref();
    }

    function pumpQueue() {
        let index = 0;
        while (index < queue.length) {
            const next = queue[index]!;
            if (next.targetWorker !== undefined) {
                const target = next.targetWorker;
                if (target.closed || !workers.has(target)) {
                    queue.splice(index, 1);
                    clearTaskDeadline(next);
                    next.cancelActive = null;
                    if (next.onAbort) {
                        next.signal?.removeEventListener('abort', next.onAbort);
                    }
                    if (next.onCancelGroup) {
                        unregisterCancel(next.cancelGroup, next.onCancelGroup);
                    }
                    if (next.timedOut) {
                        continue;
                    }
                    if (isTaskExpired(next)) {
                        next.timedOut = true;
                        next.reject(createTaskTimeoutError(next));
                        continue;
                    }
                    next.resolve({
                        stdout: '{}',
                        stderr: '',
                        exitCode: 0,
                    });
                    continue;
                }
                if (target.busy) {
                    index += 1;
                    continue;
                }
                queue.splice(index, 1);
                next.cancelActive = null;
                if (next.onAbort) {
                    next.signal?.removeEventListener('abort', next.onAbort);
                }
                if (next.onCancelGroup) {
                    unregisterCancel(next.cancelGroup, next.onCancelGroup);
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
                if (next.signal?.aborted) {
                    clearTaskDeadline(next);
                    next.reject(getAbortReason(next.signal));
                    continue;
                }
                dispatchToWorker(target, next);
                continue;
            }
            const targetSessionKey = next.sessionKey ?? next.closeSessionKey;
            const idleSameSession =
                targetSessionKey === undefined
                    ? undefined
                    : [...workers].find(
                          (entry) =>
                              !entry.busy && !entry.closed && entry.wasmPath === next.wasmPath && entry.sessions.has(targetSessionKey),
                      );
            const idleSamePath =
                idleSameSession ?? [...workers].find((entry) => !entry.busy && !entry.closed && entry.wasmPath === next.wasmPath);
            const idleAny = idleSamePath ?? [...workers].find((entry) => !entry.busy && !entry.closed);
            const activeSlots = workers.size + startingWorkers;
            if (!idleSamePath && activeSlots >= MAX_WARM_WORKERS) {
                if (idleAny) {
                    void destroyWorker(idleAny);
                } else {
                    index += 1;
                    continue;
                }
            }
            queue.splice(index, 1);
            next.cancelActive = null;
            if (next.onAbort) {
                next.signal?.removeEventListener('abort', next.onAbort);
            }
            if (next.onCancelGroup) {
                unregisterCancel(next.cancelGroup, next.onCancelGroup);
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
            if (next.signal?.aborted) {
                clearTaskDeadline(next);
                next.reject(getAbortReason(next.signal));
                continue;
            }
            if (idleSamePath) {
                dispatchToWorker(idleSamePath, next);
                continue;
            }
            // Reserve the slot synchronously before awaiting WASM compilation so a
            // burst of cold-start calls never exceeds MAX_WARM_WORKERS.
            startingWorkers += 1;
            void startWorkerAndDispatch(next);
        }
    }

    async function startWorkerAndDispatch(task: IQueuedTask) {
        const workerPath = resolveWorkerScriptPath();
        let entry: IWarmPageOpsWorker | null = null;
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
            task.signal?.removeEventListener('abort', onStartupAbort);
            unregisterCancel(task.cancelGroup, onStartupCancelGroup);
        };

        const cancelDuringStartup = (reason: unknown): Promise<boolean> => {
            if (startupSettled) {
                return Promise.resolve(true);
            }
            startupSettled = true;
            clearTaskDeadline(task);
            cleanupStartupCancel();
            releaseStartupSlot();
            const proof = Promise.resolve(true);
            task.onTerminationProof?.(proof);
            task.reject(reason);
            pumpQueue();
            return proof;
        };

        const onStartupAbort = () => {
            void cancelDuringStartup(getAbortReason(task.signal!));
        };

        const onStartupCancelGroup = () => cancelDuringStartup(createAbortError('Operation canceled'));

        task.cancelActive = cancelDuringStartup;
        activeStartupCancels.add(cancelDuringStartup);
        registerCancel(task.cancelGroup, onStartupCancelGroup);
        if (isTaskExpired(task)) {
            task.timedOut = true;
            void cancelDuringStartup(createTaskTimeoutError(task));
            return;
        }
        if (task.signal) {
            if (task.signal.aborted) {
                onStartupAbort();
                return;
            }
            task.signal.addEventListener('abort', onStartupAbort, {once: true});
        }

        try {
            const wasmModule = await loadPdfPageOpsWasmModule(task.wasmPath);
            if (startupSettled || isTaskExpired(task)) {
                if (!startupSettled) {
                    task.timedOut = true;
                    void cancelDuringStartup(createTaskTimeoutError(task));
                }
                return;
            }
            if (task.signal?.aborted) {
                onStartupAbort();
                return;
            }
            const worker = new Worker(workerPath, {workerData: {wasmModule}});
            entry = {
                wasmPath: task.wasmPath,
                worker,
                busy: true,
                closed: false,
                idleTimer: null,
                terminationPromise: null,
                sessions: new Set(),
            };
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

    function dispatchToWorker(entry: IWarmPageOpsWorker, task: IQueuedTask) {
        entry.busy = true;
        clearIdleTimer(entry);
        if (task.sessionKey !== undefined) {
            entry.sessions.add(task.sessionKey);
        }
        const requestId = ++nextRequestId;
        const rollback = prepareAbortedWriteRollback(task.args);
        let settled = false;
        let retiring = false;
        let hasRetirementAbortError = false;
        let retirementAbortError: unknown = null;
        let terminationProofPromise: Promise<boolean> | null = null;

        const cleanupWorkerListeners = () => {
            entry.worker.off('message', onMessage);
            entry.worker.off('error', onError);
            entry.worker.off('exit', onExit);
        };

        const cleanupCancelAndDeadline = () => {
            clearTaskDeadline(task);
            if (task.cancelActive === cancelDispatched) {
                task.cancelActive = null;
            }
            task.signal?.removeEventListener('abort', onAbort);
            unregisterCancel(task.cancelGroup, onCancelGroup);
        };

        const cleanup = () => {
            cleanupWorkerListeners();
            cleanupCancelAndDeadline();
        };

        const recordRetirementCancel = (reason: unknown): Promise<boolean> => {
            if (!hasRetirementAbortError) {
                hasRetirementAbortError = true;
                retirementAbortError = reason;
            }
            return terminationProofPromise ?? Promise.resolve(true);
        };

        const finishSuccess = (data: IProcessResult, retireWorker: boolean) => {
            if (settled) {
                return;
            }
            settled = true;
            if (task.closeSessionKey !== undefined) {
                entry.sessions.delete(task.closeSessionKey);
            }
            if (retireWorker) {
                // High-water retirement: detach worker message/error/exit listeners, but keep
                // cancellation and deadline listeners active until worker exit is confirmed.
                retiring = true;
                cleanupWorkerListeners();
                if (task.signal?.aborted) {
                    recordRetirementCancel(getAbortReason(task.signal));
                } else if (isTaskExpired(task)) {
                    task.timedOut = true;
                    recordRetirementCancel(createTaskTimeoutError(task));
                }
                let retirementCancelled = false;
                let finalRetirementCancelError: unknown = null;
                const proof = destroyWorker(entry).then(async (terminated) => {
                    cleanupCancelAndDeadline();
                    if (terminated) {
                        if (hasRetirementAbortError) {
                            retirementCancelled = true;
                            finalRetirementCancelError = retirementAbortError;
                        } else if (task.signal?.aborted) {
                            retirementCancelled = true;
                            finalRetirementCancelError = getAbortReason(task.signal);
                        } else if (isTaskExpired(task)) {
                            task.timedOut = true;
                            retirementCancelled = true;
                            finalRetirementCancelError = createTaskTimeoutError(task);
                        }
                        if (retirementCancelled) {
                            await cleanupStagedPartials(rollback);
                        }
                    }
                    return terminated;
                });
                terminationProofPromise = proof;
                trackPendingGroupProof(task.cancelGroup, proof);
                task.onTerminationProof?.(proof);
                void proof.then(
                    async (terminated) => {
                        if (!terminated) {
                            task.reject(
                                attachUnprovenTerminationMarker(
                                    new Error('evb-pdf-page-ops worker high-water retirement termination could not be confirmed'),
                                    'evb-pdf-page-ops worker high-water retirement termination could not be confirmed',
                                ),
                            );
                            pumpQueue();
                            return;
                        }
                        if (retirementCancelled) {
                            task.reject(finalRetirementCancelError);
                            pumpQueue();
                            return;
                        }
                        try {
                            const checked = applyStdoutLimit(data, task.maxStdoutBytes, task.rejectOnStdoutTruncation, task.commandLabel);
                            await commitDeferredStagedOutput(rollback);
                            task.resolve(checked);
                        } catch (error) {
                            await cleanupStagedPartials(rollback);
                            task.reject(error);
                        }
                        pumpQueue();
                    },
                    (proofError) => {
                        cleanupCancelAndDeadline();
                        task.reject(
                            attachUnprovenTerminationMarker(
                                new Error(
                                    `evb-pdf-page-ops worker high-water retirement check failed: ${proofError instanceof Error ? proofError.message : String(proofError)}`,
                                ),
                                'evb-pdf-page-ops worker high-water retirement termination could not be confirmed',
                            ),
                        );
                        pumpQueue();
                    },
                );
                return;
            }
            cleanup();
            entry.busy = false;
            const releaseWarmWorker = () => {
                if (queue.length > 0) {
                    pumpQueue();
                }
                if (!entry.busy && !entry.closed) {
                    scheduleIdleEviction(entry);
                }
            };
            if (rollback.deferredCommit !== undefined) {
                void (async () => {
                    try {
                        if (task.signal?.aborted) {
                            await cleanupStagedPartials(rollback);
                            task.reject(getAbortReason(task.signal));
                            return;
                        }
                        const checked = applyStdoutLimit(data, task.maxStdoutBytes, task.rejectOnStdoutTruncation, task.commandLabel);
                        await commitDeferredStagedOutput(rollback);
                        task.resolve(checked);
                    } catch (error) {
                        await cleanupStagedPartials(rollback);
                        task.reject(error);
                    } finally {
                        releaseWarmWorker();
                    }
                })();
                return;
            }
            try {
                const checked = applyStdoutLimit(data, task.maxStdoutBytes, task.rejectOnStdoutTruncation, task.commandLabel);
                task.resolve(checked);
            } catch (error) {
                task.reject(error);
            }
            releaseWarmWorker();
        };

        const finishError = (error: unknown, terminateWorker: boolean, rollbackOnTerminate = true): Promise<boolean> => {
            if (settled) {
                return terminationProofPromise ?? Promise.resolve(true);
            }
            settled = true;
            cleanup();
            if (terminateWorker) {
                // Keep termination and rollback under this main-thread owner:
                // wait for the worker to actually stop writing before rolling
                // back any in-place append or staging sibling and rejecting.
                const proof = destroyWorker(entry).then(async (terminated) => {
                    if (terminated && rollbackOnTerminate) {
                        await rollbackAbortedWrite(rollback);
                    }
                    return terminated;
                });
                terminationProofPromise = proof;
                trackPendingGroupProof(task.cancelGroup, proof);
                task.onTerminationProof?.(proof);
                void proof.then(
                    (terminated) => {
                        const finalError = terminated
                            ? error
                            : attachUnprovenTerminationMarker(error, 'evb-pdf-page-ops worker termination could not be confirmed');
                        task.reject(finalError);
                        pumpQueue();
                    },
                    (proofError) => {
                        const finalError = attachUnprovenTerminationMarker(
                            error,
                            `evb-pdf-page-ops worker termination check failed: ${proofError instanceof Error ? proofError.message : String(proofError)}`,
                        );
                        task.reject(finalError);
                        pumpQueue();
                    },
                );
                return proof;
            }
            entry.busy = false;
            scheduleIdleEviction(entry);
            task.reject(error);
            pumpQueue();
            return Promise.resolve(true);
        };

        const cancelDispatched = (reason: unknown) => {
            if (retiring) {
                return recordRetirementCancel(reason);
            }
            return finishError(reason, true);
        };

        const onMessage = (reply: IWorkerReply) => {
            if (!reply || typeof reply !== 'object' || reply.id !== requestId) {
                return;
            }
            const shouldRetire =
                typeof reply.linearMemoryBytes === 'number' && reply.linearMemoryBytes > PAGE_OPS_HIGH_WATER_LINEAR_MEMORY_BYTES;
            if (reply.ok && reply.data) {
                finishSuccess(reply.data, shouldRetire);
            } else {
                void finishError(decodeWorkerError(reply), shouldRetire, false);
            }
        };

        const onError = (error: Error) => {
            void finishError(error, true);
        };

        const onExit = (code: number) => {
            void finishError(new Error(`evb-pdf-page-ops worker exited unexpectedly with code ${code}`), true);
        };

        const onAbort = () => {
            void cancelDispatched(getAbortReason(task.signal!));
        };

        const onCancelGroup = () => cancelDispatched(createAbortError('Operation canceled'));

        task.cancelActive = cancelDispatched;
        entry.worker.on('message', onMessage);
        entry.worker.on('error', onError);
        entry.worker.on('exit', onExit);
        registerCancel(task.cancelGroup, onCancelGroup);
        if (isTaskExpired(task)) {
            task.timedOut = true;
            void finishError(createTaskTimeoutError(task), true);
            return;
        }
        if (task.signal) {
            if (task.signal.aborted) {
                onAbort();
                return;
            }
            task.signal.addEventListener('abort', onAbort, {once: true});
        }

        const workerArgs = rollback.deferredCommit === undefined ? task.args : [...task.args, '--keep-partials'];
        try {
            entry.worker.postMessage({
                id: requestId,
                args: workerArgs,
                ...(rollback.stagedOutputPath === undefined ? {} : {stagedOutputPath: rollback.stagedOutputPath}),
                ...(rollback.stagedOutputPaths === undefined ? {} : {stagedOutputPaths: rollback.stagedOutputPaths}),
            });
        } catch (error) {
            void finishError(error, true);
        }
    }

    async function runInlineFallback(wasmPath: string, args: string[], options: IRunDesktopPageOpsWasmOptions): Promise<IProcessResult> {
        options.signal?.throwIfAborted();
        let runnerPromise = inlineRunners.get(wasmPath);
        if (!runnerPromise) {
            runnerPromise = loadPdfPageOpsWasmModule(wasmPath)
                .then((mod) => createPdfPageOpsWasmRunner(mod))
                .catch((error: unknown) => {
                    if (inlineRunners.get(wasmPath) === runnerPromise) {
                        inlineRunners.delete(wasmPath);
                    }
                    throw error;
                });
            inlineRunners.set(wasmPath, runnerPromise);
        }
        const runner = await runnerPromise;
        options.signal?.throwIfAborted();
        const result = executeDesktopPageOpsCommand(runner, args);
        options.signal?.throwIfAborted();
        return applyStdoutLimit(result, options.maxStdoutBytes, options.rejectOnStdoutTruncation, options.commandLabel);
    }

    async function runWithBrokerAdmission(
        args: readonly string[],
        options: IRunDesktopPageOpsWasmOptions,
        effectiveTimeoutMs: number,
        deadlineMs: number | null,
        execute: (effectiveTerminationProof: TTerminationProofSink | undefined) => Promise<IProcessResult>,
    ): Promise<IProcessResult> {
        const requiredResources = resolvePageOpsWasmResources(args);
        const configuredBroker = getConfiguredMainJobBroker();
        const heldLease = getActiveJobBrokerLease(options.brokerRun, configuredBroker ?? undefined);
        const callerTerminationProof =
            heldLease === undefined
                ? options.onTerminationProof
                : mergeTerminationProofSinks(options.brokerRun?.onTerminationProof, options.onTerminationProof);
        if (heldLease !== undefined) {
            if (
                (args[0] === 'render-scan-cleanup-raster' || args[0] === 'extract-mrc-decoded') &&
                !isCloseSessionCommandArgs(args) &&
                heldLease.resources.estimatedResidentBytes < requiredResources.estimatedResidentBytes
            ) {
                throw new RangeError(
                    `Enclosing JobBroker lease resident budget (${heldLease.resources.estimatedResidentBytes} bytes) is insufficient for ${args[0]} (requires ${requiredResources.estimatedResidentBytes} bytes)`,
                );
            }
            return execute(callerTerminationProof);
        }
        if (configuredBroker === null) {
            return execute(callerTerminationProof);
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
                void cancelDuringAdmission(
                    new Error(`${options.commandLabel ?? 'evb-pdf-page-ops'} timed out after ${effectiveTimeoutMs}ms`),
                );
            }, waitMs);
            admissionTimer.unref();
        }
        try {
            return await configuredBroker.run(
                {
                    ownerId: `pdf-page-ops:${options.cancelGroup ?? options.commandLabel ?? 'wasm'}`,
                    kind: 'pdf-page-ops',
                    priority: 'user',
                    admissionClass: 'leaf',
                    resources: requiredResources,
                    signal: admissionController.signal,
                },
                ({onTerminationProof}) => {
                    admitted = true;
                    admissionSettled = true;
                    cleanupAdmission();
                    return execute(mergeTerminationProofSinks(onTerminationProof, callerTerminationProof));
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

    function run(wasmPath: string, args: string[], options: IRunDesktopPageOpsWasmOptions = {}): Promise<IProcessResult> {
        if (options.signal?.aborted) {
            return Promise.reject(getAbortReason(options.signal));
        }
        let argsSnapshot: string[];
        try {
            argsSnapshot = normalizeBoundedRequestArgs(args);
        } catch (error) {
            return Promise.reject(error);
        }
        const workerPath = resolveWorkerScriptPath();
        const {sessionKey, closeSessionKey} = parseWorkerSessionArgs(argsSnapshot);
        if (existsSync(workerPath) && closeSessionKey !== undefined) {
            const hasHolders = [...workers].some(
                (entry) => !entry.closed && entry.wasmPath === wasmPath && entry.sessions.has(closeSessionKey),
            );
            if (!hasHolders) {
                return Promise.resolve({
                    stdout: '{}',
                    stderr: '',
                    exitCode: 0,
                });
            }
        }
        const effectiveTimeoutMs = options.timeoutMs === undefined ? DEFAULT_PAGE_OPS_TIMEOUT_MS : options.timeoutMs;
        const deadlineMs = effectiveTimeoutMs > 0 ? Date.now() + effectiveTimeoutMs : null;
        return runWithBrokerAdmission(argsSnapshot, options, effectiveTimeoutMs, deadlineMs, (effectiveTerminationProof) => {
            if (options.signal?.aborted) {
                return Promise.reject(getAbortReason(options.signal));
            }
            if (deadlineMs !== null && Date.now() >= deadlineMs) {
                return Promise.reject(new Error(`${options.commandLabel ?? 'evb-pdf-page-ops'} timed out after ${effectiveTimeoutMs}ms`));
            }
            // Unbuilt Vitest unit runs execute the exact same WASM module inline when
            // dist-electron/pdf-page-ops-worker.js has not been bundled yet.
            if (!existsSync(workerPath)) {
                if (__dirname.includes('app.asar')) {
                    return Promise.reject(new Error(`evb-pdf-page-ops worker is missing: ${workerPath}`));
                }
                return runInlineFallback(wasmPath, argsSnapshot, options);
            }
            const enqueueTask = (targetWorker?: IWarmPageOpsWorker) => {
                if (options.signal?.aborted) {
                    return Promise.reject(getAbortReason(options.signal));
                }
                if (deadlineMs !== null && Date.now() >= deadlineMs) {
                    return Promise.reject(
                        new Error(`${options.commandLabel ?? 'evb-pdf-page-ops'} timed out after ${effectiveTimeoutMs}ms`),
                    );
                }
                return new Promise<IProcessResult>((resolve, reject) => {
                    const task: IQueuedTask = {
                        wasmPath,
                        args: [...argsSnapshot],
                        sessionKey,
                        closeSessionKey,
                        ...(targetWorker === undefined ? {} : {targetWorker}),
                        signal: options.signal,
                        deadlineMs,
                        effectiveTimeoutMs,
                        deadlineTimer: null,
                        timedOut: false,
                        cancelActive: null,
                        cancelGroup: options.cancelGroup,
                        commandLabel: options.commandLabel,
                        maxStdoutBytes: options.maxStdoutBytes,
                        rejectOnStdoutTruncation: options.rejectOnStdoutTruncation,
                        onTerminationProof: effectiveTerminationProof,
                        resolve,
                        reject,
                    };
                    const removeFromQueue = (reason: unknown): Promise<boolean> => {
                        const index = queue.indexOf(task);
                        if (index >= 0) {
                            queue.splice(index, 1);
                            clearTaskDeadline(task);
                            task.cancelActive = null;
                            if (task.onAbort) {
                                task.signal?.removeEventListener('abort', task.onAbort);
                            }
                            if (task.onCancelGroup) {
                                unregisterCancel(task.cancelGroup, task.onCancelGroup);
                            }
                            const proof = Promise.resolve(true);
                            task.onTerminationProof?.(proof);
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
                            void task.cancelActive?.(createTaskTimeoutError(task));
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
            };

            if (closeSessionKey !== undefined) {
                const holders = [...workers].filter(
                    (entry) => !entry.closed && entry.wasmPath === wasmPath && entry.sessions.has(closeSessionKey),
                );
                if (holders.length === 0) {
                    return Promise.resolve({
                        stdout: '{}',
                        stderr: '',
                        exitCode: 0,
                    });
                }
                // Close holders sequentially under the single-worker lease so every holder settles
                // before the lease releases even if an earlier holder fails. Stop advancing on
                // signal abort, group cancellation, or deadline expiration.
                return (async () => {
                    let firstError: unknown;
                    let hasError = false;
                    let canceledByGroup = false;
                    const markGroupCanceled = () => {
                        canceledByGroup = true;
                        return Promise.resolve(true);
                    };
                    registerCancel(options.cancelGroup, markGroupCanceled);
                    try {
                        for (const holder of holders) {
                            if (holder.closed || !workers.has(holder) || !holder.sessions.has(closeSessionKey)) {
                                continue;
                            }
                            if (options.signal?.aborted) {
                                if (!hasError) {
                                    hasError = true;
                                    firstError = getAbortReason(options.signal);
                                }
                                break;
                            }
                            if (canceledByGroup) {
                                if (!hasError) {
                                    hasError = true;
                                    firstError = createAbortError('Operation canceled');
                                }
                                break;
                            }
                            if (deadlineMs !== null && Date.now() >= deadlineMs) {
                                const timeoutError = new Error(
                                    `${options.commandLabel ?? 'evb-pdf-page-ops'} timed out after ${effectiveTimeoutMs}ms`,
                                );
                                if (!hasError) {
                                    hasError = true;
                                    firstError = timeoutError;
                                }
                                break;
                            }
                            try {
                                await enqueueTask(holder);
                            } catch (error) {
                                if (!hasError) {
                                    hasError = true;
                                    firstError = error;
                                }
                            }
                        }
                    } finally {
                        unregisterCancel(options.cancelGroup, markGroupCanceled);
                    }
                    if (hasError) {
                        throw firstError;
                    }
                    return {
                        stdout: '{}',
                        stderr: '',
                        exitCode: 0,
                    };
                })();
            }
            return enqueueTask();
        });
    }

    function cancelGroup(cancelGroup: string) {
        const handlers = activeCancelHandlers.get(cancelGroup);
        if (!handlers || handlers.size === 0) {
            return false;
        }
        for (const handler of [...handlers]) {
            void handler();
        }
        return true;
    }

    async function cancelGroupAndWait(cancelGroup: string): Promise<boolean | null> {
        const handlers = activeCancelHandlers.get(cancelGroup);
        const existingProofs = pendingGroupProofs.get(cancelGroup);
        if ((!handlers || handlers.size === 0) && (!existingProofs || existingProofs.size === 0)) {
            return null;
        }
        const proofs: Array<Promise<boolean>> = [];
        if (existingProofs) {
            proofs.push(...existingProofs);
        }
        if (handlers) {
            for (const handler of [...handlers]) {
                proofs.push(handler());
            }
        }
        const results = await Promise.all(proofs);
        return results.every(Boolean);
    }

    function shutdown() {
        const shutdownError = new Error('PDF page-ops worker pool shut down');
        for (const cancelAdmission of [...activeAdmissionCancels]) {
            void cancelAdmission(shutdownError);
        }
        for (const cancelStartup of [...activeStartupCancels]) {
            void cancelStartup(shutdownError);
        }
        for (const task of queue.splice(0)) {
            clearTaskDeadline(task);
            task.cancelActive = null;
            if (task.onAbort) {
                task.signal?.removeEventListener('abort', task.onAbort);
            }
            if (task.onCancelGroup) {
                unregisterCancel(task.cancelGroup, task.onCancelGroup);
            }
            task.reject(shutdownError);
        }
        for (const entry of [...workers]) {
            void destroyWorker(entry);
        }
        for (const runnerPromise of inlineRunners.values()) {
            void runnerPromise.then((runner) => runner.dispose()).catch(() => undefined);
        }
        inlineRunners.clear();
    }

    return {
        run,
        cancelGroup,
        cancelGroupAndWait,
        shutdown,
    };
}

const pageOpsWorkerPool = createPageOpsWorkerPool();

export function runDesktopPageOpsWasm(wasmPath: string, args: string[], options: IRunDesktopPageOpsWasmOptions = {}) {
    return pageOpsWorkerPool.run(wasmPath, args, options);
}

/**
 * Runs the Scan Cleanup raster witnesses against the PageOps artifact at
 * `wasmPath` inside a one-shot PageOps worker. `identity` pins the bytes the
 * caller selected; a replaced file rejects instead of probing other bytes.
 * Resolves `false` when a witness fails and rejects on transport or I/O
 * failures, including a missing built worker.
 */
export async function probeDesktopPageOpsRasterCapabilities(wasmPath: string, identity: string): Promise<boolean> {
    const workerPath = resolveWorkerScriptPath();
    const wasmModule = await loadPdfPageOpsWasmModule(wasmPath, identity);
    return runResultWorkerTask<boolean>({
        workerPath,
        workerData: {
            kind: 'page-ops-raster-capability',
            wasmModule,
        },
        timeoutMs: DEFAULT_PAGE_OPS_TIMEOUT_MS,
        invalidPayloadMessage: 'evb-pdf-page-ops worker returned an invalid raster capability payload',
        invalidResultMessage: 'evb-pdf-page-ops worker returned an invalid raster capability result',
        createStartupError: (message) => new Error(`evb-pdf-page-ops worker failed to start: ${message}`),
        createWorkerExitError: (code) => new Error(`evb-pdf-page-ops worker exited unexpectedly with code ${code}`),
        decodeResult: (data) => (typeof data === 'boolean' ? data : null),
    });
}

export function cancelDesktopPageOpsWasmGroup(cancelGroup: string) {
    return pageOpsWorkerPool.cancelGroup(cancelGroup);
}

export function cancelDesktopPageOpsWasmGroupAndWait(cancelGroup: string): Promise<boolean | null> {
    return pageOpsWorkerPool.cancelGroupAndWait(cancelGroup);
}

export function shutdownPdfPageOpsWorkers() {
    pageOpsWorkerPool.shutdown();
}
