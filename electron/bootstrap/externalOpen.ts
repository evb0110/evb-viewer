import { isSupportedOpenPath } from '@electron/utils/documentFileTypes';
import type { ILogger } from '@electron/utils/createLogger';
import { access } from 'fs/promises';
import { isAbsolute, resolve } from 'path';
import { fileURLToPath } from 'url';
import { uniq } from 'es-toolkit/array';
import { getErrorMessage } from '@electron/utils/error';

const EXTERNAL_OPEN_SINGLETON_BATCH_WINDOW_MS = 100;
const EXTERNAL_OPEN_MULTI_PATH_BATCH_WINDOW_MS = 800;
const EXTERNAL_OPEN_MAX_BATCH_WAIT_MS = 10_000;
const EXTERNAL_OPEN_RETRY_DISPATCH_MS = 1_000;
// Dispatch is attempted only once the main renderer is ready; a batch it still
// cannot deliver stops retrying within the pipeline's own patience budget.
const EXTERNAL_OPEN_MAX_DISPATCH_FAILURES = Math.ceil(EXTERNAL_OPEN_MAX_BATCH_WAIT_MS / EXTERNAL_OPEN_RETRY_DISPATCH_MS);
const EXTERNAL_OPEN_STARTUP_EMPTY_CLAIM_GRACE_MS = 300;
const EXTERNAL_OPEN_PENDING_MAX_PATHS = 256;
// Keep below Node's default 4-thread libuv pool so stalled network probes
// cannot starve local file checks or unrelated desktop I/O.
const EXTERNAL_OPEN_EXISTENCE_CHECK_CONCURRENCY = 2;
const EXTERNAL_OPEN_ACCESS_TIMEOUT_MS = 1_500;
const EXTERNAL_OPEN_MAX_TIMEOUT_RETRIES = 3;

interface IExternalOpenManagerSink {
    queueOpenRequest(paths: string[]): void;
    requestMainWindowForExternalOpen(): void;
}

interface ICreateExternalOpenManagerOptions {
    logger: ILogger;
    logStartupPhase: (phase: string) => void;
    isMainWindowRendererReady: () => boolean;
    /** Brings the main window forward; before its first reveal, through that reveal. */
    focusMainWindow: () => void;
    hasWindows: () => boolean;
    createWindow: () => Promise<unknown>;
    dispatchOpenPaths: (paths: string[]) => boolean;
}

type TExternalOpenBatchPhase =
    | { type: 'idle' }
    | {
          type: 'singleton';
          deadline: number;
      }
    | {
          type: 'multi-path';
          deadline: number;
      };

type TExternalOpenPathCheckResult = 'exists' | 'missing' | 'timed-out' | 'deferred';

function checkExternalOpenPathExists(
    filePath: string,
    deadlineMs: number,
    inFlightAccessChecks: Map<string, Promise<'exists' | 'missing'>>,
): Promise<TExternalOpenPathCheckResult> {
    const remainingMs = deadlineMs - Date.now();
    if (remainingMs <= 0) {
        return Promise.resolve('deferred');
    }
    let probe = inFlightAccessChecks.get(filePath);
    if (!probe) {
        const nextProbe = access(filePath).then(
            (): 'exists' => 'exists',
            (): 'missing' => 'missing',
        );
        probe = nextProbe;
        inFlightAccessChecks.set(filePath, nextProbe);
        void nextProbe.finally(() => {
            if (inFlightAccessChecks.get(filePath) === nextProbe) {
                inFlightAccessChecks.delete(filePath);
            }
        });
    }
    return new Promise<TExternalOpenPathCheckResult>((resolveResult) => {
        let settled = false;
        const finish = (result: TExternalOpenPathCheckResult) => {
            if (settled) {
                return;
            }
            settled = true;
            clearTimeout(timer);
            resolveResult(result);
        };
        const timer = setTimeout(() => {
            finish('timed-out');
        }, remainingMs);
        timer.unref();
        void probe.then((result) => finish(result));
    });
}

