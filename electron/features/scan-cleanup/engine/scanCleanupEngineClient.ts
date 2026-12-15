import { randomBytes } from 'node:crypto';
import { existsSync } from 'node:fs';
import { lstat, mkdir, open, readFile, realpath, rename, rm, stat, unlink } from 'node:fs/promises';
import { basename, dirname, join, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';
import { resolveEngineHostRetention } from '@contracts/hostResourceProfile';
import { isErrnoException, isRecord } from '@contracts/runtimeGuards';
import type { ISystemMemoryInfo } from '@contracts/systemPlatformFeature';
import { SCAN_CLEANUP_IPC_PREFIX } from '@evb/scan-cleanup/core/scratchCleanup';
import { readRasterImageMetadataByRangeAsync } from '@pdf-core/rasterImageMetadata';
import { WORKER_BUNDLES_BY_ID, type TWorkerBundleId } from '@electron-worker-bundles/electronWorkerBundles.js';
import { runWithAdmittedExecutionTimeout } from '@electron/native-tools/pdfImageCombineBudget';
import {
    getActiveJobBrokerLease,
    mainJobBroker,
    type IJobBrokerLease,
    type IJobBrokerParkedMemory,
    type IJobBrokerRunContext,
    type JobBroker,
    type TTerminationProofSink,
} from '@electron/resources/jobBroker';
import { getConfiguredHostTotalRamBytes, onHostMemoryPressureChange } from '@electron/resources/hostMemoryPressureMonitor';
import { readSystemMemoryInfo } from '@electron/resources/systemMemoryInfo';
import { abortErrorFromSignal, isAbortError, raceWithAbortSignal } from '@electron/utils/abort';
import { getAppTempDir, getAppTempDirPath } from '@electron/utils/appTempDir';
import { createLogger } from '@electron/utils/createLogger';
import {
    getDesktopEngineFamilyIdleSnapshot,
    holdDesktopEngineFamilyKeepalive,
    notifyDesktopEngineFamilyLaneIdle,
    openDesktopEngineLane,
    registerDesktopEngineFamilyIdleLanePolicy,
    type IDesktopEngineHostControllerIdleSnapshot,
    type IDesktopEngineLane,
    type IOpenDesktopEngineLaneOptions,
} from '@electron/utils/desktopEngineHostClient';
import type { IDesktopEngineLaneStartDescriptor } from '@electron/utils/desktopEngineHostProtocol';
import { getErrorMessage } from '@electron/utils/error';
import { getUnprovenNativeTerminationDetail, markUnprovenNativeTermination } from '@electron/utils/nativeTerminationProof';
import { resolveUnpackedWorkerPath } from '@electron/utils/workerTask';
import {
    isWasmIntegrityError,
    readExpectedDesktopWasmSha256,
    readWasmFileIdentity,
    WasmIntegrityError,
} from '@node-runtime/verifiedWasmLoader';
import {
    assertScanCleanupEngineLinearMemoryWithinBound,
    decideScanCleanupEngineWorkerRecycling,
    estimateScanCleanupEnginePageResidentBytes,
    SCAN_CLEANUP_ENGINE_HIGH_WATER_LINEAR_MEMORY_BYTES,
    SCAN_CLEANUP_ENGINE_MAX_THREADS,
    SCAN_CLEANUP_ENGINE_THREAD_RESIDENT_BYTES,
} from '@electron/features/scan-cleanup/engine/scanCleanupEngineBudget';
import {
    getScanCleanupEngineIdentity,
    isPackagedElectronRuntime,
    resolveScanCleanupSingleWasmPath,
    resolveScanCleanupThreadsWasmPath,
} from '@electron/features/scan-cleanup/engine/scanCleanupEngineModule';
import {
    createScanCleanupEnginePartialPath,
    decodeScanCleanupEngineHostReply,
    isScanCleanupEngineError,
    SCAN_CLEANUP_ENGINE_IPC_INLINE_JSON_MAX_CHARS,
    SCAN_CLEANUP_ENGINE_MAX_REPORT_BYTES,
    ScanCleanupEngineError,
    type IScanCleanupEngineHostCallMessage,
    type IScanCleanupEngineProgress,
    type IScanCleanupEngineRequest,
    type IScanCleanupEngineResult,
    type IScanCleanupEngineSpilledReportPayload,
    type IScanCleanupEngineThreadedLaneWorkerData,
    type IScanCleanupEngineWireResult,
    type TScanCleanupEngineAttachmentRole,
    type TScanCleanupEngineErrorCode,
    type TScanCleanupEngineVariant,
} from '@electron/features/scan-cleanup/engine/scanCleanupEngineProtocol';

export { getScanCleanupEngineIdentity };

const logger = createLogger('scan-cleanup-engine-client');
const moduleDir = dirname(fileURLToPath(import.meta.url));
const LAYERED_FINAL_ROLES = new Set(['background', 'foreground-mask', 'foreground-alpha', 'picture-mask', 'tone-preservation-alpha']);
const NON_RASTER_ATTACHMENT_ROLES = new Set<TScanCleanupEngineAttachmentRole>(['detail-base-metadata']);
const PRIMARY_RASTER_ATTACHMENT_ROLES = new Set<TScanCleanupEngineAttachmentRole>(['input']);
const SCAN_CLEANUP_ENGINE_ERROR_CODES = new Set<TScanCleanupEngineErrorCode>([
    'ENGINE_UNAVAILABLE',
    'ENGINE_MEMORY_BOUND',
    'ENGINE_FAILED',
    'ENGINE_TIMEOUT',
    'ENGINE_INVALID_REQUEST',
    'ENGINE_INVALID_RESULT',
]);
const UNPROVEN_TERMINATION_DETAIL = 'Scan-cleanup engine worker termination could not be confirmed';

export interface IScanCleanupEngineCallOptions {
    brokerRun: IJobBrokerRunContext;
    cpuTokens: number;
    exclusivePage: boolean;
    signal: AbortSignal;
    timeoutMs?: number;
    onProgress?: (progress: IScanCleanupEngineProgress) => void;
    /**
     * Evaluated when the call completes to determine whether another page/call
     * in the current cleanup chunk can reuse this warm worker. Defaults to
     * `true` inside an open session.
     */
    hasMoreWorkInChunk?: () => boolean;
    /**
     * Invoked right after the call is admitted to an engine lease slot (for
     * accurate remaining-chunk accounting when multiple JS tasks queue for one slot).
     */
    onSlotAdmitted?: () => void;
    /**
     * Resident memory reserved by overlapping raster producers sharing the
     * same broker lease (0 when stages are serialized).
     */
    reservedProducerResidentBytes?: number;
    /**
     * When `true` on a non-exclusive multi-page call whose manifest dispatch is
     * memory-bounded to 1 in-flight page, admits Rayon Host B (`threads >= 2`)
     * if and only if the attachment-derived per-page charge plus producer
     * reserve, retained/retiring groups, and per-thread K7 charge fit within
     * the active broker lease's resident memory budget.
     */
    allowThreadedInSingleFlightBand?: boolean;
    /**
     * When `true`, allows borrowing and returning a warm scan-cleanup lane from
     * the broker-scoped idle pool across short-lived leases (used by desktop
     * OCR preprocessing and ML analysis). Retained WASM linear memory stays
     * charged to `JobBroker` as standalone parked memory while idle, lanes over
     * the 256 MiB high-water cap are recycled immediately, idle lanes expire
     * after TTL or under broker/host memory pressure, and
     * `withScanCleanupWarmPoolSession` / `shutdownScanCleanupEngineClient`
     * drain all idle lanes with exit proof.
     */
    reuseWarmPool?: boolean;
}

/**
 * D04 selection rule: use Rayon Host B (`variant: 'threads'`) with
 * `min(cpuTokens, 4)` threads when and only when `exclusivePage === true`
 * and `cpuTokens >= 2`; otherwise use Host A (`variant: 'single'`).
 */
export function selectScanCleanupEngineVariant(options: { exclusivePage: boolean; cpuTokens: number }): {
    variant: TScanCleanupEngineVariant;
    threads: number;
} {
    const normalizedCpuTokens = Number.isFinite(options.cpuTokens) ? Math.floor(options.cpuTokens) : 1;
    if (options.exclusivePage === true && normalizedCpuTokens >= 2) {
        return {
            variant: 'threads',
            threads: Math.min(normalizedCpuTokens, SCAN_CLEANUP_ENGINE_MAX_THREADS),
        };
    }
    return {
        variant: 'single',
        threads: 1,
    };
}

interface IManagedEngineGroup {
    laneId: string;
    broker: JobBroker;
    activeLease: IJobBrokerLease;
    leaseState: ILeaseState;
    slotCost: number;
    variant: TScanCleanupEngineVariant;
    threads: number;
    lane: IDesktopEngineLane;
    wasmPath: string;
    wasmFileIdentity: string;
    moduleSha256: string;
    faultReason: string | null;
    faulted: boolean;
    retireForMemoryPressure: boolean;
    retainedResidentBytes: number;
    parkedMemory: IJobBrokerParkedMemory | null;
    inWarmPool: boolean;
    idleTimer: NodeJS.Timeout | null;
    busy: boolean;
    ending: boolean;
    exited: boolean;
    unprovenTermination: boolean;
    exitProof: Promise<boolean>;
    registeredProofSinks: WeakSet<TTerminationProofSink>;
    teardownResult: { terminationAttempt: Promise<boolean>; exitProof: Promise<boolean> } | null;
}

interface ILeaseSlotWaiter {
    requestedCpuTokens: number;
    slotCost: number;
    grant: () => void;
    reject: (error: Error) => void;
    signal: AbortSignal;
    onAbort: () => void;
}

interface ILeaseState {
    groups: Set<IManagedEngineGroup>;
    retiringGroups: Set<IManagedEngineGroup>;
    sessionDepth: number;
    activeSlots: number;
    slotWaiters: ILeaseSlotWaiter[];
}

interface IFileIdentity {
    dev: bigint;
    ino: bigint;
}

interface IInputAttachmentIdentity {
    resolvedPath: string;
    realPath: string | null;
    canonicalParentPath: string | null;
    statId: IFileIdentity;
    lstatId: IFileIdentity | null;
}

interface ICallDestinationOwnership {
    destinationPath: string;
    partialPath: string;
    partialPreExisted: boolean;
}

interface ISpillRootState {
    appTempDir: string;
    dirPath: string;
    createdByMain: boolean;
    mayExistOnDisk: boolean;
    activeCalls: number;
    unprovenCalls: number;
    retired: boolean;
    pendingCallCleanups: Set<Promise<void>>;
    removalPromise: Promise<void> | null;
}

interface ICallIpcSpillPaths {
    root: ISpillRootState;
    requestJsonPath: string | null;
    reportStagePath: string;
    cleanedUp: boolean;
    finishLifecycle: () => void;
}

export type TScanCleanupEngineLaneOpener = (
    start: IDesktopEngineLaneStartDescriptor,
    options?: IOpenDesktopEngineLaneOptions,
) => IDesktopEngineLane;

export interface IScanCleanupEngineThreadsTestOptions {
    forceThreads?: number;
    maximumMemoryPages?: number;
}

let nextCallId = 1;
let nextLaneId = 1;
// Bumped synchronously at shutdown so a call whose startup settles late never enters execution.
let shutdownGeneration = 0;
let totalWorkersSpawned = 0;
let totalWorkersRecycled = 0;
const allLiveGroups = new Set<IManagedEngineGroup>();
const warmPoolGroups = new Set<IManagedEngineGroup>();
const warmPoolSessionDepthByBroker = new Map<JobBroker, number>();
const leaseStates = new WeakMap<IJobBrokerLease, ILeaseState>();
const brokerMemoryReclaimers = new Map<JobBroker, () => void>();
let unregisterHostMemoryPressureListener: (() => void) | null = null;
let unregisterFamilyIdleLanePolicy: (() => void) | null = null;
let activeSpillRoot: ISpillRootState | null = null;

export function resolveScanCleanupWarmPoolIdleTtlMs(totalRamBytes = getConfiguredHostTotalRamBytes()): number {
    return resolveEngineHostRetention(totalRamBytes).warmPoolIdleTtlMs;
}
let laneOpenerOverride: TScanCleanupEngineLaneOpener | null = null;
let threadsTestOptionsOverride: IScanCleanupEngineThreadsTestOptions | null = null;
let systemMemoryInfoReaderOverride: (() => ISystemMemoryInfo | null) | null = null;

function readCurrentSystemMemoryInfo(): ISystemMemoryInfo | null {
    return systemMemoryInfoReaderOverride !== null ? systemMemoryInfoReaderOverride() : readSystemMemoryInfo();
}

function releaseGroupParkedMemory(group: IManagedEngineGroup): void {
    const parked = group.parkedMemory;
    group.parkedMemory = null;
    group.retainedResidentBytes = 0;
    if (parked !== null && parked.live) {
        parked.release();
        group.broker.recheck();
    }
}

function attachGroupWarmMemory(
    group: IManagedEngineGroup,
    broker: JobBroker,
    activeLease: IJobBrokerLease,
    coveredBudgetBytes: number,
    retainedResidentBytes: number,
): IJobBrokerParkedMemory | null {
    if (!broker.isRunningLease(activeLease)) {
        return null;
    }
    const clampedCoveredBudget = Math.max(0, Math.min(activeLease.resources.estimatedResidentBytes, Math.floor(coveredBudgetBytes)));
    const normalizedBytes = Math.max(0, Math.ceil(retainedResidentBytes));
    const existing = group.parkedMemory?.live ? group.parkedMemory : undefined;
    const attached = broker.attachLaneMemory(activeLease, {
        laneId: group.laneId,
        coveredBudgetBytes: clampedCoveredBudget,
        bytes: normalizedBytes,
        ...(existing === undefined ? {} : { parked: existing }),
    });
    group.parkedMemory = attached;
    group.retainedResidentBytes = normalizedBytes;
    return attached;
}

function clearGroupIdleTimer(group: IManagedEngineGroup): void {
    if (group.idleTimer !== null) {
        clearTimeout(group.idleTimer);
        group.idleTimer = null;
    }
}

function removeGroupFromWarmPool(group: IManagedEngineGroup): void {
    clearGroupIdleTimer(group);
    group.inWarmPool = false;
    warmPoolGroups.delete(group);
}

function retireWarmPoolGroup(group: IManagedEngineGroup): void {
    if (!group.inWarmPool || group.busy || group.ending) {
        return;
    }
    removeGroupFromWarmPool(group);
    void endManagedGroup(group);
}

function evictAllWarmPoolGroups(broker?: JobBroker): void {
    for (const group of [...warmPoolGroups]) {
        if (broker !== undefined && group.broker !== broker) {
            continue;
        }
        group.retireForMemoryPressure = true;
        retireWarmPoolGroup(group);
    }
}

function ensureHostMemoryPressureListener(): void {
    if (unregisterHostMemoryPressureListener !== null) {
        return;
    }
    unregisterHostMemoryPressureListener = onHostMemoryPressureChange((level) => {
        if (level === 'moderate' || level === 'critical') {
            evictAllWarmPoolGroups();
        }
    });
}

function ensureFamilyIdleLanePolicy(): void {
    if (unregisterFamilyIdleLanePolicy !== null) {
        return;
    }
    unregisterFamilyIdleLanePolicy = registerDesktopEngineFamilyIdleLanePolicy('scan-cleanup', {
        hasProtectedLanes: () => {
            if (warmPoolSessionDepthByBroker.size > 0) {
                return true;
            }
            for (const group of allLiveGroups) {
                if (group.busy || !group.inWarmPool) {
                    return true;
                }
            }
            return false;
        },
        hasReclaimableIdleLanes: () => {
            for (const group of warmPoolGroups) {
                if (!group.busy && !group.ending && (warmPoolSessionDepthByBroker.get(group.broker) ?? 0) === 0) {
                    return true;
                }
            }
            return false;
        },
        reclaimIdleLanes: () => {
            for (const group of [...warmPoolGroups]) {
                if (group.busy || group.ending || (warmPoolSessionDepthByBroker.get(group.broker) ?? 0) > 0) {
                    continue;
                }
                retireWarmPoolGroup(group);
            }
        },
    });
}

function parkGroupInWarmPool(group: IManagedEngineGroup): void {
    ensureHostMemoryPressureListener();
    ensureFamilyIdleLanePolicy();
    group.leaseState.groups.delete(group);
    group.busy = false;
    if (group.ending || group.faulted || group.exited || group.lane.exited || group.retireForMemoryPressure) {
        void endManagedGroup(group);
        return;
    }
    const maxWarmLanes = Math.max(1, group.broker.getSnapshot().capacity.cpuTokens);
    const sameBrokerWarm: IManagedEngineGroup[] = [];
    for (const candidate of warmPoolGroups) {
        if (candidate.broker === group.broker) {
            sameBrokerWarm.push(candidate);
        }
    }
    while (sameBrokerWarm.length >= maxWarmLanes) {
        const oldest = sameBrokerWarm.shift();
        if (oldest !== undefined) {
            retireWarmPoolGroup(oldest);
        }
    }
    group.inWarmPool = true;
    warmPoolGroups.add(group);
    clearGroupIdleTimer(group);
    const timer = setTimeout(() => {
        retireWarmPoolGroup(group);
    }, resolveScanCleanupWarmPoolIdleTtlMs());
    timer.unref?.();
    group.idleTimer = timer;
    notifyDesktopEngineFamilyLaneIdle('scan-cleanup');
}

function retireIdleManagedGroup(group: IManagedEngineGroup): void {
    if (group.busy || group.ending) {
        return;
    }
    if (group.inWarmPool) {
        retireWarmPoolGroup(group);
        return;
    }
    if (group.exited || group.lane.exited) {
        void endManagedGroup(group, group.leaseState);
        return;
    }
    // Charge the retiring lane against the lease's slot budget until worker exit
    // is proven so no replacement lane spawns ahead of termination/escalation.
    const heldSlotCost = group.slotCost;
    group.leaseState.activeSlots += heldSlotCost;
    const { exitProof } = endManagedGroup(group, group.leaseState);
    void exitProof.finally(() => {
        releaseLeaseSlot(group.leaseState, group.activeLease, heldSlotCost);
    });
}

function handleBrokerMemoryPressure(broker: JobBroker): void {
    for (const group of [...allLiveGroups]) {
        if (group.broker !== broker) {
            continue;
        }
        group.retireForMemoryPressure = true;
        retireIdleManagedGroup(group);
    }
}

function ensureBrokerMemoryReclaimer(broker: JobBroker): void {
    if (brokerMemoryReclaimers.has(broker)) {
        return;
    }
    const unregister = broker.registerMemoryReclaimer(() => {
        handleBrokerMemoryPressure(broker);
    });
    brokerMemoryReclaimers.set(broker, unregister);
}

function openScanCleanupLane(start: IDesktopEngineLaneStartDescriptor, options?: IOpenDesktopEngineLaneOptions): IDesktopEngineLane {
    if (laneOpenerOverride !== null) {
        return laneOpenerOverride(start, options);
    }
    return openDesktopEngineLane('scan-cleanup', start, options);
}

/**
 * Acquires a ref-counted keepalive hold for the shared Scan Cleanup engine
 * utility process. Suppresses only the empty-host idle timer while held;
 * memory pressure, cross-family idle caps, and shutdown still reclaim it.
 */
export function holdScanCleanupEngineHostKeepalive(): () => void {
    return holdDesktopEngineFamilyKeepalive('scan-cleanup');
}

/** Returns a read-only idle and keepalive-hold snapshot for the shared Scan Cleanup engine host. */
export function getScanCleanupEngineHostIdleSnapshot(): IDesktopEngineHostControllerIdleSnapshot {
    return getDesktopEngineFamilyIdleSnapshot('scan-cleanup');
}

function isScanCleanupEngineErrorCode(value: unknown): value is TScanCleanupEngineErrorCode {
    return typeof value === 'string' && SCAN_CLEANUP_ENGINE_ERROR_CODES.has(value as TScanCleanupEngineErrorCode);
}

function toScanCleanupEngineError(error: unknown, fallbackCode: TScanCleanupEngineErrorCode): Error {
    if (isAbortError(error) || isWasmIntegrityError(error) || isScanCleanupEngineError(error)) {
        return error as Error;
    }
    const unprovenDetail = getUnprovenNativeTerminationDetail(error);
    let code = fallbackCode;
    if (error instanceof Error && error.name === 'ScanCleanupEngineError') {
        const rawCode: unknown = Reflect.get(error, 'code');
        if (isScanCleanupEngineErrorCode(rawCode)) {
            code = rawCode;
        }
    }
    const wrapped = new ScanCleanupEngineError(code, getErrorMessage(error), { cause: error });
    return unprovenDetail !== undefined ? markUnprovenNativeTermination(wrapped, unprovenDetail) : wrapped;
}

function resolveScanCleanupWorkerBundlePath(bundleId: TWorkerBundleId): string | null {
    const fileName = WORKER_BUNDLES_BY_ID[bundleId].fileName;
    const primary = resolveUnpackedWorkerPath(moduleDir, fileName);
    if (existsSync(primary)) {
        return primary;
    }
    if (isPackagedElectronRuntime(moduleDir)) {
        return null;
    }
    const candidates = [join(process.cwd(), 'dist-electron', fileName), join(moduleDir, '..', '..', '..', '..', 'dist-electron', fileName)];
    return candidates.find((candidate) => existsSync(candidate)) ?? null;
}

function parseJbig2PdfDimensions(buf: Buffer, len: number): { width: number; height: number } | null {
    // Matches `native/jbig2-codec/src/segments.rs::decode`:
    // Segment 0 is Page Information (type 48, page 1, data length 19, 0 referred segments),
    // with 4-byte BE width and height at data offsets 0..8.
    if (len < 19) {
        return null;
    }
    const segNumber = buf.readUInt32BE(0);
    const flags = buf[4]!;
    const segmentType = flags & 0x3f;
    const longPageAssociation = (flags & 0x40) !== 0;
    const referredCount = buf[5]! >> 5;
    if (segNumber !== 0 || segmentType !== 48 || referredCount !== 0) {
        return null;
    }
    let pos = 6;
    if (pos + (longPageAssociation ? 4 : 1) + 4 > len) {
        return null;
    }
    const page = longPageAssociation ? buf.readUInt32BE(pos) : buf[pos]!;
    pos += longPageAssociation ? 4 : 1;
    if (page !== 1) {
        return null;
    }
    const dataLength = buf.readUInt32BE(pos);
    pos += 4;
    if (dataLength !== 19 || pos + 8 > len) {
        return null;
    }
    const width = buf.readUInt32BE(pos);
    const height = buf.readUInt32BE(pos + 4);
    if (width <= 0 || height <= 0) {
        return null;
    }
    return { width, height };
}

async function probeRasterAttachmentPixelCount(path: string, fileSize: number): Promise<number | null> {
    const handle = await open(path, 'r');
    try {
        const read = async (offset: number, length: number) => {
            const bytes = Buffer.alloc(length);
            const { bytesRead } = await handle.read(bytes, 0, length, offset);
            return bytes.subarray(0, bytesRead);
        };
        const jbig2Header = await read(0, 64);
        const dimensions =
            (await readRasterImageMetadataByRangeAsync(fileSize, read)) ?? parseJbig2PdfDimensions(jbig2Header, jbig2Header.length);
        if (dimensions === null) {
            return null;
        }
        const pixelCount = dimensions.width * dimensions.height;
        return Number.isSafeInteger(pixelCount) && pixelCount > 0 ? pixelCount : null;
    } catch {
        return null;
    } finally {
        await handle.close();
    }
}

/**
 * Probes a raster file's pixel count (`width * height`) from its header
 * (Netpbm P4/P5/P6 with `#` comments, PNG IHDR, JPEG SOF, or classic/BigTIFF IFD0)
 * without decoding pixel bodies. Returns `null` if the file cannot be read or
 * its header cannot be established.
 */
export async function probeScanCleanupRasterPixelCount(path: string): Promise<number | null> {
    try {
        const info = await stat(path);
        if (!info.isFile() || !Number.isSafeInteger(info.size) || info.size <= 0) {
            return null;
        }
        return await probeRasterAttachmentPixelCount(path, info.size);
    } catch {
        return null;
    }
}

function sameFileIdentity(left: IFileIdentity | null, right: IFileIdentity | null): boolean {
    if (left === null || right === null) {
        return false;
    }
    if (left.dev === 0n && left.ino === 0n) {
        return false;
    }
    return left.dev === right.dev && left.ino === right.ino;
}

async function tryRealpath(filePath: string): Promise<string | null> {
    try {
        return await realpath(filePath);
    } catch {
        return null;
    }
}

async function tryLstatIdentity(filePath: string): Promise<{ id: IFileIdentity; isSymlink: boolean } | null> {
    try {
        const st = await lstat(filePath, { bigint: true });
        return {
            id: { dev: st.dev, ino: st.ino },
            isSymlink: st.isSymbolicLink(),
        };
    } catch {
        return null;
    }
}

async function validateOutputPathDoesNotAliasInputs(candidatePath: string, inputs: readonly IInputAttachmentIdentity[]): Promise<void> {
    const candidateLstat = await tryLstatIdentity(candidatePath);
    if (candidateLstat?.isSymlink) {
        throw new ScanCleanupEngineError(
            'ENGINE_INVALID_REQUEST',
            `Scan-cleanup output destination cannot be a symbolic link: ${candidatePath}`,
        );
    }
    if (inputs.length === 0) {
        return;
    }
    const resolvedCandidate = resolve(candidatePath);
    const parentReal = await tryRealpath(dirname(candidatePath));
    const canonicalParentCandidate = parentReal === null ? null : join(parentReal, basename(candidatePath));
    const candidateStat = candidateLstat?.id ?? null;
    const candidateReal = candidateLstat !== null ? await tryRealpath(candidatePath) : null;

    for (const input of inputs) {
        const pathAlias =
            resolvedCandidate === input.resolvedPath ||
            (input.realPath !== null &&
                (resolvedCandidate === input.realPath ||
                    canonicalParentCandidate === input.realPath ||
                    candidateReal === input.realPath)) ||
            (input.canonicalParentPath !== null &&
                (resolvedCandidate === input.canonicalParentPath || canonicalParentCandidate === input.canonicalParentPath));
        const inodeAlias =
            sameFileIdentity(candidateLstat?.id ?? null, input.statId) ||
            sameFileIdentity(candidateLstat?.id ?? null, input.lstatId) ||
            sameFileIdentity(candidateStat, input.statId) ||
            sameFileIdentity(candidateStat, input.lstatId);
        if (pathAlias || inodeAlias) {
            throw new ScanCleanupEngineError(
                'ENGINE_INVALID_REQUEST',
                `Scan-cleanup output destination aliases an input attachment: ${candidatePath}`,
            );
        }
    }
}

interface IAdmittedRequest {
    inputIdentities: IInputAttachmentIdentity[];
    estimatedPageResidentBytes: number;
}

async function admitRequestBeforeDispatch(request: IScanCleanupEngineRequest, callId: number): Promise<IAdmittedRequest> {
    const attachments = request.attachments ?? [];
    let attachmentBytes = 0;
    let probedPrimaryRasterPixels = 0;
    let probedAuxiliaryRasterPixels = 0;
    const inputIdentities: IInputAttachmentIdentity[] = [];

    for (const attachment of attachments) {
        const info = await stat(attachment.path, { bigint: true });
        if (!info.isFile()) {
            throw new ScanCleanupEngineError('ENGINE_INVALID_REQUEST', `Scan-cleanup attachment is not a regular file: ${attachment.path}`);
        }
        const sizeNum = Number(info.size);
        if (!Number.isSafeInteger(sizeNum) || sizeNum < 0) {
            throw new ScanCleanupEngineError('ENGINE_MEMORY_BOUND', `Scan-cleanup attachment size exceeds safe bounds: ${attachment.path}`);
        }
        attachmentBytes += sizeNum;
        const lstatResult = await tryLstatIdentity(attachment.path);
        const realPath = await tryRealpath(attachment.path);
        const parentReal = await tryRealpath(dirname(attachment.path));
        inputIdentities.push({
            resolvedPath: resolve(attachment.path),
            realPath,
            canonicalParentPath: parentReal === null ? null : join(parentReal, basename(attachment.path)),
            statId: { dev: info.dev, ino: info.ino },
            lstatId: lstatResult?.id ?? null,
        });

        if (!NON_RASTER_ATTACHMENT_ROLES.has(attachment.role)) {
            const pixels = await probeRasterAttachmentPixelCount(attachment.path, sizeNum);
            if (pixels === null) {
                throw new ScanCleanupEngineError(
                    'ENGINE_MEMORY_BOUND',
                    `INVALID_RASTER_DIMENSIONS: Unable to establish raster dimensions for ${attachment.role} attachment: ${attachment.path}`,
                );
            }
            if (PRIMARY_RASTER_ATTACHMENT_ROLES.has(attachment.role)) {
                probedPrimaryRasterPixels += pixels;
                if (!Number.isSafeInteger(probedPrimaryRasterPixels)) {
                    throw new ScanCleanupEngineError(
                        'ENGINE_MEMORY_BOUND',
                        `Scan-cleanup raster pixel count exceeds safe bounds for ${attachment.role} attachment`,
                    );
                }
            } else {
                probedAuxiliaryRasterPixels += pixels;
                if (!Number.isSafeInteger(probedAuxiliaryRasterPixels)) {
                    throw new ScanCleanupEngineError(
                        'ENGINE_MEMORY_BOUND',
                        `Scan-cleanup auxiliary raster pixel count exceeds safe bounds for ${attachment.role} attachment`,
                    );
                }
            }
        }
    }

    for (const destination of request.outputs ?? []) {
        await validateOutputPathDoesNotAliasInputs(destination.path, inputIdentities);
        await validateOutputPathDoesNotAliasInputs(createScanCleanupEnginePartialPath(destination.path, callId), inputIdentities);
    }

    const hintPixels =
        request.memoryHint?.pixelCount !== undefined && Number.isFinite(request.memoryHint.pixelCount)
            ? Math.max(0, request.memoryHint.pixelCount)
            : 0;
    const pixelCount = Math.max(probedPrimaryRasterPixels, hintPixels);
    const layeredFinalOutput =
        request.memoryHint?.layeredFinalOutput ??
        Boolean(request.outputs?.some((destination) => LAYERED_FINAL_ROLES.has(destination.role)));

    assertScanCleanupEngineLinearMemoryWithinBound({
        pixelCount,
        auxiliaryPixelCount: probedAuxiliaryRasterPixels,
        layeredFinalOutput,
        attachmentBytes,
    });
    const estimatedPageResidentBytes = estimateScanCleanupEnginePageResidentBytes({
        pixelCount,
        auxiliaryPixelCount: probedAuxiliaryRasterPixels,
        layeredFinalOutput,
        attachmentBytes,
    });
    return { inputIdentities, estimatedPageResidentBytes };
}

async function snapshotCallDestinationOwnership(request: IScanCleanupEngineRequest, callId: number): Promise<ICallDestinationOwnership[]> {
    const outputs = request.outputs;
    if (!outputs || outputs.length === 0) {
        return [];
    }
    const entries: ICallDestinationOwnership[] = [];
    for (const destination of outputs) {
        const partialPath = createScanCleanupEnginePartialPath(destination.path, callId);
        const partialLstat = await tryLstatIdentity(partialPath);
        entries.push({
            destinationPath: destination.path,
            partialPath,
            partialPreExisted: partialLstat !== null,
        });
    }
    return entries;
}

function getOrInitSpillRoot(appTempDir: string): ISpillRootState {
    if (activeSpillRoot !== null && !activeSpillRoot.retired && activeSpillRoot.appTempDir === appTempDir) {
        return activeSpillRoot;
    }
    if (activeSpillRoot !== null) {
        const previousRoot = activeSpillRoot;
        previousRoot.retired = true;
        void maybeRemoveSpillRoot(previousRoot);
    }
    const dirPath = join(appTempDir, `${SCAN_CLEANUP_IPC_PREFIX}${process.pid}-${randomBytes(6).toString('hex')}`);
    const nextRoot: ISpillRootState = {
        appTempDir,
        dirPath,
        createdByMain: false,
        mayExistOnDisk: false,
        activeCalls: 0,
        unprovenCalls: 0,
        retired: false,
        pendingCallCleanups: new Set(),
        removalPromise: null,
    };
    activeSpillRoot = nextRoot;
    return nextRoot;
}

async function ensureSpillRootCreated(root: ISpillRootState): Promise<void> {
    if (root.createdByMain) {
        return;
    }
    // Initialize the parent app temp namespace lazily (never on inline calls).
    getAppTempDir();
    try {
        await mkdir(root.dirPath, { mode: 0o700 });
    } catch (error) {
        if (!isErrnoException(error) || error.code !== 'EEXIST') {
            throw error;
        }
        // Only tolerate EEXIST if another call inside this same process could have
        // created our PID+nonce root; still validate symlink/type/ownership/permissions.
        if (!root.mayExistOnDisk && root.activeCalls <= 1) {
            throw new ScanCleanupEngineError('ENGINE_FAILED', `Scan-cleanup IPC spill root already exists unexpectedly: ${root.dirPath}`);
        }
    }
    const dirStat = await lstat(root.dirPath);
    if (
        dirStat.isSymbolicLink() ||
        !dirStat.isDirectory() ||
        (typeof process.getuid === 'function' && dirStat.uid !== process.getuid()) ||
        (process.platform !== 'win32' && (dirStat.mode & 0o002) !== 0)
    ) {
        throw new ScanCleanupEngineError('ENGINE_FAILED', `Scan-cleanup IPC spill root is invalid: ${root.dirPath}`);
    }
    root.createdByMain = true;
    root.mayExistOnDisk = true;
}

async function maybeRemoveSpillRoot(root: ISpillRootState): Promise<void> {
    if (root.removalPromise !== null) {
        await root.removalPromise;
        return;
    }
    if (!root.retired || root.activeCalls > 0 || root.unprovenCalls > 0) {
        return;
    }
    if (!root.mayExistOnDisk) {
        return;
    }
    root.createdByMain = false;
    root.mayExistOnDisk = false;
    root.removalPromise = rm(root.dirPath, { recursive: true, force: true }).catch(() => undefined);
    await root.removalPromise;
}

/**
 * Reserves per-call exclusive IPC spill filenames under a single lazy PID-owned
 * spill root (`mode 0o700`). Inline calls touch ZERO directories or files; the
 * spill root is created lazily only when a request or report actually spills.
 */
async function prepareCallIpcSpillPaths(request: IScanCleanupEngineRequest, callId: number): Promise<ICallIpcSpillPaths> {
    const appTempDir = getAppTempDirPath();
    const root = getOrInitSpillRoot(appTempDir);
    root.activeCalls += 1;
    let resolveLifecycle!: () => void;
    const lifecycleDone = new Promise<void>((resolve) => {
        resolveLifecycle = resolve;
    });
    let lifecycleFinished = false;
    const finishLifecycle = () => {
        if (lifecycleFinished) {
            return;
        }
        lifecycleFinished = true;
        root.pendingCallCleanups.delete(lifecycleDone);
        resolveLifecycle();
    };
    root.pendingCallCleanups.add(lifecycleDone);
    const nonce = `${process.pid}-${callId}-${randomBytes(6).toString('hex')}`;
    const reportStagePath = join(root.dirPath, `report-${nonce}.json`);
    let requestJsonPath: string | null = null;
    if (request.requestJson.length > SCAN_CLEANUP_ENGINE_IPC_INLINE_JSON_MAX_CHARS) {
        let handle: Awaited<ReturnType<typeof open>> | null = null;
        let requestCreated = false;
        try {
            await ensureSpillRootCreated(root);
            requestJsonPath = join(root.dirPath, `request-${nonce}.json`);
            handle = await open(requestJsonPath, 'wx', 0o600);
            requestCreated = true;
            await handle.writeFile(request.requestJson, 'utf8');
            await handle.close();
            handle = null;
        } catch (error) {
            await handle?.close().catch(() => undefined);
            if (requestCreated && requestJsonPath !== null) {
                await unlink(requestJsonPath).catch(() => undefined);
            }
            root.activeCalls = Math.max(0, root.activeCalls - 1);
            finishLifecycle();
            await maybeRemoveSpillRoot(root);
            throw error;
        }
    }
    return { root, requestJsonPath, reportStagePath, cleanedUp: false, finishLifecycle };
}

async function cleanupIpcSpillPaths(
    spillPaths: ICallIpcSpillPaths,
    options?: { reportSpilled?: boolean; mayHaveSpilledReport?: boolean },
): Promise<void> {
    if (spillPaths.cleanedUp) {
        return;
    }
    spillPaths.cleanedUp = true;
    if (options?.reportSpilled === true || options?.mayHaveSpilledReport === true) {
        spillPaths.root.mayExistOnDisk = true;
    }
    if (spillPaths.requestJsonPath !== null) {
        await unlink(spillPaths.requestJsonPath).catch(() => undefined);
    }
    if (options?.reportSpilled === true || options?.mayHaveSpilledReport === true) {
        await unlink(spillPaths.reportStagePath).catch(() => undefined);
    }
    spillPaths.root.activeCalls = Math.max(0, spillPaths.root.activeCalls - 1);
    spillPaths.finishLifecycle();
    await maybeRemoveSpillRoot(spillPaths.root);
}

function deferIpcSpillCleanupUntilExitProof(spillPaths: ICallIpcSpillPaths, exitProof: Promise<boolean>): void {
    if (spillPaths.cleanedUp) {
        return;
    }
    spillPaths.cleanedUp = true;
    spillPaths.root.mayExistOnDisk = true;
    spillPaths.root.activeCalls = Math.max(0, spillPaths.root.activeCalls - 1);
    spillPaths.root.unprovenCalls += 1;
    void exitProof
        .then(async () => {
            if (spillPaths.requestJsonPath !== null) {
                await unlink(spillPaths.requestJsonPath).catch(() => undefined);
            }
            await unlink(spillPaths.reportStagePath).catch(() => undefined);
        })
        .finally(async () => {
            spillPaths.root.unprovenCalls = Math.max(0, spillPaths.root.unprovenCalls - 1);
            spillPaths.finishLifecycle();
            await maybeRemoveSpillRoot(spillPaths.root);
        });
}

async function resolveWireEngineResult(
    wireResult: IScanCleanupEngineWireResult,
    expectedReportStagePath: string,
): Promise<IScanCleanupEngineResult> {
    const { reportFile, ...baseResult } = wireResult;
    if (reportFile === undefined) {
        return baseResult;
    }
    if (
        reportFile.path !== expectedReportStagePath ||
        !Number.isSafeInteger(reportFile.bytesWritten) ||
        reportFile.bytesWritten < 0 ||
        reportFile.bytesWritten > SCAN_CLEANUP_ENGINE_MAX_REPORT_BYTES
    ) {
        throw new ScanCleanupEngineError('ENGINE_INVALID_RESULT', 'Scan-cleanup engine reported an invalid report stage file');
    }
    const reportStat = await lstat(expectedReportStagePath);
    if (
        reportStat.isSymbolicLink() ||
        !reportStat.isFile() ||
        reportStat.size !== reportFile.bytesWritten ||
        reportStat.size > SCAN_CLEANUP_ENGINE_MAX_REPORT_BYTES
    ) {
        throw new ScanCleanupEngineError('ENGINE_INVALID_RESULT', 'Scan-cleanup engine report stage file failed integrity verification');
    }
    let parsed: unknown;
    try {
        parsed = JSON.parse(await readFile(expectedReportStagePath, 'utf8')) as unknown;
    } catch (error) {
        throw new ScanCleanupEngineError('ENGINE_INVALID_RESULT', `Unable to decode scan-cleanup report file: ${getErrorMessage(error)}`);
    }
    if (
        !isRecord(parsed) ||
        typeof parsed.pageMetadataJson !== 'string' ||
        typeof parsed.detailsJson !== 'string' ||
        !Array.isArray(parsed.outputMetadataJsons) ||
        parsed.outputMetadataJsons.length !== baseResult.outputs.length ||
        !parsed.outputMetadataJsons.every((entry) => typeof entry === 'string')
    ) {
        throw new ScanCleanupEngineError('ENGINE_INVALID_RESULT', 'Scan-cleanup engine report file has an invalid payload shape');
    }
    const payload: IScanCleanupEngineSpilledReportPayload = {
        pageMetadataJson: parsed.pageMetadataJson,
        detailsJson: parsed.detailsJson,
        outputMetadataJsons: parsed.outputMetadataJsons,
    };
    return {
        ...baseResult,
        pageMetadataJson: payload.pageMetadataJson,
        detailsJson: payload.detailsJson,
        outputs: baseResult.outputs.map((output, index) => ({
            ...output,
            metadataJson: payload.outputMetadataJsons[index]!,
        })),
    };
}

function registerGroupExitProof(group: IManagedEngineGroup, brokerRun: IJobBrokerRunContext): void {
    if (group.registeredProofSinks.has(brokerRun.onTerminationProof)) {
        return;
    }
    group.registeredProofSinks.add(brokerRun.onTerminationProof);
    brokerRun.onTerminationProof(group.exitProof);
}

/**
 * Terminates a remote Scan Cleanup lane and awaits proof that ALL constituent
 * threads (1 for serial, N+1 for threaded) or the utility process have exited.
 */
function endManagedGroup(
    group: IManagedEngineGroup,
    leaseState?: ILeaseState,
): { terminationAttempt: Promise<boolean>; exitProof: Promise<boolean> } {
    removeGroupFromWarmPool(group);
    if (group.teardownResult !== null) {
        if (leaseState) {
            leaseState.groups.delete(group);
            if (!group.exited && !group.lane.exited) {
                leaseState.retiringGroups.add(group);
                void group.exitProof.then(() => {
                    leaseState.retiringGroups.delete(group);
                });
            }
        }
        return group.teardownResult;
    }
    group.ending = true;
    group.busy = true;
    leaseState?.groups.delete(group);
    leaseState?.retiringGroups.add(group);

    if (group.exited || group.lane.exited) {
        group.exited = true;
        allLiveGroups.delete(group);
        leaseState?.retiringGroups.delete(group);
        releaseGroupParkedMemory(group);
        const teardownResult = {
            terminationAttempt: Promise.resolve(true),
            exitProof: group.exitProof,
        };
        group.teardownResult = teardownResult;
        return teardownResult;
    }

    const terminationAttempt = new Promise<boolean>((resolveAttempt) => {
        let done = false;
        const settle = (proven: boolean) => {
            if (done) {
                return;
            }
            done = true;
            group.lane.off('error', onLaneError);
            if (proven) {
                group.exited = true;
                allLiveGroups.delete(group);
                releaseGroupParkedMemory(group);
            }
            resolveAttempt(proven);
        };
        const onLaneError = (error: Error) => {
            if (getUnprovenNativeTerminationDetail(error) !== undefined) {
                group.unprovenTermination = true;
                settle(false);
            }
        };
        group.lane.on('error', onLaneError);
        if (
            group.unprovenTermination ||
            (group.lane.failure !== undefined && getUnprovenNativeTerminationDetail(group.lane.failure) !== undefined)
        ) {
            settle(false);
            return;
        }
        void group.lane.terminate().then(
            () => settle(true),
            (error: unknown) => {
                logger.warn('Scan-cleanup engine lane termination failed', {
                    error: getErrorMessage(error),
                });
                settle(group.exited || group.lane.exited);
            },
        );
    });

    const teardownResult = { terminationAttempt, exitProof: group.exitProof };
    group.teardownResult = teardownResult;
    void group.exitProof.then(() => {
        leaseState?.retiringGroups.delete(group);
        releaseGroupParkedMemory(group);
    });
    return teardownResult;
}

function getOrCreateLeaseState(lease: IJobBrokerLease, broker: JobBroker): ILeaseState {
    ensureBrokerMemoryReclaimer(broker);
    let state = leaseStates.get(lease);
    if (!state) {
        state = {
            groups: new Set(),
            retiringGroups: new Set(),
            sessionDepth: 0,
            activeSlots: 0,
            slotWaiters: [],
        };
        leaseStates.set(lease, state);
    }
    return state;
}

function resolveEffectiveSlotLimit(requestedCpuTokens: number, lease: IJobBrokerLease): number {
    const requested = Number.isFinite(requestedCpuTokens) ? Math.floor(requestedCpuTokens) : 1;
    const leased = Number.isFinite(lease.resources.cpuTokens) ? Math.floor(lease.resources.cpuTokens) : 1;
    return Math.max(1, Math.min(requested, leased));
}

function acquireLeaseSlot(
    leaseState: ILeaseState,
    lease: IJobBrokerLease,
    requestedCpuTokens: number,
    requestedSlotCost: number,
    signal: AbortSignal,
): Promise<number> {
    if (signal.aborted) {
        return Promise.reject(abortErrorFromSignal(signal));
    }
    const slotLimit = resolveEffectiveSlotLimit(requestedCpuTokens, lease);
    const slotCost = Math.max(1, Math.min(requestedSlotCost, slotLimit));
    if (leaseState.activeSlots + slotCost <= slotLimit) {
        leaseState.activeSlots += slotCost;
        return Promise.resolve(slotCost);
    }
    return new Promise<number>((resolveSlot, rejectSlot) => {
        const waiter: ILeaseSlotWaiter = {
            requestedCpuTokens,
            slotCost,
            grant: () => {
                signal.removeEventListener('abort', waiter.onAbort);
                resolveSlot(slotCost);
            },
            reject: (error: Error) => {
                signal.removeEventListener('abort', waiter.onAbort);
                rejectSlot(error);
            },
            signal,
            onAbort: () => {
                const index = leaseState.slotWaiters.indexOf(waiter);
                if (index >= 0) {
                    leaseState.slotWaiters.splice(index, 1);
                }
                rejectSlot(abortErrorFromSignal(signal));
            },
        };
        signal.addEventListener('abort', waiter.onAbort, { once: true });
        if (signal.aborted) {
            waiter.onAbort();
            return;
        }
        leaseState.slotWaiters.push(waiter);
    });
}

function releaseLeaseSlot(leaseState: ILeaseState, lease: IJobBrokerLease, slotCost: number): void {
    leaseState.activeSlots = Math.max(0, leaseState.activeSlots - slotCost);
    for (let index = 0; index < leaseState.slotWaiters.length;) {
        const waiter = leaseState.slotWaiters[index]!;
        if (waiter.signal.aborted) {
            leaseState.slotWaiters.splice(index, 1);
            waiter.reject(abortErrorFromSignal(waiter.signal));
            continue;
        }
        const slotLimit = resolveEffectiveSlotLimit(waiter.requestedCpuTokens, lease);
        if (leaseState.activeSlots + waiter.slotCost <= slotLimit) {
            leaseState.slotWaiters.splice(index, 1);
            leaseState.activeSlots += waiter.slotCost;
            waiter.grant();
            continue;
        }
        index += 1;
    }
}

async function openManagedEngineGroup(
    leaseState: ILeaseState,
    selection: { variant: TScanCleanupEngineVariant; threads: number },
    wasmRole: 'scan-cleanup' | 'scan-cleanup-threads',
    wasmPath: string,
    wasmFileIdentity: string,
    expectedSha256: string,
    maximumMemoryPages: number | undefined,
    generation: number,
    activeLease: IJobBrokerLease,
    slotCost: number,
    signal: AbortSignal,
    brokerRun: IJobBrokerRunContext,
    registerExitProofUpFront: boolean,
    onUnprovenExitProof: (proof: Promise<boolean>) => void,
): Promise<IManagedEngineGroup> {
    if (signal.aborted) {
        throw abortErrorFromSignal(signal);
    }
    if (generation !== shutdownGeneration) {
        throw new ScanCleanupEngineError('ENGINE_UNAVAILABLE', 'Scan-cleanup engine client shut down during startup');
    }
    const threadedWorkerData: IScanCleanupEngineThreadedLaneWorkerData = {
        threads: selection.threads,
        ...(maximumMemoryPages === undefined ? {} : { maximumMemoryPages }),
    };
    const startDescriptor: IDesktopEngineLaneStartDescriptor =
        selection.variant === 'threads'
            ? {
                  kind: 'scan-cleanup-threaded',
                  wasm: {
                      role: wasmRole,
                      filePath: wasmPath,
                      expectedSha256,
                      expectedFileIdentity: wasmFileIdentity,
                      cache: true,
                  },
                  workerData: { ...threadedWorkerData },
              }
            : {
                  kind: 'scan-cleanup-serial',
                  wasm: {
                      role: wasmRole,
                      filePath: wasmPath,
                      expectedSha256,
                      expectedFileIdentity: wasmFileIdentity,
                      cache: true,
                  },
              };

    const lane = openScanCleanupLane(startDescriptor, { signal });
    const exitProof = lane.exitProof.then(() => true);
    const group: IManagedEngineGroup = {
        laneId: `scan-cleanup-lane-${nextLaneId++}`,
        broker: brokerRun.broker,
        activeLease,
        leaseState,
        slotCost,
        variant: selection.variant,
        threads: selection.threads,
        lane,
        wasmPath,
        wasmFileIdentity,
        moduleSha256: expectedSha256,
        faultReason: null,
        faulted: false,
        retireForMemoryPressure: false,
        retainedResidentBytes: 0,
        parkedMemory: null,
        inWarmPool: false,
        idleTimer: null,
        busy: true,
        ending: false,
        exited: lane.exited,
        unprovenTermination: false,
        exitProof,
        registeredProofSinks: new WeakSet(),
        teardownResult: null,
    };
    allLiveGroups.add(group);
    leaseState.groups.add(group);
    // Register the all-members exit proof immediately on lane admission for
    // lease-bound lanes so broker.run cannot release its lease while any
    // constituent thread is still alive. Cross-lease warm-pooled lanes register
    // exit proof whenever they are terminated (error/abort/timeout/recycle).
    if (registerExitProofUpFront) {
        registerGroupExitProof(group, brokerRun);
    }

    const markGroupFaulted = (reason?: string) => {
        group.faulted = true;
        if (reason !== undefined && reason.length > 0) {
            group.faultReason ??= reason;
        }
        removeGroupFromWarmPool(group);
        group.leaseState.groups.delete(group);
        if (!group.exited && !group.lane.exited) {
            // Keep faulted groups tracked in retirement until all-workers exit proof settles.
            group.leaseState.retiringGroups.add(group);
            retireIdleManagedGroup(group);
        }
    };

    lane.on('message', (rawMessage: unknown) => {
        if (!isRecord(rawMessage) || rawMessage.type !== 'faulted') {
            return;
        }
        markGroupFaulted(typeof rawMessage.reason === 'string' ? rawMessage.reason : undefined);
    });
    lane.on('error', (error: Error) => {
        if (getUnprovenNativeTerminationDetail(error) !== undefined) {
            group.unprovenTermination = true;
        }
        if (!group.ending) {
            markGroupFaulted(getErrorMessage(error));
        }
    });
    lane.on('exit', () => {
        group.exited = true;
        removeGroupFromWarmPool(group);
        allLiveGroups.delete(group);
        group.leaseState.groups.delete(group);
        group.leaseState.retiringGroups.delete(group);
        releaseGroupParkedMemory(group);
        if (!group.ending) {
            group.faulted = true;
            group.faultReason ??= 'Scan-cleanup engine lane exited unexpectedly';
        }
    });

    const failAndTerminate = async (baseError: Error): Promise<never> => {
        const { terminationAttempt, exitProof: teardownExitProof } = endManagedGroup(group, leaseState);
        registerGroupExitProof(group, brokerRun);
        const proven = await terminationAttempt;
        if (!proven) {
            onUnprovenExitProof(teardownExitProof);
            throw markUnprovenNativeTermination(baseError, UNPROVEN_TERMINATION_DETAIL);
        }
        throw baseError;
    };

    let readyDetails: Record<string, unknown> | undefined;
    try {
        const readyInfo = await lane.ready;
        readyDetails = readyInfo.details;
    } catch (error) {
        const mappedError =
            generation !== shutdownGeneration && !isAbortError(error) && !isWasmIntegrityError(error)
                ? new ScanCleanupEngineError('ENGINE_UNAVAILABLE', 'Scan-cleanup engine client shut down during startup', { cause: error })
                : toScanCleanupEngineError(error, 'ENGINE_UNAVAILABLE');
        return await failAndTerminate(mappedError);
    }
    const readySha256 = isRecord(readyDetails) && typeof readyDetails.moduleSha256 === 'string' ? readyDetails.moduleSha256 : null;
    if (readySha256 !== expectedSha256) {
        return await failAndTerminate(
            new ScanCleanupEngineError(
                'ENGINE_UNAVAILABLE',
                selection.variant === 'threads'
                    ? 'Scan-cleanup threaded WASM module digest mismatch between main and controller'
                    : 'Scan-cleanup WASM module digest mismatch between main and worker',
            ),
        );
    }
    if (signal.aborted) {
        return await failAndTerminate(abortErrorFromSignal(signal));
    }
    if (getActiveJobBrokerLease(brokerRun) !== activeLease) {
        return await failAndTerminate(
            new ScanCleanupEngineError('ENGINE_INVALID_REQUEST', 'Scan-cleanup engine requires an active broker lease'),
        );
    }
    if (generation !== shutdownGeneration) {
        return await failAndTerminate(
            new ScanCleanupEngineError('ENGINE_UNAVAILABLE', 'Scan-cleanup engine client shut down during startup'),
        );
    }
    totalWorkersSpawned += selection.variant === 'threads' ? 1 + selection.threads : 1;
    return group;
}

async function cleanupCallOwnedArtifacts(ownership: readonly ICallDestinationOwnership[]): Promise<void> {
    if (ownership.length === 0) {
        return;
    }
    const pathsToRemove: string[] = [];
    for (const entry of ownership) {
        // Unlink ONLY this call's private staging partial; never touch or unlink `destinationPath`.
        if (!entry.partialPreExisted) {
            pathsToRemove.push(entry.partialPath);
        }
    }
    await Promise.all(pathsToRemove.map((filePath) => rm(filePath, { force: true }))).catch(() => undefined);
}

async function commitStagedOutputs(
    result: IScanCleanupEngineResult,
    callId: number,
    ownership: readonly ICallDestinationOwnership[],
    inputIdentities: readonly IInputAttachmentIdentity[],
    signal: AbortSignal,
): Promise<void> {
    const allowedDestinations = new Set(ownership.map((entry) => entry.destinationPath));
    const stagedCommits: Array<{ partialPath: string; destinationPath: string }> = [];
    for (const output of result.outputs) {
        for (const plane of output.planes) {
            if (!allowedDestinations.has(plane.path)) {
                throw new ScanCleanupEngineError(
                    'ENGINE_INVALID_RESULT',
                    `Scan-cleanup worker reported an unrequested output destination: ${plane.path}`,
                );
            }
            stagedCommits.push({
                partialPath: createScanCleanupEnginePartialPath(plane.path, callId),
                destinationPath: plane.path,
            });
        }
    }
    if (signal.aborted) {
        throw abortErrorFromSignal(signal);
    }
    if (stagedCommits.length === 0) {
        return;
    }
    // Re-validate every destination and staging partial for symlinks/input-aliases right before atomic commit.
    for (const commit of stagedCommits) {
        await validateOutputPathDoesNotAliasInputs(commit.destinationPath, inputIdentities);
        await validateOutputPathDoesNotAliasInputs(commit.partialPath, inputIdentities);
    }
    if (signal.aborted) {
        throw abortErrorFromSignal(signal);
    }
    const newlyPublished: Array<{ destinationPath: string; dev: number; ino: number }> = [];
    try {
        for (const commit of stagedCommits) {
            if (signal.aborted) {
                throw abortErrorFromSignal(signal);
            }
            const partialStat = await lstat(commit.partialPath);
            let destinationExisted = true;
            try {
                await lstat(commit.destinationPath);
            } catch (error) {
                if (isErrnoException(error) && error.code === 'ENOENT') {
                    destinationExisted = false;
                } else {
                    throw error;
                }
            }
            await rename(commit.partialPath, commit.destinationPath);
            if (!destinationExisted) {
                newlyPublished.push({
                    destinationPath: commit.destinationPath,
                    dev: partialStat.dev,
                    ino: partialStat.ino,
                });
            }
        }
    } catch (error) {
        for (const published of newlyPublished) {
            try {
                const currentStat = await lstat(published.destinationPath);
                if (currentStat.dev === published.dev && currentStat.ino === published.ino) {
                    await rm(published.destinationPath, { force: true });
                }
            } catch {
                // Best-effort rollback of newly created destination; ignore missing/unreadable files.
            }
        }
        throw error;
    }
}

async function dispatchCallOnGroup(
    leaseState: ILeaseState,
    group: IManagedEngineGroup,
    callId: number,
    request: IScanCleanupEngineRequest,
    ownership: ICallDestinationOwnership[],
    inputIdentities: readonly IInputAttachmentIdentity[],
    spillPaths: ICallIpcSpillPaths,
    signal: AbortSignal,
    brokerRun: IJobBrokerRunContext,
    onUnprovenExitProof: (proof: Promise<boolean>) => void,
    callOptions: {
        onProgress?: (progress: IScanCleanupEngineProgress) => void;
        hasMoreWorkInChunk?: () => boolean;
        reservedProducerResidentBytes?: number;
        reuseWarmPool?: boolean;
    },
): Promise<IScanCleanupEngineResult> {
    const { lane } = group;
    const { onProgress, hasMoreWorkInChunk, reservedProducerResidentBytes, reuseWarmPool = false } = callOptions;

    return new Promise<IScanCleanupEngineResult>((resolveResult, rejectResult) => {
        let settled = false;
        let terminating = false;

        const cleanup = () => {
            lane.off('message', onMessage);
            lane.off('error', onError);
            lane.off('exit', onExit);
            signal.removeEventListener('abort', onAbort);
        };

        const scheduleDeferredArtifactCleanup = (exitProof: Promise<boolean>) => {
            deferIpcSpillCleanupUntilExitProof(spillPaths, exitProof);
            void exitProof.then(async () => {
                await cleanupCallOwnedArtifacts(ownership);
            });
        };

        const terminateAndReject = (buildError: () => Error) => {
            if (settled || terminating) {
                return;
            }
            terminating = true;
            cleanup();
            const { terminationAttempt, exitProof } = endManagedGroup(group, leaseState);
            registerGroupExitProof(group, brokerRun);
            void terminationAttempt.then(async (proven) => {
                if (proven) {
                    await cleanupCallOwnedArtifacts(ownership);
                    await cleanupIpcSpillPaths(spillPaths, { mayHaveSpilledReport: true });
                } else {
                    onUnprovenExitProof(exitProof);
                    scheduleDeferredArtifactCleanup(exitProof);
                }
                if (settled) {
                    return;
                }
                settled = true;
                const baseError = buildError();
                rejectResult(proven ? baseError : markUnprovenNativeTermination(baseError, UNPROVEN_TERMINATION_DETAIL));
            });
        };

        const onMessage = (rawReply: unknown) => {
            if (settled || terminating) {
                return;
            }
            const reply = decodeScanCleanupEngineHostReply(rawReply);
            if (reply === null) {
                return;
            }
            if (reply.type === 'progress' && reply.callId === callId) {
                try {
                    onProgress?.({
                        stage: reply.stage,
                        completed: reply.completed,
                        total: reply.total,
                    });
                } catch (error) {
                    logger.warn('Scan-cleanup progress callback threw', { error: getErrorMessage(error) });
                }
                return;
            }
            if (reply.type === 'call-result' && reply.callId === callId) {
                cleanup();
                if (!reply.ok) {
                    // Recycle the entire worker group on failure so no dirty/faulted Wasm state is reused.
                    const replyCode = reply.code;
                    const replyError = reply.error;
                    const replyNativeErrorCode = reply.nativeErrorCode;
                    const replyFaulted = reply.faulted === true;
                    terminateAndReject(() => {
                        const message =
                            (replyFaulted || group.faulted) && group.faultReason !== null && !replyError.includes(group.faultReason)
                                ? `${replyError}: ${group.faultReason}`
                                : replyError;
                        return new ScanCleanupEngineError(replyCode, message, {
                            ...(replyNativeErrorCode === undefined ? {} : { nativeErrorCode: replyNativeErrorCode }),
                        });
                    });
                    return;
                }

                const wireResult = reply.result;
                if (signal.aborted) {
                    terminateAndReject(() => abortErrorFromSignal(signal));
                    return;
                }

                // Phase-boundary- and headroom-aware WASM recycling with broker lease warm-memory accounting.
                const threadResidentBytes = group.variant === 'threads' ? group.threads * SCAN_CLEANUP_ENGINE_THREAD_RESIDENT_BYTES : 0;
                const retainedResidentBytes = wireResult.linearMemoryBytes + threadResidentBytes;
                const producerReserveBytes =
                    reservedProducerResidentBytes !== undefined && Number.isFinite(reservedProducerResidentBytes)
                        ? Math.max(0, reservedProducerResidentBytes)
                        : 0;
                const coveredBudgetBytes = Math.max(0, brokerRun.lease.resources.estimatedResidentBytes - producerReserveBytes);
                let otherRetainedWarmBytes = 0;
                for (const candidate of leaseState.groups) {
                    if (candidate !== group && !candidate.ending && !candidate.exited && !candidate.lane.exited) {
                        otherRetainedWarmBytes += candidate.retainedResidentBytes;
                    }
                }
                const isGrownWorker = wireResult.linearMemoryBytes > SCAN_CLEANUP_ENGINE_HIGH_WATER_LINEAR_MEMORY_BYTES;
                const inLeaseSession = leaseState.sessionDepth > 0;
                const canKeepWarmInPool = !inLeaseSession && reuseWarmPool;
                const moreWorkInChunk = inLeaseSession ? (hasMoreWorkInChunk !== undefined ? hasMoreWorkInChunk() : true) : false;
                let decision = decideScanCleanupEngineWorkerRecycling({
                    linearMemoryBytes: wireResult.linearMemoryBytes,
                    threadResidentBytes,
                    otherRetainedWarmBytes,
                    inSession: inLeaseSession || canKeepWarmInPool,
                    faulted: group.faulted,
                    hasMoreWorkInChunk: moreWorkInChunk,
                    underMemoryPressure: group.retireForMemoryPressure,
                    overLeaseBudget: isGrownWorker && retainedResidentBytes + otherRetainedWarmBytes > coveredBudgetBytes,
                    reservedProducerResidentBytes: producerReserveBytes,
                    systemMemoryInfo: readCurrentSystemMemoryInfo(),
                });

                if (!decision.recycle) {
                    const effectiveCoveredBudget = isGrownWorker
                        ? coveredBudgetBytes
                        : Math.max(coveredBudgetBytes, Math.min(brokerRun.lease.resources.estimatedResidentBytes, retainedResidentBytes));
                    const attached = attachGroupWarmMemory(
                        group,
                        brokerRun.broker,
                        brokerRun.lease,
                        effectiveCoveredBudget,
                        decision.retainedResidentBytes,
                    );
                    if (isGrownWorker && attached?.overBudget === true) {
                        decision = {
                            recycle: true,
                            reason: 'over-lease-budget',
                            retainedResidentBytes: decision.retainedResidentBytes,
                        };
                    }
                } else if (group.parkedMemory?.live) {
                    // Keep broker accounting up to date until worker exit proof settles.
                    attachGroupWarmMemory(group, brokerRun.broker, brokerRun.lease, coveredBudgetBytes, decision.retainedResidentBytes);
                }

                const mustTerminateGroup = decision.recycle;
                const recycledForMemoryOrPolicy = decision.recycle && decision.reason !== 'session-closed' && decision.reason !== 'faulted';
                if (mustTerminateGroup) {
                    terminating = true;
                    if (recycledForMemoryOrPolicy) {
                        totalWorkersRecycled += 1;
                    }
                    const { terminationAttempt, exitProof } = endManagedGroup(group, leaseState);
                    registerGroupExitProof(group, brokerRun);
                    void terminationAttempt.then(async (proven) => {
                        if (settled) {
                            return;
                        }
                        if (!proven) {
                            onUnprovenExitProof(exitProof);
                            scheduleDeferredArtifactCleanup(exitProof);
                            settled = true;
                            rejectResult(
                                markUnprovenNativeTermination(
                                    new ScanCleanupEngineError(
                                        'ENGINE_FAILED',
                                        recycledForMemoryOrPolicy
                                            ? 'Scan-cleanup engine worker recycling termination could not be confirmed'
                                            : 'Scan-cleanup engine worker exit could not be confirmed before lease release',
                                    ),
                                    UNPROVEN_TERMINATION_DETAIL,
                                ),
                            );
                            return;
                        }
                        if (signal.aborted) {
                            await cleanupCallOwnedArtifacts(ownership);
                            await cleanupIpcSpillPaths(spillPaths, { reportSpilled: wireResult.reportFile !== undefined });
                            if (settled) {
                                return;
                            }
                            settled = true;
                            rejectResult(abortErrorFromSignal(signal));
                            return;
                        }
                        let result: IScanCleanupEngineResult;
                        let hasCommittedOutputs = false;
                        try {
                            result = await resolveWireEngineResult(wireResult, spillPaths.reportStagePath);
                            hasCommittedOutputs = result.outputs.some((output) => output.planes.length > 0);
                            await commitStagedOutputs(result, callId, ownership, inputIdentities, signal);
                        } catch (commitError) {
                            await cleanupCallOwnedArtifacts(ownership);
                            if (settled) {
                                return;
                            }
                            settled = true;
                            rejectResult(commitError instanceof Error ? commitError : new Error(getErrorMessage(commitError)));
                            return;
                        } finally {
                            await cleanupIpcSpillPaths(spillPaths, { reportSpilled: wireResult.reportFile !== undefined });
                        }
                        if (settled) {
                            return;
                        }
                        if (!hasCommittedOutputs && signal.aborted) {
                            settled = true;
                            rejectResult(abortErrorFromSignal(signal));
                            return;
                        }
                        settled = true;
                        resolveResult(result);
                    });
                    return;
                }

                // Warm session worker group (<= 256 MiB): read report & commit staged partial -> final on main before returning group to pool.
                void (async () => {
                    const retireFaultedWarmGroup = async (deferArtifactCleanupOnUnproven: boolean): Promise<Error | null> => {
                        if (!group.faulted && !group.ending) {
                            return null;
                        }
                        const { terminationAttempt, exitProof } = endManagedGroup(group, leaseState);
                        registerGroupExitProof(group, brokerRun);
                        const proven = await terminationAttempt;
                        if (proven) {
                            return null;
                        }
                        onUnprovenExitProof(exitProof);
                        if (deferArtifactCleanupOnUnproven) {
                            scheduleDeferredArtifactCleanup(exitProof);
                        } else {
                            deferIpcSpillCleanupUntilExitProof(spillPaths, exitProof);
                        }
                        return markUnprovenNativeTermination(
                            new ScanCleanupEngineError(
                                'ENGINE_FAILED',
                                'Scan-cleanup engine faulted worker exit could not be confirmed before lease release',
                            ),
                            UNPROVEN_TERMINATION_DETAIL,
                        );
                    };

                    try {
                        const result = await resolveWireEngineResult(wireResult, spillPaths.reportStagePath);
                        const hasCommittedOutputs = result.outputs.some((output) => output.planes.length > 0);
                        const preCommitFaultError = await retireFaultedWarmGroup(true);
                        if (preCommitFaultError !== null) {
                            if (settled) {
                                return;
                            }
                            settled = true;
                            rejectResult(preCommitFaultError);
                            return;
                        }
                        await commitStagedOutputs(result, callId, ownership, inputIdentities, signal);
                        await cleanupIpcSpillPaths(spillPaths, { reportSpilled: wireResult.reportFile !== undefined });
                        const postCommitFaultError = await retireFaultedWarmGroup(false);
                        if (postCommitFaultError !== null) {
                            if (settled) {
                                return;
                            }
                            settled = true;
                            rejectResult(postCommitFaultError);
                            return;
                        }
                        if (group.retireForMemoryPressure && !group.ending && !group.exited && !group.lane.exited) {
                            // Broker memory pressure fired while reading/publishing the result:
                            // retire the lane before returning its slot to the pool so the next
                            // call never spawns a replacement ahead of proven worker exit.
                            const { terminationAttempt, exitProof } = endManagedGroup(group, leaseState);
                            registerGroupExitProof(group, brokerRun);
                            const proven = await terminationAttempt;
                            if (!proven) {
                                onUnprovenExitProof(exitProof);
                                deferIpcSpillCleanupUntilExitProof(spillPaths, exitProof);
                                if (settled) {
                                    return;
                                }
                                settled = true;
                                rejectResult(
                                    markUnprovenNativeTermination(
                                        new ScanCleanupEngineError(
                                            'ENGINE_FAILED',
                                            'Scan-cleanup engine memory-pressure retirement could not confirm worker exit',
                                        ),
                                        UNPROVEN_TERMINATION_DETAIL,
                                    ),
                                );
                                return;
                            }
                        }
                        if (!group.ending && !group.faulted && !group.exited && !group.lane.exited && !group.retireForMemoryPressure) {
                            if (canKeepWarmInPool) {
                                parkGroupInWarmPool(group);
                            } else {
                                group.busy = false;
                            }
                        }
                        if (settled) {
                            return;
                        }
                        if (!hasCommittedOutputs && signal.aborted) {
                            settled = true;
                            rejectResult(abortErrorFromSignal(signal));
                            return;
                        }
                        settled = true;
                        resolveResult(result);
                    } catch (commitError: unknown) {
                        const baseError = commitError instanceof Error ? commitError : new Error(getErrorMessage(commitError));
                        if (group.faulted || group.ending) {
                            const { terminationAttempt, exitProof } = endManagedGroup(group, leaseState);
                            registerGroupExitProof(group, brokerRun);
                            const proven = await terminationAttempt;
                            if (!proven) {
                                onUnprovenExitProof(exitProof);
                                scheduleDeferredArtifactCleanup(exitProof);
                                if (settled) {
                                    return;
                                }
                                settled = true;
                                rejectResult(markUnprovenNativeTermination(baseError, UNPROVEN_TERMINATION_DETAIL));
                                return;
                            }
                        }
                        await cleanupCallOwnedArtifacts(ownership);
                        await cleanupIpcSpillPaths(spillPaths, { reportSpilled: wireResult.reportFile !== undefined });
                        if (!group.ending && !group.faulted && !group.exited && !group.lane.exited) {
                            if (canKeepWarmInPool) {
                                parkGroupInWarmPool(group);
                            } else {
                                group.busy = false;
                            }
                        }
                        if (settled) {
                            return;
                        }
                        settled = true;
                        rejectResult(baseError);
                    }
                })();
            }
        };

        const onError = (error: Error) => {
            terminateAndReject(() => toScanCleanupEngineError(error, 'ENGINE_FAILED'));
        };

        const onExit = (code: number) => {
            group.exited = true;
            const hostFailure = lane.failure;
            terminateAndReject(() =>
                hostFailure !== undefined
                    ? toScanCleanupEngineError(hostFailure, 'ENGINE_FAILED')
                    : new ScanCleanupEngineError('ENGINE_FAILED', `Scan-cleanup engine worker exited unexpectedly (${code})`),
            );
        };

        const onAbort = () => {
            terminateAndReject(() => abortErrorFromSignal(signal));
        };

        lane.on('message', onMessage);
        lane.on('error', onError);
        lane.on('exit', onExit);
        signal.addEventListener('abort', onAbort, { once: true });

        if (signal.aborted) {
            onAbort();
            return;
        }
        if (lane.failure !== undefined) {
            onError(lane.failure);
            return;
        }
        if (lane.exited) {
            onExit(1);
            return;
        }

        const wireRequest: IScanCleanupEngineRequest = spillPaths.requestJsonPath !== null ? { ...request, requestJson: '' } : request;
        const message: IScanCleanupEngineHostCallMessage = {
            type: 'call',
            callId,
            request: wireRequest,
            ...(spillPaths.requestJsonPath !== null ? { requestJsonPath: spillPaths.requestJsonPath } : {}),
            reportStagePath: spillPaths.reportStagePath,
        };

        try {
            lane.postMessage(message, { requestId: callId });
        } catch (error) {
            terminateAndReject(() => toScanCleanupEngineError(error, 'ENGINE_FAILED'));
        }
    });
}

async function terminateLeaseGroups(
    leaseState: ILeaseState,
    brokerRun: IJobBrokerRunContext,
    groups: readonly IManagedEngineGroup[],
    failureMessage: string,
    onUnprovenExitProof?: (proof: Promise<boolean>) => void,
): Promise<void> {
    if (groups.length === 0) {
        return;
    }
    const terminations = groups.map((group) => {
        const { terminationAttempt, exitProof } = endManagedGroup(group, leaseState);
        registerGroupExitProof(group, brokerRun);
        return terminationAttempt.then((proven) => ({ proven, exitProof }));
    });
    const results = await Promise.all(terminations);
    const unprovenProofs = results.filter((entry) => !entry.proven).map((entry) => entry.exitProof);
    if (unprovenProofs.length > 0) {
        onUnprovenExitProof?.(Promise.all(unprovenProofs).then(() => true));
        throw markUnprovenNativeTermination(new ScanCleanupEngineError('ENGINE_FAILED', failureMessage), UNPROVEN_TERMINATION_DETAIL);
    }
}

interface IResolvedVariantRuntime {
    wasmRole: 'scan-cleanup' | 'scan-cleanup-threads';
    wasmPath: string;
    wasmSha256: string;
}

function resolveScanCleanupVariantRuntime(variant: TScanCleanupEngineVariant): IResolvedVariantRuntime {
    const wasmRole = variant === 'threads' ? 'scan-cleanup-threads' : 'scan-cleanup';
    const wasmPath = variant === 'threads' ? resolveScanCleanupThreadsWasmPath() : resolveScanCleanupSingleWasmPath();
    if (wasmPath === null) {
        throw new ScanCleanupEngineError('ENGINE_UNAVAILABLE', 'Scan-cleanup WASM engine module is unavailable');
    }
    const wasmSha256 = readExpectedDesktopWasmSha256(wasmRole, {
        stagedArtifactId: isPackagedElectronRuntime(moduleDir) ? undefined : wasmRole,
    });
    if (variant === 'threads') {
        const threadsControllerWorkerPath = resolveScanCleanupWorkerBundlePath('scan-cleanup-engine-threads-controller');
        const threadWorkerPath = resolveScanCleanupWorkerBundlePath('scan-cleanup-engine-thread');
        if (threadsControllerWorkerPath === null || threadWorkerPath === null) {
            throw new ScanCleanupEngineError('ENGINE_UNAVAILABLE', 'Scan-cleanup threaded engine worker bundle is unavailable');
        }
    } else {
        const singleWorkerPath = resolveScanCleanupWorkerBundlePath('scan-cleanup-engine');
        if (singleWorkerPath === null) {
            throw new ScanCleanupEngineError('ENGINE_UNAVAILABLE', 'Scan-cleanup engine worker bundle is unavailable');
        }
    }
    return { wasmRole, wasmPath, wasmSha256 };
}

function sumRetainedOrRetiringBytes(leaseState: ILeaseState, excludeGroup?: IManagedEngineGroup): number {
    let total = 0;
    const counted = new Set<IManagedEngineGroup>();
    for (const candidate of leaseState.groups) {
        if (candidate === excludeGroup || candidate.exited || candidate.lane.exited) {
            continue;
        }
        counted.add(candidate);
        total += candidate.retainedResidentBytes;
    }
    for (const candidate of leaseState.retiringGroups) {
        if (candidate === excludeGroup || counted.has(candidate) || candidate.exited || candidate.lane.exited) {
            continue;
        }
        counted.add(candidate);
        total += candidate.retainedResidentBytes;
    }
    return total;
}

function selectLargestFittingSingleFlightThreads(input: {
    maxThreads: number;
    actualPageResidentBytes: number;
    producerReserveBytes: number;
    otherRetainedOrRetiringBytes: number;
    leaseResidentBytes: number;
}): number {
    for (let threads = input.maxThreads; threads >= 2; threads -= 1) {
        const totalBytes =
            input.actualPageResidentBytes +
            input.producerReserveBytes +
            input.otherRetainedOrRetiringBytes +
            threads * SCAN_CLEANUP_ENGINE_THREAD_RESIDENT_BYTES;
        if (totalBytes <= input.leaseResidentBytes) {
            return threads;
        }
    }
    return 1;
}

async function resolveSingleFlightBandSelection(input: {
    leaseState: ILeaseState;
    activeLease: IJobBrokerLease;
    brokerRun: IJobBrokerRunContext;
    executionSignal: AbortSignal;
    generation: number;
    upperBoundThreads: number;
    estimatedPageResidentBytes: number;
    producerReserveBytes: number;
    leaseResidentBytes: number;
    onUnprovenExitProof: (proof: Promise<boolean>) => void;
}): Promise<{
    selection: { variant: TScanCleanupEngineVariant; threads: number };
    runtime: IResolvedVariantRuntime | null;
    wasmFileIdentity: string | null;
    warmGroup: IManagedEngineGroup | undefined;
}> {
    const {
        leaseState,
        activeLease,
        brokerRun,
        executionSignal,
        generation,
        upperBoundThreads,
        estimatedPageResidentBytes,
        producerReserveBytes,
        leaseResidentBytes,
        onUnprovenExitProof,
    } = input;

    const assertStillRunnable = () => {
        if (executionSignal.aborted) {
            throw abortErrorFromSignal(executionSignal);
        }
        if (getActiveJobBrokerLease(brokerRun) !== activeLease) {
            throw new ScanCleanupEngineError('ENGINE_INVALID_REQUEST', 'Scan-cleanup engine requires an active broker lease');
        }
        if (generation !== shutdownGeneration) {
            throw new ScanCleanupEngineError('ENGINE_UNAVAILABLE', 'Scan-cleanup engine client shut down during startup');
        }
    };

    const hasBusyGroup = () =>
        [...leaseState.groups].some((candidate) => candidate.busy && !candidate.ending && !candidate.exited && !candidate.lane.exited);
    const liveIdleGroups = () =>
        [...leaseState.groups].filter((candidate) => !candidate.busy && !candidate.ending && !candidate.exited && !candidate.lane.exited);
    const retiringOnlyBytes = () => {
        let total = 0;
        for (const candidate of leaseState.retiringGroups) {
            if (!candidate.exited && !candidate.lane.exited) {
                total += candidate.retainedResidentBytes;
            }
        }
        return total;
    };

    const fallbackToSingle = async () => {
        if (!hasBusyGroup()) {
            const incompatibleThreads = [
                ...liveIdleGroups().filter((candidate) => candidate.variant === 'threads'),
                ...[...leaseState.retiringGroups].filter(
                    (candidate) => candidate.variant === 'threads' && !candidate.exited && !candidate.lane.exited,
                ),
            ];
            if (incompatibleThreads.length > 0) {
                await terminateLeaseGroups(
                    leaseState,
                    brokerRun,
                    incompatibleThreads,
                    'Scan-cleanup engine incompatible threaded worker exit could not be confirmed before replacement',
                    onUnprovenExitProof,
                );
                assertStillRunnable();
            }
        }
        return { selection: { variant: 'single' as const, threads: 1 }, runtime: null, wasmFileIdentity: null, warmGroup: undefined };
    };

    if (hasBusyGroup() || upperBoundThreads < 2) {
        return await fallbackToSingle();
    }

    let threadsRuntime: ReturnType<typeof resolveScanCleanupVariantRuntime>;
    try {
        threadsRuntime = resolveScanCleanupVariantRuntime('threads');
    } catch (error) {
        if (error instanceof ScanCleanupEngineError && error.code === 'ENGINE_UNAVAILABLE' && !isWasmIntegrityError(error)) {
            return await fallbackToSingle();
        }
        throw error;
    }
    const threadsWasmFileIdentity = await raceWithAbortSignal(readWasmFileIdentity(threadsRuntime.wasmPath), executionSignal);
    if (threadsWasmFileIdentity === null) {
        throw new WasmIntegrityError(threadsRuntime.wasmRole, 'WASM file is not a nonempty regular file');
    }
    assertStillRunnable();

    if (hasBusyGroup()) {
        return { selection: { variant: 'single', threads: 1 }, runtime: null, wasmFileIdentity: null, warmGroup: undefined };
    }

    const targetThreads = selectLargestFittingSingleFlightThreads({
        maxThreads: upperBoundThreads,
        actualPageResidentBytes: estimatedPageResidentBytes,
        producerReserveBytes,
        otherRetainedOrRetiringBytes: retiringOnlyBytes(),
        leaseResidentBytes,
    });
    if (targetThreads < 2) {
        return await fallbackToSingle();
    }

    const matchingWarmGroup =
        leaseState.sessionDepth > 0
            ? liveIdleGroups().find(
                  (candidate) =>
                      !candidate.faulted &&
                      !candidate.retireForMemoryPressure &&
                      candidate.variant === 'threads' &&
                      candidate.threads === targetThreads &&
                      candidate.wasmPath === threadsRuntime.wasmPath &&
                      candidate.wasmFileIdentity === threadsWasmFileIdentity &&
                      candidate.moduleSha256 === threadsRuntime.wasmSha256,
              )
            : undefined;

    if (matchingWarmGroup !== undefined) {
        const threadBytes = targetThreads * SCAN_CLEANUP_ENGINE_THREAD_RESIDENT_BYTES;
        const warmGroupCharge = Math.max(estimatedPageResidentBytes + threadBytes, matchingWarmGroup.retainedResidentBytes);
        const otherBytesWithAll = sumRetainedOrRetiringBytes(leaseState, matchingWarmGroup);
        if (warmGroupCharge + producerReserveBytes + otherBytesWithAll <= leaseResidentBytes) {
            return {
                selection: { variant: 'threads', threads: targetThreads },
                runtime: threadsRuntime,
                wasmFileIdentity: threadsWasmFileIdentity,
                warmGroup: matchingWarmGroup,
            };
        }
        if (warmGroupCharge + producerReserveBytes + retiringOnlyBytes() <= leaseResidentBytes) {
            const otherIdleGroups = liveIdleGroups().filter((candidate) => candidate !== matchingWarmGroup);
            await terminateLeaseGroups(
                leaseState,
                brokerRun,
                otherIdleGroups,
                'Scan-cleanup engine incompatible worker exit could not be confirmed before replacement',
                onUnprovenExitProof,
            );
            assertStillRunnable();
            if (
                !hasBusyGroup() &&
                !matchingWarmGroup.busy &&
                !matchingWarmGroup.ending &&
                !matchingWarmGroup.faulted &&
                !matchingWarmGroup.retireForMemoryPressure &&
                !matchingWarmGroup.exited &&
                !matchingWarmGroup.lane.exited &&
                warmGroupCharge + producerReserveBytes + sumRetainedOrRetiringBytes(leaseState, matchingWarmGroup) <= leaseResidentBytes
            ) {
                return {
                    selection: { variant: 'threads', threads: targetThreads },
                    runtime: threadsRuntime,
                    wasmFileIdentity: threadsWasmFileIdentity,
                    warmGroup: matchingWarmGroup,
                };
            }
        }
    }

    // Retire incompatible or over-budget idle groups before launching replacement.
    if (!hasBusyGroup()) {
        const idleGroupsToRetire = liveIdleGroups();
        if (idleGroupsToRetire.length > 0) {
            await terminateLeaseGroups(
                leaseState,
                brokerRun,
                idleGroupsToRetire,
                'Scan-cleanup engine incompatible worker exit could not be confirmed before replacement',
                onUnprovenExitProof,
            );
            assertStillRunnable();
        }
    }
    if (hasBusyGroup()) {
        return { selection: { variant: 'single', threads: 1 }, runtime: null, wasmFileIdentity: null, warmGroup: undefined };
    }

    const freshThreads = selectLargestFittingSingleFlightThreads({
        maxThreads: upperBoundThreads,
        actualPageResidentBytes: estimatedPageResidentBytes,
        producerReserveBytes,
        otherRetainedOrRetiringBytes: sumRetainedOrRetiringBytes(leaseState),
        leaseResidentBytes,
    });
    if (freshThreads >= 2) {
        return {
            selection: { variant: 'threads', threads: freshThreads },
            runtime: threadsRuntime,
            wasmFileIdentity: threadsWasmFileIdentity,
            warmGroup: undefined,
        };
    }
    return { selection: { variant: 'single', threads: 1 }, runtime: null, wasmFileIdentity: null, warmGroup: undefined };
}

/**
 * Runs a lease-bound scan-cleanup session that may reuse warm lanes across
 * multiple `runScanCleanupEngineCall` invocations under `brokerRun`, then
 * deterministically terminates every lane (controller and threads), registers
 * every exit proof with `brokerRun.onTerminationProof`, and awaits all exits
 * before returning.
 */
export async function withScanCleanupEngineSession<T>(
    brokerRun: IJobBrokerRunContext,
    fn: (sessionBrokerRun: IJobBrokerRunContext) => Promise<T>,
): Promise<T> {
    const activeLease = getActiveJobBrokerLease(brokerRun);
    if (activeLease === undefined) {
        throw new ScanCleanupEngineError('ENGINE_INVALID_REQUEST', 'Scan-cleanup engine session requires an active broker lease');
    }
    const leaseState = getOrCreateLeaseState(activeLease, brokerRun.broker);
    leaseState.sessionDepth += 1;
    let fnResult!: T;
    let fnError: unknown;
    let fnThrew = false;
    try {
        fnResult = await fn(brokerRun);
    } catch (error) {
        fnError = error;
        fnThrew = true;
    } finally {
        leaseState.sessionDepth -= 1;
    }
    let teardownError: unknown;
    if (leaseState.sessionDepth === 0) {
        try {
            const sessionGroups = [...new Set([...leaseState.groups, ...leaseState.retiringGroups])];
            await terminateLeaseGroups(
                leaseState,
                brokerRun,
                sessionGroups,
                'Scan-cleanup engine worker exit could not be confirmed at session close',
            );
        } catch (error) {
            teardownError = error;
        }
    }
    if (teardownError !== undefined) {
        if (fnThrew && getUnprovenNativeTerminationDetail(fnError) !== undefined) {
            throw fnError;
        }
        throw teardownError;
    }
    if (fnThrew) {
        throw fnError;
    }
    return fnResult;
}

/**
 * Terminates all idle warm-pooled scan-cleanup lanes (optionally scoped to a
 * specific broker) and awaits their exit proof so no worker or parked memory
 * outlives the caller's lifecycle.
 */
export async function drainScanCleanupWarmPool(broker?: JobBroker): Promise<void> {
    const toDrain = [...warmPoolGroups].filter((group) => broker === undefined || group.broker === broker);
    if (toDrain.length === 0) {
        return;
    }
    const proofs = toDrain.map((group) => {
        removeGroupFromWarmPool(group);
        return endManagedGroup(group).exitProof;
    });
    await Promise.all(proofs);
}

/**
 * Wraps a multi-page workflow (such as a desktop OCR job) that runs multiple
 * short-lived broker leases using `reuseWarmPool: true`. While any session is
 * active, idle scan-cleanup/ML lanes stay warm across leases; when the last
 * session for the broker finishes (or throws/cancels), all idle warm-pooled
 * lanes are terminated and awaited with exit proof.
 */
export async function withScanCleanupWarmPoolSession<T>(fn: () => Promise<T>, broker: JobBroker = mainJobBroker): Promise<T> {
    const nextDepth = (warmPoolSessionDepthByBroker.get(broker) ?? 0) + 1;
    warmPoolSessionDepthByBroker.set(broker, nextDepth);
    let result!: T;
    let failure: unknown;
    let failed = false;
    try {
        result = await fn();
    } catch (error) {
        failure = error;
        failed = true;
    } finally {
        const remaining = Math.max(0, (warmPoolSessionDepthByBroker.get(broker) ?? 1) - 1);
        if (remaining === 0) {
            warmPoolSessionDepthByBroker.delete(broker);
        } else {
            warmPoolSessionDepthByBroker.set(broker, remaining);
        }
    }
    if (!warmPoolSessionDepthByBroker.has(broker)) {
        await drainScanCleanupWarmPool(broker);
    }
    if (failed) {
        throw failure;
    }
    return result;
}

/**
 * Terminates and awaits exit of idle engine lanes still attached to a broker
 * lease. Call at phase boundaries (e.g. before PDF raster production resumes
 * or PDF combine begins) or in a lease's `finally` block when deterministic
 * exit before lease release is required.
 */
export async function releaseScanCleanupEngineLeaseWorkers(
    brokerRun: IJobBrokerRunContext,
    options?: { grownOnly?: boolean },
): Promise<void> {
    const leaseState = leaseStates.get(brokerRun.lease);
    if (!leaseState || (leaseState.groups.size === 0 && leaseState.retiringGroups.size === 0)) {
        return;
    }
    const grownOnly = options?.grownOnly === true;
    const idleGroups = [...leaseState.groups].filter(
        (group) =>
            !group.busy &&
            !group.ending &&
            (!grownOnly || group.retainedResidentBytes > SCAN_CLEANUP_ENGINE_HIGH_WATER_LINEAR_MEMORY_BYTES),
    );
    const groupsToJoin = [...new Set([...idleGroups, ...leaseState.retiringGroups])];
    await terminateLeaseGroups(
        leaseState,
        brokerRun,
        groupsToJoin,
        'Scan-cleanup engine worker exit could not be confirmed at lease release',
    );
}

/**
 * Frozen desktop Wasm scan-cleanup engine client entry point (Host A & Rayon Host B).
 * Selects Host B (`variant: 'threads'`, `min(cpuTokens, 4)` threads) when
 * `options.exclusivePage === true && options.cpuTokens >= 2`, otherwise Host A
 * (`variant: 'single'`). Runs under the caller's active broker lease
 * (`options.brokerRun`) and never acquires a lease of its own. All WASM
 * compilation, shared memory, and worker-thread ownership live inside the
 * `EVB Scan Cleanup engine` utility process; outside `withScanCleanupEngineSession`,
 * every lane is terminated and awaited before this call settles.
 */
export async function runScanCleanupEngineCall(
    request: IScanCleanupEngineRequest,
    options: IScanCleanupEngineCallOptions,
): Promise<IScanCleanupEngineResult> {
    const generation = shutdownGeneration;
    if (options.signal.aborted) {
        throw abortErrorFromSignal(options.signal);
    }
    const activeLease = getActiveJobBrokerLease(options.brokerRun);
    if (activeLease === undefined) {
        throw new ScanCleanupEngineError('ENGINE_INVALID_REQUEST', 'Scan-cleanup engine requires an active broker lease');
    }

    const singleFlightBandEligible =
        threadsTestOptionsOverride?.forceThreads === undefined &&
        options.exclusivePage !== true &&
        options.allowThreadedInSingleFlightBand === true;

    let staticSelection: { variant: TScanCleanupEngineVariant; threads: number } | null = null;
    let staticRuntime: IResolvedVariantRuntime | null = null;
    if (!singleFlightBandEligible) {
        staticSelection =
            threadsTestOptionsOverride?.forceThreads !== undefined
                ? {
                      variant: 'threads' as const,
                      threads: Math.max(1, Math.min(SCAN_CLEANUP_ENGINE_MAX_THREADS, Math.floor(threadsTestOptionsOverride.forceThreads))),
                  }
                : selectScanCleanupEngineVariant({
                      exclusivePage: options.exclusivePage,
                      cpuTokens: options.cpuTokens,
                  });
        staticRuntime = resolveScanCleanupVariantRuntime(staticSelection.variant);
    }

    const callId = nextCallId++;
    const { inputIdentities, estimatedPageResidentBytes } = await admitRequestBeforeDispatch(request, callId);
    if (options.signal.aborted) {
        throw abortErrorFromSignal(options.signal);
    }

    const producerReserveBytes =
        options.reservedProducerResidentBytes !== undefined && Number.isFinite(options.reservedProducerResidentBytes)
            ? Math.max(0, options.reservedProducerResidentBytes)
            : 0;
    const leaseResidentBytes = activeLease.resources.estimatedResidentBytes;
    const effectiveCpuTokens = resolveEffectiveSlotLimit(options.cpuTokens, activeLease);
    const upperBoundThreads = singleFlightBandEligible
        ? selectLargestFittingSingleFlightThreads({
              maxThreads: Math.min(effectiveCpuTokens, SCAN_CLEANUP_ENGINE_MAX_THREADS),
              actualPageResidentBytes: estimatedPageResidentBytes,
              producerReserveBytes,
              otherRetainedOrRetiringBytes: 0,
              leaseResidentBytes,
          })
        : staticSelection!.variant === 'threads'
          ? staticSelection!.threads
          : 1;

    const leaseState = getOrCreateLeaseState(activeLease, options.brokerRun.broker);
    const requestedSlotCost = upperBoundThreads;
    let heldSlotCost = await acquireLeaseSlot(leaseState, activeLease, options.cpuTokens, requestedSlotCost, options.signal);
    options.onSlotAdmitted?.();

    let unprovenExitProof: Promise<boolean> | null = null;
    const recordUnprovenExitProof = (proof: Promise<boolean>) => {
        unprovenExitProof = proof;
    };

    try {
        if (options.signal.aborted) {
            throw abortErrorFromSignal(options.signal);
        }
        if (getActiveJobBrokerLease(options.brokerRun) !== activeLease) {
            throw new ScanCleanupEngineError('ENGINE_INVALID_REQUEST', 'Scan-cleanup engine requires an active broker lease');
        }

        const execute = async (executionSignal: AbortSignal): Promise<IScanCleanupEngineResult> => {
            const ownership = await snapshotCallDestinationOwnership(request, callId);
            if (executionSignal.aborted) {
                throw abortErrorFromSignal(executionSignal);
            }
            const spillPaths = await prepareCallIpcSpillPaths(request, callId);
            const reuseWarmPool = options.reuseWarmPool === true;
            let selection: { variant: TScanCleanupEngineVariant; threads: number };
            let runtime: IResolvedVariantRuntime;
            let wasmFileIdentity: string;
            let group: IManagedEngineGroup | undefined;

            try {
                if (executionSignal.aborted) {
                    throw abortErrorFromSignal(executionSignal);
                }
                if (getActiveJobBrokerLease(options.brokerRun) !== activeLease) {
                    throw new ScanCleanupEngineError('ENGINE_INVALID_REQUEST', 'Scan-cleanup engine requires an active broker lease');
                }
                if (generation !== shutdownGeneration) {
                    throw new ScanCleanupEngineError('ENGINE_UNAVAILABLE', 'Scan-cleanup engine client shut down during startup');
                }

                if (singleFlightBandEligible) {
                    const resolved = await resolveSingleFlightBandSelection({
                        leaseState,
                        activeLease,
                        brokerRun: options.brokerRun,
                        executionSignal,
                        generation,
                        upperBoundThreads,
                        estimatedPageResidentBytes,
                        producerReserveBytes,
                        leaseResidentBytes,
                        onUnprovenExitProof: recordUnprovenExitProof,
                    });
                    selection = resolved.selection;
                    const finalSlotCost = selection.variant === 'threads' ? selection.threads : 1;
                    if (finalSlotCost < heldSlotCost) {
                        releaseLeaseSlot(leaseState, activeLease, heldSlotCost - finalSlotCost);
                        heldSlotCost = finalSlotCost;
                    }
                    if (resolved.runtime !== null && resolved.wasmFileIdentity !== null) {
                        runtime = resolved.runtime;
                        wasmFileIdentity = resolved.wasmFileIdentity;
                        group = resolved.warmGroup;
                    } else {
                        runtime = resolveScanCleanupVariantRuntime(selection.variant);
                        const identity = await raceWithAbortSignal(readWasmFileIdentity(runtime.wasmPath), executionSignal);
                        if (identity === null) {
                            throw new WasmIntegrityError(runtime.wasmRole, 'WASM file is not a nonempty regular file');
                        }
                        wasmFileIdentity = identity;
                        if (executionSignal.aborted) {
                            throw abortErrorFromSignal(executionSignal);
                        }
                        if (getActiveJobBrokerLease(options.brokerRun) !== activeLease) {
                            throw new ScanCleanupEngineError(
                                'ENGINE_INVALID_REQUEST',
                                'Scan-cleanup engine requires an active broker lease',
                            );
                        }
                        if (generation !== shutdownGeneration) {
                            throw new ScanCleanupEngineError('ENGINE_UNAVAILABLE', 'Scan-cleanup engine client shut down during startup');
                        }
                    }
                } else {
                    selection = staticSelection!;
                    runtime = staticRuntime!;
                    // A replaced file at the same path gets a new witness, so it misses warm groups and re-enters verification.
                    const identity = await raceWithAbortSignal(readWasmFileIdentity(runtime.wasmPath), executionSignal);
                    if (identity === null) {
                        throw new WasmIntegrityError(runtime.wasmRole, 'WASM file is not a nonempty regular file');
                    }
                    wasmFileIdentity = identity;
                    if (executionSignal.aborted) {
                        throw abortErrorFromSignal(executionSignal);
                    }
                    if (getActiveJobBrokerLease(options.brokerRun) !== activeLease) {
                        throw new ScanCleanupEngineError('ENGINE_INVALID_REQUEST', 'Scan-cleanup engine requires an active broker lease');
                    }
                    if (generation !== shutdownGeneration) {
                        throw new ScanCleanupEngineError('ENGINE_UNAVAILABLE', 'Scan-cleanup engine client shut down during startup');
                    }
                }

                const { wasmRole, wasmPath, wasmSha256 } = runtime;
                let borrowedFromWarmPool = false;
                if (group === undefined && (!singleFlightBandEligible || selection.variant === 'single')) {
                    group =
                        leaseState.sessionDepth > 0
                            ? [...leaseState.groups].find(
                                  (candidate) =>
                                      !candidate.busy &&
                                      !candidate.ending &&
                                      !candidate.faulted &&
                                      !candidate.retireForMemoryPressure &&
                                      !candidate.exited &&
                                      !candidate.lane.exited &&
                                      candidate.variant === selection.variant &&
                                      candidate.threads === selection.threads &&
                                      candidate.wasmPath === wasmPath &&
                                      candidate.wasmFileIdentity === wasmFileIdentity &&
                                      candidate.moduleSha256 === wasmSha256,
                              )
                            : undefined;
                    if (group === undefined && reuseWarmPool && leaseState.sessionDepth === 0) {
                        group = [...warmPoolGroups].find(
                            (candidate) =>
                                candidate.broker === options.brokerRun.broker &&
                                !candidate.busy &&
                                !candidate.ending &&
                                !candidate.faulted &&
                                !candidate.retireForMemoryPressure &&
                                !candidate.exited &&
                                !candidate.lane.exited &&
                                candidate.variant === selection.variant &&
                                candidate.threads === selection.threads &&
                                candidate.wasmPath === wasmPath &&
                                candidate.wasmFileIdentity === wasmFileIdentity &&
                                candidate.moduleSha256 === wasmSha256,
                        );
                        if (group !== undefined) {
                            borrowedFromWarmPool = true;
                        }
                    }
                }
                if (group) {
                    if (borrowedFromWarmPool) {
                        removeGroupFromWarmPool(group);
                        group.activeLease = activeLease;
                        group.leaseState = leaseState;
                        group.busy = true;
                        group.slotCost = heldSlotCost;
                        leaseState.groups.add(group);
                        if (group.parkedMemory?.live) {
                            const coveredBudgetBytes = Math.max(0, activeLease.resources.estimatedResidentBytes - producerReserveBytes);
                            attachGroupWarmMemory(
                                group,
                                options.brokerRun.broker,
                                activeLease,
                                Math.max(
                                    coveredBudgetBytes,
                                    Math.min(activeLease.resources.estimatedResidentBytes, group.retainedResidentBytes),
                                ),
                                group.retainedResidentBytes,
                            );
                        }
                    } else {
                        group.busy = true;
                        group.slotCost = heldSlotCost;
                        registerGroupExitProof(group, options.brokerRun);
                    }
                } else {
                    const slotLimit = resolveEffectiveSlotLimit(options.cpuTokens, activeLease);
                    while (leaseState.activeSlots > slotLimit && leaseState.retiringGroups.size > 0) {
                        const retiringProofs = [...leaseState.retiringGroups].map((candidate) => candidate.exitProof);
                        await raceWithAbortSignal(Promise.race(retiringProofs), executionSignal);
                        if (executionSignal.aborted) {
                            throw abortErrorFromSignal(executionSignal);
                        }
                        if (getActiveJobBrokerLease(options.brokerRun) !== activeLease) {
                            throw new ScanCleanupEngineError(
                                'ENGINE_INVALID_REQUEST',
                                'Scan-cleanup engine requires an active broker lease',
                            );
                        }
                        if (generation !== shutdownGeneration) {
                            throw new ScanCleanupEngineError('ENGINE_UNAVAILABLE', 'Scan-cleanup engine client shut down during startup');
                        }
                    }
                    group = await openManagedEngineGroup(
                        leaseState,
                        selection,
                        wasmRole,
                        wasmPath,
                        wasmFileIdentity,
                        wasmSha256,
                        threadsTestOptionsOverride?.maximumMemoryPages,
                        generation,
                        activeLease,
                        heldSlotCost,
                        executionSignal,
                        options.brokerRun,
                        leaseState.sessionDepth > 0 || !reuseWarmPool,
                        recordUnprovenExitProof,
                    );
                }
            } catch (error) {
                await cleanupIpcSpillPaths(spillPaths);
                throw error;
            }
            return dispatchCallOnGroup(
                leaseState,
                group,
                callId,
                request,
                ownership,
                inputIdentities,
                spillPaths,
                executionSignal,
                options.brokerRun,
                recordUnprovenExitProof,
                {
                    ...(options.onProgress === undefined ? {} : { onProgress: options.onProgress }),
                    ...(options.hasMoreWorkInChunk === undefined ? {} : { hasMoreWorkInChunk: options.hasMoreWorkInChunk }),
                    ...(options.reservedProducerResidentBytes === undefined
                        ? {}
                        : { reservedProducerResidentBytes: options.reservedProducerResidentBytes }),
                    ...(reuseWarmPool ? { reuseWarmPool: true } : {}),
                },
            );
        };

        if (options.timeoutMs !== undefined) {
            return await runWithAdmittedExecutionTimeout(
                {
                    timeoutMs: options.timeoutMs,
                    label: `evb-scan-cleanup(${request.operation})`,
                    signal: options.signal,
                },
                execute,
            );
        }

        return await execute(options.signal);
    } finally {
        const deferredProof = unprovenExitProof as Promise<boolean> | null;
        if (deferredProof !== null) {
            void deferredProof.finally(() => {
                releaseLeaseSlot(leaseState, activeLease, heldSlotCost);
            });
        } else {
            releaseLeaseSlot(leaseState, activeLease, heldSlotCost);
        }
    }
}

/** Terminates all live engine lanes (used on app quit / tests). */
export async function shutdownScanCleanupEngineClient(): Promise<void> {
    shutdownGeneration += 1;
    unregisterHostMemoryPressureListener?.();
    unregisterHostMemoryPressureListener = null;
    unregisterFamilyIdleLanePolicy?.();
    unregisterFamilyIdleLanePolicy = null;
    warmPoolSessionDepthByBroker.clear();
    for (const unregister of brokerMemoryReclaimers.values()) {
        unregister();
    }
    brokerMemoryReclaimers.clear();
    const retiredSpillRoot = activeSpillRoot;
    activeSpillRoot = null;
    if (retiredSpillRoot !== null) {
        retiredSpillRoot.retired = true;
    }
    const proofs: Array<Promise<boolean>> = [];
    for (const group of [...allLiveGroups]) {
        const { exitProof } = endManagedGroup(group);
        proofs.push(exitProof);
    }
    await Promise.all(proofs);
    if (retiredSpillRoot !== null) {
        await Promise.all([...retiredSpillRoot.pendingCallCleanups]);
        await maybeRemoveSpillRoot(retiredSpillRoot);
    }
}

export function setScanCleanupEngineLaneOpenerForTests(opener: TScanCleanupEngineLaneOpener | null): void {
    laneOpenerOverride = opener;
}

export function setScanCleanupEngineThreadsTestOptionsForTests(options: IScanCleanupEngineThreadsTestOptions | null): void {
    threadsTestOptionsOverride = options;
}

export function setScanCleanupEngineSystemMemoryInfoReaderForTests(reader: (() => ISystemMemoryInfo | null) | null): void {
    systemMemoryInfoReaderOverride = reader;
}

export function getScanCleanupEngineStatsForTests() {
    return {
        liveWorkers: allLiveGroups.size,
        warmPoolWorkers: warmPoolGroups.size,
        totalWorkersSpawned,
        totalWorkersRecycled,
    };
}

export function resetScanCleanupEngineStatsForTests(): void {
    totalWorkersSpawned = 0;
    totalWorkersRecycled = 0;
}