async function checkPathsExistInOrder(
    paths: readonly string[],
    inFlightAccessChecks: Map<string, Promise<'exists' | 'missing'>>,
): Promise<TExternalOpenPathCheckResult[]> {
    const results = new Array<TExternalOpenPathCheckResult>(paths.length).fill('missing');
    const deadlineMs = Date.now() + EXTERNAL_OPEN_ACCESS_TIMEOUT_MS;
    const limit = Math.max(1, Math.min(paths.length, EXTERNAL_OPEN_EXISTENCE_CHECK_CONCURRENCY));
    let nextIndex = 0;

    async function runWorker() {
        for (;;) {
            const index = nextIndex;
            if (index >= paths.length) {
                return;
            }
            nextIndex += 1;
            results[index] = await checkExternalOpenPathExists(paths[index]!, deadlineMs, inFlightAccessChecks);
        }
    }

    await Promise.all(Array.from({ length: limit }, () => runWorker()));
    return results;
}

/**
 * A command-line argument is relative to the shell's working directory, which
 * is what `resolve` anchors to. Both platforms' rules must not be accepted at
 * once: on Windows a leading `/` is drive-relative rather than absolute, so
 * treating it as already-absolute would leave it unresolved.
 */
function normalizeExternalOpenPath(filePath: string) {
    return isAbsolute(filePath) ? filePath : resolve(filePath);
}

export function createMacOpenFileRouter(options: { logger: ILogger }) {
    const pendingPaths: string[] = [];
    let externalOpenManager: IExternalOpenManagerSink | null = null;

    function handleOpenFile(filePath: string) {
        const normalizedPath = filePath;
        if (!normalizedPath) {
            options.logger.warn('Ignoring empty macOS open-file path');
            return;
        }

        if (!isSupportedOpenPath(normalizedPath)) {
            options.logger.warn('Ignoring unsupported macOS open-file path', { normalizedPath });
            return;
        }

        if (!externalOpenManager) {
            pendingPaths.push(normalizedPath);
            options.logger.debug('Buffered macOS open-file path before external open manager initialization', { normalizedPath });
            return;
        }

        externalOpenManager.queueOpenRequest([normalizedPath]);
        externalOpenManager.requestMainWindowForExternalOpen();
    }

    function attachExternalOpenManager(manager: IExternalOpenManagerSink) {
        externalOpenManager = manager;

        if (pendingPaths.length === 0) {
            return;
        }

        const bufferedPaths = pendingPaths.splice(0, pendingPaths.length);
        options.logger.info('Flushing early macOS open-file paths', { pathCount: bufferedPaths.length });
        externalOpenManager.queueOpenRequest(bufferedPaths);
        externalOpenManager.requestMainWindowForExternalOpen();
    }

    return {
        attachExternalOpenManager,
        handleOpenFile,
    };
}

export function createExternalOpenManager(options: ICreateExternalOpenManagerOptions) {
    const pendingExternalOpenPaths: string[] = [];
    const pendingExternalOpenPathSet = new Set<string>();
    const timedOutCheckAttempts = new Map<string, number>();
    const inFlightAccessChecks = new Map<string, Promise<'exists' | 'missing'>>();
    let disposed = false;
    let flushPendingFilesTimer: ReturnType<typeof setTimeout> | null = null;
    let retryPendingFilesTimer: ReturnType<typeof setTimeout> | null = null;
    let batchPhase: TExternalOpenBatchPhase = { type: 'idle' };
    let externalOpenBootstrapReady = false;
    let ensureWindowForExternalOpenPromise: Promise<void> | null = null;
    let hasHandledInitialExternalOpenDispatch = false;
    let dispatchFailureCount = 0;
    let startupEmptyClaimGraceDeadlineMs: number | null = null;
    let startupEmptyClaimGraceTimer: ReturnType<typeof setTimeout> | null = null;
    let startupEmptyClaimGraceResolve: (() => void) | null = null;
    let startupEmptyClaimGracePromise: Promise<void> | null = null;
    let externalOpenDrainQueue: Promise<unknown> = Promise.resolve();

    function enqueueDrain<T>(operation: () => Promise<T>): Promise<T> {
        const task = externalOpenDrainQueue.then(operation, operation);
        externalOpenDrainQueue = task.then(
            () => undefined,
            () => undefined,
        );
        return task;
    }

    function collectSupportedPathsFromArgs(args: string[]) {
        return args.flatMap((arg) => {
            if (!arg || arg.startsWith('-') || (process.platform === 'win32' && arg.startsWith('/'))) {
                return [];
            }
            if (arg.startsWith('file://')) {
                try {
                    arg = fileURLToPath(arg);
                } catch {
                    return [];
                }
            }
            return isSupportedOpenPath(arg) ? [arg] : [];
        });
    }

    function normalizeOpenRequestPaths(paths: string[]) {
        return uniq(paths.filter((path) => path.length > 0).map(normalizeExternalOpenPath));
    }

    async function validateClaimedOpenPaths(paths: string[], source: string) {
        const normalizedPaths = normalizeOpenRequestPaths(paths);
        if (normalizedPaths.length === 0) {
            return {
                normalizedPaths,
                settledPaths: [] as string[],
                validPaths: [] as string[],
                timedOutPaths: [] as string[],
                deferredPaths: [] as string[],
            };
        }

        if (normalizedPaths.length > EXTERNAL_OPEN_PENDING_MAX_PATHS) {
            options.logger.warn('Ignoring external open batch over the path limit', {
                source,
                pathCount: normalizedPaths.length,
                maxPaths: EXTERNAL_OPEN_PENDING_MAX_PATHS,
            });
            return {
                normalizedPaths,
                settledPaths: normalizedPaths,
                validPaths: [] as string[],
                timedOutPaths: [] as string[],
                deferredPaths: [] as string[],
            };
        }

        const supportedFlags = normalizedPaths.map((normalizedPath) => isSupportedOpenPath(normalizedPath));
        const supportedPaths = normalizedPaths.filter((_, index) => supportedFlags[index]);
        const existenceResults = supportedPaths.length > 0 ? await checkPathsExistInOrder(supportedPaths, inFlightAccessChecks) : [];

        const settledPaths: string[] = [];
        const validPaths: string[] = [];
        const timedOutPaths: string[] = [];
        const deferredPaths: string[] = [];
        let supportedCursor = 0;
        for (let index = 0; index < normalizedPaths.length; index += 1) {
            const normalizedPath = normalizedPaths[index]!;
            if (!supportedFlags[index]) {
                options.logger.warn('Ignoring unsupported external open path', { source, normalizedPath });
                settledPaths.push(normalizedPath);
                continue;
            }
            const status = existenceResults[supportedCursor] ?? 'missing';
            supportedCursor += 1;
            if (status === 'deferred') {
                deferredPaths.push(normalizedPath);
                continue;
            }
            if (status === 'timed-out') {
                options.logger.warn('Timed out checking external open path availability; deferring retry', {
                    source,
                    normalizedPath,
                    timeoutMs: EXTERNAL_OPEN_ACCESS_TIMEOUT_MS,
                });
                timedOutPaths.push(normalizedPath);
                continue;
            }
            settledPaths.push(normalizedPath);
            if (status === 'missing') {
                options.logger.warn('Ignoring missing external open path', { source, normalizedPath });
                continue;
            }
            validPaths.push(normalizedPath);
        }
        return {
            normalizedPaths,
            settledPaths,
            validPaths,
            timedOutPaths,
            deferredPaths,
        };
    }

    function enqueueExternalOpenPath(normalizedPath: string) {
        let droppedCount = 0;

        if (pendingExternalOpenPathSet.has(normalizedPath)) {
            return {
                coalescedCount: 1,
                droppedCount,
                newPathCount: 0,
            };
        }

        pendingExternalOpenPaths.push(normalizedPath);
        pendingExternalOpenPathSet.add(normalizedPath);

        while (pendingExternalOpenPaths.length > EXTERNAL_OPEN_PENDING_MAX_PATHS) {
            const droppedPath = pendingExternalOpenPaths.shift();
            if (!droppedPath) {
                break;
            }
            pendingExternalOpenPathSet.delete(droppedPath);
            timedOutCheckAttempts.delete(droppedPath);
            droppedCount += 1;
        }

        return {
            coalescedCount: 0,
            droppedCount,
            newPathCount: 1,
        };
    }

    function queueOpenRequest(paths: string[]) {
        const normalizedPaths = normalizeOpenRequestPaths(paths);
        if (normalizedPaths.length === 0) {
            return;
        }

        let coalescedCount = 0;
        let droppedCount = 0;
        let newPathCount = 0;
        for (const normalizedPath of normalizedPaths) {
            const result = enqueueExternalOpenPath(normalizedPath);
            coalescedCount += result.coalescedCount;
            droppedCount += result.droppedCount;
            newPathCount += result.newPathCount;
        }

        if (coalescedCount > 0) {
            options.logger.debug('Coalesced duplicate external open paths', { coalescedCount });
        }
        if (droppedCount > 0) {
            options.logger.warn('External open queue exceeded its limit and dropped the oldest paths', {
                maxPaths: EXTERNAL_OPEN_PENDING_MAX_PATHS,
                droppedCount,
            });
        }

        finishStartupEmptyClaimGrace();
        if (externalOpenBootstrapReady && options.hasWindows()) {
            scheduleFlushPendingFiles(newPathCount);
        }
    }

    function getPendingPathsSnapshot() {
        return pendingExternalOpenPaths.slice();
    }

    function removePendingPaths(paths: string[]) {
        for (const path of paths) {
            const existingIndex = pendingExternalOpenPaths.indexOf(path);
            if (existingIndex >= 0) {
                pendingExternalOpenPaths.splice(existingIndex, 1);
            }
            pendingExternalOpenPathSet.delete(path);
            timedOutCheckAttempts.delete(path);
        }
    }

    function recordTimedOutPaths(paths: readonly string[]) {
        const exhaustedPaths: string[] = [];
        const retryablePaths: string[] = [];
        for (const path of paths) {
            const attempts = (timedOutCheckAttempts.get(path) ?? 0) + 1;
            if (attempts >= EXTERNAL_OPEN_MAX_TIMEOUT_RETRIES) {
                exhaustedPaths.push(path);
            } else {
                timedOutCheckAttempts.set(path, attempts);
                retryablePaths.push(path);
            }
        }
        if (exhaustedPaths.length > 0) {
            removePendingPaths(exhaustedPaths);
            options.logger.warn('Dropping external open paths after repeated availability check timeouts', {
                pathCount: exhaustedPaths.length,
                maxAttempts: EXTERNAL_OPEN_MAX_TIMEOUT_RETRIES,
            });
        }
        // Rotate timed-out paths behind unstarted/deferred paths so a stalled network
        // prefix cannot starve local files queued after it on the next pass.
        for (const path of retryablePaths) {
            const existingIndex = pendingExternalOpenPaths.indexOf(path);
            if (existingIndex >= 0) {
                pendingExternalOpenPaths.splice(existingIndex, 1);
                pendingExternalOpenPaths.push(path);
            }
        }
        return retryablePaths;
    }

    function finishStartupEmptyClaimGrace() {
        if (startupEmptyClaimGraceTimer) {
            clearTimeout(startupEmptyClaimGraceTimer);
            startupEmptyClaimGraceTimer = null;
        }

        const resolve = startupEmptyClaimGraceResolve;
        startupEmptyClaimGraceResolve = null;
        startupEmptyClaimGracePromise = null;
        resolve?.();
    }

    function markAppReady() {
        if (startupEmptyClaimGraceDeadlineMs !== null) {
            return;
        }
        startupEmptyClaimGraceDeadlineMs = performance.now() + EXTERNAL_OPEN_STARTUP_EMPTY_CLAIM_GRACE_MS;
    }

    function waitForStartupExternalOpenGraceIfEmpty() {
        if (pendingExternalOpenPaths.length > 0 || hasHandledInitialExternalOpenDispatch) {
            return Promise.resolve();
        }

        if (startupEmptyClaimGracePromise) {
            return startupEmptyClaimGracePromise;
        }

        const nowMs = performance.now();
        const deadlineMs = startupEmptyClaimGraceDeadlineMs ?? nowMs + EXTERNAL_OPEN_STARTUP_EMPTY_CLAIM_GRACE_MS;
        startupEmptyClaimGraceDeadlineMs = deadlineMs;
        const remainingMs = deadlineMs - nowMs;
        if (remainingMs <= 0) {
            return Promise.resolve();
        }

        startupEmptyClaimGracePromise = new Promise<void>((resolve) => {
            startupEmptyClaimGraceResolve = resolve;
            startupEmptyClaimGraceTimer = setTimeout(finishStartupEmptyClaimGrace, remainingMs);
            startupEmptyClaimGraceTimer.unref();
        });
        return startupEmptyClaimGracePromise;
    }

    async function claimPendingOpenPaths(claimOptions?: { shouldCommit?: () => boolean }) {
        await waitForStartupExternalOpenGraceIfEmpty();
        if (claimOptions?.shouldCommit && !claimOptions.shouldCommit()) {
            return [];
        }
        return enqueueDrain(async () => {
            if (claimOptions?.shouldCommit && !claimOptions.shouldCommit()) {
                return [];
            }
            const snapshot = getPendingPathsSnapshot();
            if (snapshot.length === 0) {
                clearRetryPendingFilesTimer();
                return [];
            }
            const validation = await validateClaimedOpenPaths(snapshot, 'startup claim');
            if (disposed || (claimOptions?.shouldCommit && !claimOptions.shouldCommit())) {
                return [];
            }
            const paths = validation.validPaths;
            removePendingPaths(validation.settledPaths);
            if (paths.length === 0) {
                if (validation.timedOutPaths.length === 0 && validation.deferredPaths.length === 0) {
                    clearRetryPendingFilesTimer();
                } else if (validation.timedOutPaths.length > 0) {
                    recordTimedOutPaths(validation.timedOutPaths);
                }
                return [];
            }

            hasHandledInitialExternalOpenDispatch = true;
            if (validation.timedOutPaths.length > 0) {
                recordTimedOutPaths(validation.timedOutPaths);
            }
            if (pendingExternalOpenPaths.length === 0) {
                clearTimers();
            }
            options.logStartupPhase(`Claimed external file open batch (${paths.length} path(s))`);
            return paths;
        });
    }

    function acknowledgeClaimedOpenPaths(failedPaths: string[]) {
        const normalizedPaths = normalizeOpenRequestPaths(failedPaths);
        if (normalizedPaths.length === 0) {
            return;
        }
        if (normalizedPaths.length > EXTERNAL_OPEN_PENDING_MAX_PATHS) {
            options.logger.warn('Ignoring external open batch over the path limit', {
                source: 'startup acknowledgement',
                pathCount: normalizedPaths.length,
                maxPaths: EXTERNAL_OPEN_PENDING_MAX_PATHS,
            });
            return;
        }
        const normalizedFailedPaths: string[] = [];
        for (const normalizedPath of normalizedPaths) {
            if (!isSupportedOpenPath(normalizedPath)) {
                options.logger.warn('Ignoring unsupported external open path', {
                    source: 'startup acknowledgement',
                    normalizedPath,
                });
                continue;
            }
            normalizedFailedPaths.push(normalizedPath);
        }
        if (normalizedFailedPaths.length === 0) {
            return;
        }

        for (const path of normalizedFailedPaths) {
            enqueueExternalOpenPath(path);
        }
        scheduleFlushPendingFiles();
        options.logger.warn('Requeued failed startup external open paths', { pathCount: normalizedFailedPaths.length });
    }

    function queueOpenRequestFromArgs(args: string[], workingDirectory: string) {
        const parsedPaths = collectSupportedPathsFromArgs(args).map((filePath) => resolve(workingDirectory, filePath));
        if (parsedPaths.length > 0) {
            options.logger.info('Parsed external open paths', { pathCount: parsedPaths.length, paths: parsedPaths });
        }
        queueOpenRequest(parsedPaths);
    }

    function clearRetryPendingFilesTimer() {
        if (!retryPendingFilesTimer) {
            return;
        }

        clearTimeout(retryPendingFilesTimer);
        retryPendingFilesTimer = null;
    }

    function scheduleRetryPendingFiles() {
        if (disposed || retryPendingFilesTimer) {
            return;
        }

        retryPendingFilesTimer = setTimeout(() => {
            retryPendingFilesTimer = null;
            flushPendingFiles();
        }, EXTERNAL_OPEN_RETRY_DISPATCH_MS);
        retryPendingFilesTimer.unref();
    }

    async function ensureMainWindowForExternalOpen() {
        if (!externalOpenBootstrapReady) {
            return;
        }

        if (!options.hasWindows()) {
            options.logger.info('External open requested without active windows; creating main window');
            await options.createWindow();
            options.logStartupPhase('Main window creation requested by external open');
        }

        options.focusMainWindow();
        scheduleFlushPendingFiles();
    }

    function requestMainWindowForExternalOpen() {
        if (ensureWindowForExternalOpenPromise) {
            return;
        }

        ensureWindowForExternalOpenPromise = (async () => {
            try {
                await ensureMainWindowForExternalOpen();
            } catch (error) {
                options.logger.error(
                    'Failed to prepare window for external open',
                    {
                        code: 'MAIN_EXTERNAL_OPEN_FAILED',
                        cause: error,
                    },
                    { errorMessage: getErrorMessage(error) },
                );
            } finally {
                ensureWindowForExternalOpenPromise = null;
            }
        })();
    }

    function flushPendingFiles() {
        if (flushPendingFilesTimer) {
            clearTimeout(flushPendingFilesTimer);
            flushPendingFilesTimer = null;
        }
        batchPhase = { type: 'idle' };

        if (disposed || pendingExternalOpenPaths.length === 0) {
            clearRetryPendingFilesTimer();
            return;
        }

        // Queued paths wait for the renderer-ready handler, which flushes them.
        if (!options.isMainWindowRendererReady()) {
            return;
        }

        clearRetryPendingFilesTimer();
        void enqueueDrain(async () => {
            if (disposed || pendingExternalOpenPaths.length === 0) {
                clearRetryPendingFilesTimer();
                return;
            }
            if (!options.isMainWindowRendererReady()) {
                return;
            }

            const validation = await validateClaimedOpenPaths(getPendingPathsSnapshot(), 'dispatch');
            if (disposed || !options.isMainWindowRendererReady()) {
                return;
            }
            const paths = validation.validPaths;
            if (paths.length === 0) {
                dispatchFailureCount = 0;
                removePendingPaths(validation.settledPaths);
                const retryableTimedOut = validation.timedOutPaths.length > 0 ? recordTimedOutPaths(validation.timedOutPaths) : [];
                if ((retryableTimedOut.length > 0 || validation.deferredPaths.length > 0) && pendingExternalOpenPaths.length > 0) {
                    scheduleRetryPendingFiles();
                }
                return;
            }

            options.logger.info('Flushing batched external open paths', { pathCount: paths.length });
            const dispatched = options.dispatchOpenPaths(paths);
            if (!dispatched) {
                dispatchFailureCount += 1;
                if (dispatchFailureCount >= EXTERNAL_OPEN_MAX_DISPATCH_FAILURES) {
                    removePendingPaths(validation.settledPaths);
                    options.logger.warn('Dropping queued external open paths after repeated dispatch failures', {
                        dispatchFailureCount,
                        pathCount: validation.settledPaths.length,
                    });
                    dispatchFailureCount = 0;
                    const retryableTimedOut = validation.timedOutPaths.length > 0 ? recordTimedOutPaths(validation.timedOutPaths) : [];
                    if ((retryableTimedOut.length > 0 || validation.deferredPaths.length > 0) && pendingExternalOpenPaths.length > 0) {
                        scheduleRetryPendingFiles();
                    }
                    return;
                }

                options.logger.warn('External open dispatch could not reach the renderer; keeping paths queued for retry');
                scheduleRetryPendingFiles();
                return;
            }

            dispatchFailureCount = 0;
            removePendingPaths(validation.settledPaths);
            options.logStartupPhase(`Dispatched external file open batch (${paths.length} path(s))`);

            const retryableTimedOut = validation.timedOutPaths.length > 0 ? recordTimedOutPaths(validation.timedOutPaths) : [];
            if ((retryableTimedOut.length > 0 || validation.deferredPaths.length > 0) && pendingExternalOpenPaths.length > 0) {
                scheduleRetryPendingFiles();
                return;
            }

            if (pendingExternalOpenPaths.length > 0 && options.isMainWindowRendererReady() && !flushPendingFilesTimer) {
                scheduleFlushPendingFiles(pendingExternalOpenPaths.length);
            }
        });
    }

    function armBatchTimer(windowMs: number) {
        if (batchPhase.type === 'idle') {
            return;
        }

        const remainingMs = batchPhase.deadline - Date.now();
        if (remainingMs <= 0) {
            flushPendingFiles();
            return;
        }

        if (flushPendingFilesTimer) {
            clearTimeout(flushPendingFilesTimer);
        }

        flushPendingFilesTimer = setTimeout(flushPendingFiles, Math.min(windowMs, remainingMs));
        flushPendingFilesTimer.unref();
    }

    function scheduleFlushPendingFiles(newPathCount = 0) {
        if (disposed || pendingExternalOpenPaths.length === 0) {
            clearRetryPendingFilesTimer();
            return;
        }

        if (!options.isMainWindowRendererReady()) {
            return;
        }

        if (!hasHandledInitialExternalOpenDispatch) {
            hasHandledInitialExternalOpenDispatch = true;
            flushPendingFiles();
            return;
        }

        clearRetryPendingFilesTimer();

        if (batchPhase.type === 'idle') {
            const deadline = Date.now() + EXTERNAL_OPEN_MAX_BATCH_WAIT_MS;
            if (pendingExternalOpenPaths.length === 1) {
                batchPhase = {
                    type: 'singleton',
                    deadline,
                };
                armBatchTimer(EXTERNAL_OPEN_SINGLETON_BATCH_WINDOW_MS);
            } else {
                batchPhase = {
                    type: 'multi-path',
                    deadline,
                };
                armBatchTimer(EXTERNAL_OPEN_MULTI_PATH_BATCH_WINDOW_MS);
            }
            return;
        }

        if (newPathCount === 0) {
            return;
        }

        if (batchPhase.type === 'singleton') {
            batchPhase = {
                type: 'multi-path',
                deadline: batchPhase.deadline,
            };
        }
        armBatchTimer(EXTERNAL_OPEN_MULTI_PATH_BATCH_WINDOW_MS);
    }

    function clearTimers() {
        if (flushPendingFilesTimer) {
            clearTimeout(flushPendingFilesTimer);
            flushPendingFilesTimer = null;
        }
        clearRetryPendingFilesTimer();
        finishStartupEmptyClaimGrace();
        batchPhase = { type: 'idle' };
    }

    function dispose() {
        disposed = true;
        clearTimers();
    }

    return {
        clearTimers,
        dispose,
        isSupportedFile: isSupportedOpenPath,
        markAppReady,
        markBootstrapReady() {
            externalOpenBootstrapReady = true;
        },
        queueOpenRequest,
        queueOpenRequestFromArgs,
        claimPendingOpenPaths,
        acknowledgeClaimedOpenPaths,
        requestMainWindowForExternalOpen,
        scheduleFlushPendingFiles,
    };
}
