import {randomBytes, randomUUID} from 'node:crypto';
import {existsSync} from 'node:fs';
import {chmod, mkdir, mkdtemp, open, readFile, rm, stat, statfs, type FileHandle} from 'node:fs/promises';
import {dirname, extname, join, resolve} from 'node:path';
import {fileURLToPath} from 'node:url';
import {
    app,
    BrowserWindow,
    MessageChannelMain,
    session,
    webContents as electronWebContents,
    type MessagePortMain,
    type Session,
    type WebContents,
} from 'electron';
import {
    PDF_RASTER_DEFAULT_MAX_AGGREGATE_READ_BYTES,
    PDF_RASTER_DEFAULT_MAX_DIMENSION_PX,
    PDF_RASTER_DEFAULT_MAX_PIXELS,
    PDF_RASTER_DEFAULT_MAX_SINGLE_RANGE_SPAN_BYTES,
    PDF_RASTER_DEFAULT_MAX_UNIQUE_RANGE_BYTES,
    PDF_RASTER_LIMIT_PRESETS,
    PDF_RASTER_MAX_OUTSTANDING_RANGE_REQUESTS,
    PDF_RASTER_MAX_RANGE_READ_BYTES,
    PDF_RASTER_MIN_TILE_CAP_PX,
    PDF_RASTER_PILOT_TILE_CAP_PX,
    PDF_RASTER_PORT_CHANNEL,
    PDF_RASTER_PROTOCOL_VERSION,
    parsePdfRasterRendererToMainMessage,
    type IPdfRasterBox,
    type IPdfRasterLimitPreset,
    type IPdfRasterOpenLimits,
    type IPdfRasterRegion,
    type TPdfRasterAnnotationMode,
    type TPdfRasterChannels,
    type TPdfRasterFailureCode,
    type TPdfRasterFailureStage,
    type TPdfRasterIntent,
    type TPdfRasterLayerPolicy,
    type TPdfRasterLimitPresetName,
    type TPdfRasterMainToRendererMessage,
    type TPdfRasterQuarterRotation,
    type TPdfRasterRendererToMainMessage,
} from '@contracts/pdfRasterJob';
import {computePnmByteLength, parsePnmHeader, type IPnmHeaderInfo} from '@ocr-core/ppmRaster';
import {normalizePdfPageRotation, resolvePdfRasterDimensions} from '@pdf-core/popplerPageGeometry';
import {resolveNativePageOpsPath} from '@electron/features/page-ops/public/nativePageOpsPath';
import {runDesktopPageOpsRenderPageToNetpbm, runDesktopPageOpsWasm} from '@electron/native-tools/pdfPageOpsWorkerClient';
import {PdfPageOpsNativeError, resolvePdfTileWasmPath} from '@node-runtime/pdfPageOpsHost';
import {PdfDerivedViewError, type IPdfDerivedView} from '@electron/pdf/pdfDerivedView';
import {
    getActiveJobBrokerLease,
    mainJobBroker,
    type IJobBrokerLease,
    type IJobBrokerRunContext,
    type IJobResourceVector,
    type JobBroker,
    type TJobBrokerPriority,
} from '@electron/resources/jobBroker';
import {abortErrorFromSignal, isAbortError} from '@electron/utils/abort';
import {getAppTempDir} from '@electron/utils/appTempDir';
import {createLogger} from '@electron/utils/createLogger';
import {getErrorMessage} from '@electron/utils/error';
import {isSameFileIdentity, readFileIdentity, type IFileIdentity} from '@electron/utils/fileIdentity';
import {getUnprovenNativeTerminationDetail, markUnprovenNativeTermination} from '@electron/utils/nativeTerminationProof';
import {isRecordedProcessRunning, readProcessStartTime, startTimesMatch} from '@electron/utils/processIdentity';

const logger = createLogger('pdf-raster-host');

export const PDF_RASTER_HOST_ORIGIN = 'https://pdf-raster.invalid';
const PDF_RASTER_HOST_NAME = 'pdf-raster.invalid';
const PDF_RASTER_ENTRY_URL = `${PDF_RASTER_HOST_ORIGIN}/index.html`;
const PDF_RASTER_BLOB_PREFIX = `blob:${PDF_RASTER_HOST_ORIGIN}/`;
const PDF_RASTER_CSP = [
    "default-src 'none'",
    "script-src 'self' 'wasm-unsafe-eval'",
    "worker-src 'self'",
    "connect-src 'self' blob:",
    "img-src 'self' blob: data:",
    "font-src 'self' data:",
    "object-src 'none'",
    "base-uri 'none'",
    "frame-ancestors 'none'",
    "form-action 'none'",
].join('; ');

export {PDF_RASTER_LIMIT_PRESETS};
export type {IPdfRasterLimitPreset, TPdfRasterLayerPolicy, TPdfRasterLimitPresetName};

const MIB = 1024 * 1024;
const RENDERER_BASELINE_RESIDENT_BYTES = 96 * MIB;
const PDF_RASTER_WORKING_SET_RESIDENT_BYTES = 32 * MIB;
const COMPLEXITY_LARGE_PAGE_SURCHARGE_BYTES = 112 * MIB;
const COMPLEXITY_TRANSPARENCY_SURCHARGE_BYTES = 256 * MIB;
const COMPLEXITY_MAX_IMAGE_SURCHARGE_BYTES = 128 * MIB;
export const PDF_RASTER_COMPLEXITY_EXCLUSIVE_THRESHOLD_BYTES = 384 * MIB;
const SESSION_SCRATCH_OVERHEAD_BYTES = 16 * MIB;
const DEFAULT_MIN_FREE_DISK_HEADROOM_BYTES = 64 * MIB;
export const PDF_RASTER_DEFAULT_MAX_SCRATCH_BYTES = 1024 * MIB;
const DEFAULT_OPEN_TIMEOUT_MS = 30_000;
const DEFAULT_PAGE_TIMEOUT_MS = 120_000;
const DEFAULT_COOPERATIVE_SHUTDOWN_MS = 1_500;
const DEFAULT_GRACE_EXIT_MS = 1_500;
const DEFAULT_SIGTERM_WAIT_MS = 1_000;
const DEFAULT_SIGKILL_WAIT_MS = 1_500;
const EXIT_POLL_INTERVAL_MS = 25;
const WORKING_SET_POLL_INTERVAL_MS = 50;

const MIME_TYPES = new Map<string, string>([
    ['.html', 'text/html; charset=utf-8'],
    ['.js', 'text/javascript; charset=utf-8'],
    ['.wasm', 'application/wasm'],
]);

const STATIC_ENTRY_FILES = new Map<string, string>([
    ['/', 'index.html'],
    ['/index.html', 'index.html'],
    ['/entry.js', 'entry.js'],
    ['/rangePdf.worker.js', 'rangePdf.worker.js'],
    ['/sink.worker.js', 'sink.worker.js'],
]);

export class PdfRasterHostError extends Error {
    readonly stage: TPdfRasterFailureStage;
    readonly code: TPdfRasterFailureCode;
    readonly canceled: boolean;

    constructor(stage: TPdfRasterFailureStage, code: TPdfRasterFailureCode, message: string, options?: {cause?: unknown}) {
        super(message, options);
        this.name = code === 'CANCELED' ? 'AbortError' : 'PdfRasterHostError';
        this.stage = stage;
        this.code = code;
        this.canceled = code === 'CANCELED';
    }
}

export interface IPdfRasterHostProcessOps {
    getAllWebContents: () => ReadonlyArray<Pick<WebContents, 'id' | 'isDestroyed' | 'getOSProcessId'>>;
    readProcessStartTime: (pid: number) => Promise<string | null>;
    isRecordedProcessRunning: (pid: number, startTime: string) => Promise<boolean>;
    killPid: (pid: number, signal: NodeJS.Signals) => void;
    delay: (ms: number) => Promise<void>;
    now: () => number;
}

const defaultProcessOps: IPdfRasterHostProcessOps = {
    getAllWebContents: () => electronWebContents.getAllWebContents(),
    readProcessStartTime,
    // Exact renderer proof must keep access-denied process identities unproven.
    isRecordedProcessRunning,
    killPid: (pid, signal) => {
        process.kill(pid, signal);
    },
    delay: (ms) => new Promise((resolveDelay) => setTimeout(resolveDelay, ms)),
    now: () => Date.now(),
};

export interface IPdfRasterPageComplexity {
    pagePixels: number;
    hasTransparencyGroup: boolean;
    inventoryComplete: boolean;
    largestImagesDecodedBytes: readonly [number, number];
}

export interface IPdfRasterPageProbeRequest {
    page: number;
    timeoutMs?: number;
    signal?: AbortSignal;
}

export interface IPdfRasterPageProbeResult {
    seq: number;
    page: number;
    view: [number, number, number, number];
    userUnit: number;
    rotate: TPdfRasterQuarterRotation;
}

export interface IOpenPdfRasterJobOptions {
    sourcePath: string;
    /** Optional private derived view (D20/D23); pins witness, currency check, and registers K1 renderer exit proof before launch. */
    derivedView?: IPdfDerivedView;
    revisionId?: string;
    /** Optional pre-captured source witness; verified at open, every read, and every page completion. */
    expectedSourceWitness?: IFileIdentity;
    /** Optional document-store revision currency check invoked at open, reads, and page acceptance. */
    assertRevisionCurrent?: () => Promise<void>;
    /** Existing enclosing broker run context (no nested bulk reservation is created). */
    brokerRun?: IJobBrokerRunContext;
    /** Standalone broker used when `brokerRun` is absent; defaults to `mainJobBroker`. */
    broker?: JobBroker;
    ownerId?: string;
    priority?: TJobBrokerPriority;
    /** Optional memory allowance ceiling in bytes; shrinks `maxTilePx` when tight. */
    memoryAllowanceBytes?: number;
    /** Maximum bytes allowed for job scratch (single-write staged PNM + session metadata + retained caller pages). */
    maxScratchBytes?: number;
    /** Minimum free disk headroom required on the scratch volume after charging this job. */
    minFreeDiskHeadroomBytes?: number;
    /** Optional root directory under which this job allocates its private 0700 directory. */
    scratchRoot?: string;
    /** Named caller-limit preset (D22); explicit `limits` fields override preset values. */
    limitPreset?: TPdfRasterLimitPresetName;
    /** Optional job-wide cumulative pixel cap across all rendered pages (e.g. Print 64M total). */
    maxJobTotalPixels?: number;
    /** Optional explicit limits overriding defaults (still clamped to protocol invariants). */
    limits?: Partial<Omit<IPdfRasterOpenLimits, 'maxOutstandingRangeRequests'>>;
    /** Optional page complexity used ONLY to size standalone lease admission (D21); each `renderPage` resolves its own per-page complexity. */
    complexity?: IPdfRasterPageComplexity;
    /** Optional isolated flight gate (defaults to the process-wide `PdfRasterFlightGate`). */
    flightGate?: PdfRasterFlightGate;
    openTimeoutMs?: number;
    cooperativeShutdownMs?: number;
    graceExitMs?: number;
    sigtermWaitMs?: number;
    sigkillWaitMs?: number;
    lateExitPollMs?: number;
    signal?: AbortSignal;
    /** Explicit raster bundle directory for tests or custom packaging. */
    assetsDir?: string;
    /** Optional hook invoked right before renderer open (testing/diagnostics). */
    onRendererReady?: (info: {jobId: string; rendererPid: number; rendererStartTime: string; webContents: WebContents}) => void;
    /** Optional hook invoked right after main writes a streamed tile to the staged file (testing/diagnostics). */
    onPageTileWritten?: (info: {jobId: string; seq: number; page: number; tileIndex: number; targetPath: string}) => void;
    /** Optional test injection for OS process inspection/signaling. */
    processOps?: Partial<IPdfRasterHostProcessOps>;
}

export interface IPdfRasterPageRequest {
    page: number;
    box: IPdfRasterBox;
    rotation: TPdfRasterQuarterRotation;
    userUnit: number;
    dpi: number;
    region?: IPdfRasterRegion;
    intent?: TPdfRasterIntent;
    /** Optional layer visibility policy; defaults to `'intent-usage'`. */
    layerPolicy?: TPdfRasterLayerPolicy;
    annotations?: TPdfRasterAnnotationMode;
    channels?: TPdfRasterChannels;
    /** Optional page complexity metadata for D21 admission; missing complexity counts as `hasTransparencyGroup: true`. */
    complexity?: IPdfRasterPageComplexity | undefined;
    timeoutMs?: number;
    /** Bytes already retained on disk by caller from earlier pages in this job (charged against scratch budget). */
    retainedCallerPagesBytes?: number;
    signal?: AbortSignal;
}

export interface IPdfRasterPageResult {
    seq: number;
    page: number;
    outputPath: string;
    width: number;
    height: number;
    channels: TPdfRasterChannels;
    format: 'P5' | 'P6';
    bytes: number;
    headerBytes: number;
    renderDurationMs: number;
    downloadDurationMs: number;
    verifyDurationMs: number;
    totalDurationMs: number;
    rendererWorkingSetKb: number | null;
}

export interface IPdfRasterJobMetrics {
    jobId: string;
    rendererPid: number;
    rendererStartTime: string;
    engineIdentity: string;
    rangeRequests: number;
    aggregateReadBytes: number;
    uniqueReadBytes: number;
    pagesRendered: number;
    peakScratchReservedBytes: number;
    peakRendererWorkingSetKb: number;
    rendererWorkingSetSamples?: number;
    openDurationMs: number;
    closeDurationMs: number | null;
    terminationProven: boolean | null;
}

export interface IPdfRasterCloseResult {
    terminationProven: boolean;
    closeDurationMs: number;
    scratchRemoved: boolean;
    stagedDir: string;
}

export interface IPdfRasterJob {
    readonly jobId: string;
    readonly revisionId: string;
    readonly numPages: number;
    readonly rendererPid: number;
    readonly rendererStartTime: string;
    readonly engineIdentity: string;
    readonly stagedDir: string;
    readonly sourceWitness: IFileIdentity;
    readonly isClosed?: boolean;
    probePage?(request: IPdfRasterPageProbeRequest): Promise<IPdfRasterPageProbeResult>;
    renderPage(request: IPdfRasterPageRequest): Promise<IPdfRasterPageResult>;
    getMetrics(): IPdfRasterJobMetrics;
    close(options?: {keepStagedOutputs?: boolean; reason?: string}): Promise<IPdfRasterCloseResult>;
    cleanupStagedOutputs(): Promise<void>;
}

interface IRangeInterval {
    begin: number;
    end: number;
}

function addUniqueByteInterval(intervals: IRangeInterval[], begin: number, end: number) {
    if (end <= begin) {
        return 0;
    }
    let added = end - begin;
    const next: IRangeInterval[] = [];
    let mergedBegin = begin;
    let mergedEnd = end;
    let inserted = false;
    for (const current of intervals) {
        if (current.end < mergedBegin) {
            next.push(current);
            continue;
        }
        if (current.begin > mergedEnd) {
            if (!inserted) {
                next.push({begin: mergedBegin, end: mergedEnd});
                inserted = true;
            }
            next.push(current);
            continue;
        }
        const overlapBegin = Math.max(current.begin, begin);
        const overlapEnd = Math.min(current.end, end);
        if (overlapEnd > overlapBegin) {
            added -= overlapEnd - overlapBegin;
        }
        mergedBegin = Math.min(mergedBegin, current.begin);
        mergedEnd = Math.max(mergedEnd, current.end);
    }
    if (!inserted) {
        next.push({begin: mergedBegin, end: mergedEnd});
    }
    intervals.splice(0, intervals.length, ...next);
    return Math.max(0, added);
}

/**
 * Resolves the pilot tile cap (`<= 1024px`) and shrinks it when the caller
 * supplies a tighter memory allowance.
 */
export function resolvePdfRasterTileCapPx(requestedMaxTilePx?: number, memoryAllowanceBytes?: number) {
    let cap = Math.min(
        PDF_RASTER_PILOT_TILE_CAP_PX,
        Math.max(PDF_RASTER_MIN_TILE_CAP_PX, Math.trunc(requestedMaxTilePx ?? PDF_RASTER_PILOT_TILE_CAP_PX)),
    );
    if (memoryAllowanceBytes !== undefined && Number.isFinite(memoryAllowanceBytes) && memoryAllowanceBytes > 0) {
        const fixedOverhead =
            RENDERER_BASELINE_RESIDENT_BYTES + PDF_RASTER_WORKING_SET_RESIDENT_BYTES + 2 * PDF_RASTER_MAX_RANGE_READ_BYTES;
        const tileBudget = memoryAllowanceBytes - fixedOverhead;
        if (tileBudget < 12 * MIB) {
            // 3 surfaces (canvas + readback + transfer/copy) * 4 bytes/pixel = 12 bytes/pixel
            const maxTileSide = Math.floor(Math.sqrt(Math.max(0, tileBudget) / 12));
            const powerOfTwo = maxTileSide >= 512 ? 512 : maxTileSide >= 256 ? 256 : maxTileSide >= 128 ? 128 : PDF_RASTER_MIN_TILE_CAP_PX;
            cap = Math.min(cap, powerOfTwo);
        }
    }
    return Math.max(PDF_RASTER_MIN_TILE_CAP_PX, Math.min(PDF_RASTER_PILOT_TILE_CAP_PX, cap));
}

export function resolvePdfRasterOpenLimits(
    overrides: Partial<Omit<IPdfRasterOpenLimits, 'maxOutstandingRangeRequests'>> | undefined,
    memoryAllowanceBytes?: number,
): IPdfRasterOpenLimits {
    const maxRangeReadBytes = Math.max(
        64 * 1024,
        Math.min(PDF_RASTER_MAX_RANGE_READ_BYTES, Math.trunc(overrides?.maxRangeReadBytes ?? PDF_RASTER_MAX_RANGE_READ_BYTES)),
    );
    const maxTilePx = resolvePdfRasterTileCapPx(overrides?.maxTilePx, memoryAllowanceBytes);
    const maxDimensionPx = Math.max(1, Math.trunc(overrides?.maxDimensionPx ?? PDF_RASTER_DEFAULT_MAX_DIMENSION_PX));
    const maxPixels = Math.max(1, Math.trunc(overrides?.maxPixels ?? PDF_RASTER_DEFAULT_MAX_PIXELS));
    const maxAggregateReadBytes = Math.max(
        maxRangeReadBytes * 2,
        Math.trunc(overrides?.maxAggregateReadBytes ?? PDF_RASTER_DEFAULT_MAX_AGGREGATE_READ_BYTES),
    );
    const maxUniqueRangeBytes = Math.max(
        maxRangeReadBytes * 2,
        Math.min(maxAggregateReadBytes, Math.trunc(overrides?.maxUniqueRangeBytes ?? PDF_RASTER_DEFAULT_MAX_UNIQUE_RANGE_BYTES)),
    );
    const maxSingleRangeSpanBytes = Math.max(
        maxRangeReadBytes,
        Math.min(maxUniqueRangeBytes, Math.trunc(overrides?.maxSingleRangeSpanBytes ?? PDF_RASTER_DEFAULT_MAX_SINGLE_RANGE_SPAN_BYTES)),
    );
    return {
        maxRangeReadBytes,
        maxOutstandingRangeRequests: PDF_RASTER_MAX_OUTSTANDING_RANGE_REQUESTS,
        maxAggregateReadBytes,
        maxUniqueRangeBytes,
        maxSingleRangeSpanBytes,
        maxTilePx,
        maxDimensionPx,
        maxPixels,
    };
}

function clampDecodedImageBytes(value: number) {
    if (typeof value !== 'number' || !Number.isFinite(value)) {
        return COMPLEXITY_MAX_IMAGE_SURCHARGE_BYTES;
    }
    return Math.min(COMPLEXITY_MAX_IMAGE_SURCHARGE_BYTES, Math.max(0, Math.trunc(value)));
}

export function resolvePdfRasterLimitPreset(preset: TPdfRasterLimitPresetName): IPdfRasterLimitPreset {
    return {...PDF_RASTER_LIMIT_PRESETS[preset]};
}

/**
 * Charge the isolated renderer, Rust worker and prepared page, tile
 * buffers in WASM and in transit, row scratch and bounded range IPC.
 */
export function estimatePdfRasterResources(limits: IPdfRasterOpenLimits): IJobResourceVector {
    const tileRgbaBytes = limits.maxTilePx * limits.maxTilePx * 4;
    const tileSurfacesBytes = tileRgbaBytes * 3;
    const rowScratchBytes = limits.maxTilePx * 3;
    const rangeMessageBytes = limits.maxRangeReadBytes * 2;
    return {
        cpuTokens: 1,
        estimatedResidentBytes:
            RENDERER_BASELINE_RESIDENT_BYTES +
            PDF_RASTER_WORKING_SET_RESIDENT_BYTES +
            tileSurfacesBytes +
            rowScratchBytes +
            rangeMessageBytes,
        nativeProcesses: 1,
        ioWeight: 2,
    };
}

/**
 * Complexity-aware page memory estimate (D21):
 * base host estimate
 * + 112 MiB when the page exceeds 45 MP
 * + 256 MiB when the page has a transparency/soft-mask group, its inventory is
 *   incomplete, or complexity metadata is missing
 * + min(decodedBytes, 128 MiB) for each of the two largest images.
 */
export function estimatePdfRasterPageResources(limits: IPdfRasterOpenLimits, complexity?: IPdfRasterPageComplexity): IJobResourceVector {
    const base = estimatePdfRasterResources(limits);
    if (complexity === undefined) {
        return {
            ...base,
            estimatedResidentBytes: base.estimatedResidentBytes + COMPLEXITY_TRANSPARENCY_SURCHARGE_BYTES,
        };
    }
    const pagePixels = Number.isFinite(complexity.pagePixels) && complexity.pagePixels > 0 ? complexity.pagePixels : 0;
    const largePageSurcharge = pagePixels > PDF_RASTER_DEFAULT_MAX_PIXELS ? COMPLEXITY_LARGE_PAGE_SURCHARGE_BYTES : 0;
    const transparencySurcharge =
        complexity.hasTransparencyGroup || !complexity.inventoryComplete ? COMPLEXITY_TRANSPARENCY_SURCHARGE_BYTES : 0;
    const largestImages = Array.isArray(complexity.largestImagesDecodedBytes) ? complexity.largestImagesDecodedBytes : [0, 0];
    const imageSurcharge = clampDecodedImageBytes(largestImages[0] ?? 0) + clampDecodedImageBytes(largestImages[1] ?? 0);
    return {
        ...base,
        estimatedResidentBytes: base.estimatedResidentBytes + largePageSurcharge + transparencySurcharge + imageSurcharge,
    };
}

function resolveEffectivePageComplexity(pagePixels: number, complexity?: IPdfRasterPageComplexity): IPdfRasterPageComplexity {
    const normalizedPixels = Number.isFinite(pagePixels) && pagePixels > 0 ? Math.trunc(pagePixels) : 0;
    if (complexity !== undefined) {
        return {
            ...complexity,
            pagePixels: Math.max(
                normalizedPixels,
                Number.isFinite(complexity.pagePixels) ? Math.trunc(complexity.pagePixels) : normalizedPixels,
            ),
        };
    }
    return {
        pagePixels: normalizedPixels,
        hasTransparencyGroup: true,
        inventoryComplete: false,
        largestImagesDecodedBytes: [0, 0],
    };
}

function isSourceReplacedError(error: unknown): boolean {
    if (error instanceof PdfRasterHostError) {
        return error.code === 'SOURCE_REPLACED';
    }
    if (error instanceof PdfDerivedViewError) {
        return error.code === 'SOURCE_REPLACED';
    }
    return error instanceof Error && 'code' in error && (error as {code?: unknown}).code === 'SOURCE_REPLACED';
}

interface IFlightWaiter {
    exclusive: boolean;
    grant: () => void;
    reject: (error: Error) => void;
    removeAbortListener: () => void;
}

/**
 * Reader-writer flight gate ensuring pages estimated above 384 MiB render
 * completely alone with no sibling raster page in flight (D21).
 */
export class PdfRasterFlightGate {
    private sharedActive = 0;
    private exclusiveActive = false;
    private unprovenExclusiveHold = false;
    private unprovenError: Error | null = null;
    private activeExclusiveRelease: (() => void) | null = null;
    private readonly waiters: IFlightWaiter[] = [];

    acquireShared(signal?: AbortSignal): Promise<() => void> {
        if (signal?.aborted) {
            return Promise.reject(abortErrorFromSignal(signal));
        }
        if (this.unprovenExclusiveHold) {
            return Promise.reject(this.createUnprovenHoldError());
        }
        const hasExclusiveWaiter = this.waiters.some((waiter) => waiter.exclusive);
        if (!this.exclusiveActive && !hasExclusiveWaiter) {
            this.sharedActive += 1;
            return Promise.resolve(this.createRelease(false));
        }
        return this.enqueue(false, signal);
    }

    acquireExclusive(signal?: AbortSignal): Promise<() => void> {
        if (signal?.aborted) {
            return Promise.reject(abortErrorFromSignal(signal));
        }
        if (this.unprovenExclusiveHold) {
            return Promise.reject(this.createUnprovenHoldError());
        }
        if (!this.exclusiveActive && this.sharedActive === 0) {
            this.exclusiveActive = true;
            return Promise.resolve(this.createRelease(true));
        }
        return this.enqueue(true, signal);
    }

    /**
     * Marks an active exclusive hold as poisoned after `TERMINATION_UNPROVEN`:
     * rejects all queued waiters and future acquisitions while retaining the
     * failed exclusive slot, clearing only if/when a late exit proof resolves
     * `true` and releases that exact held slot.
     */
    markExclusiveHoldUnproven(error: Error | string, lateExitProof?: Promise<boolean>) {
        if (!this.exclusiveActive) {
            return;
        }
        const heldRelease = this.activeExclusiveRelease;
        this.unprovenExclusiveHold = true;
        this.unprovenError = error instanceof Error ? error : new PdfRasterHostError('render', 'TERMINATION_UNPROVEN', error);
        const queuedWaiters = this.waiters.splice(0, this.waiters.length);
        for (const waiter of queuedWaiters) {
            waiter.reject(this.createUnprovenHoldError());
        }
        if (lateExitProof !== undefined && heldRelease !== null) {
            void lateExitProof
                .then((proven) => {
                    if (proven === true && this.activeExclusiveRelease === heldRelease) {
                        heldRelease();
                    }
                })
                .catch(() => undefined);
        }
    }

    getSnapshot() {
        return {
            sharedActive: this.sharedActive,
            exclusiveActive: this.exclusiveActive,
            queued: this.waiters.length,
            unprovenExclusiveHold: this.unprovenExclusiveHold,
        };
    }

    private createUnprovenHoldError() {
        const message = this.unprovenError?.message ?? 'Exclusive PDF raster flight slot is held after unproven renderer termination';
        return new PdfRasterHostError('render', 'TERMINATION_UNPROVEN', message, {
            ...(this.unprovenError === null ? {} : {cause: this.unprovenError}),
        });
    }

    private enqueue(exclusive: boolean, signal?: AbortSignal): Promise<() => void> {
        return new Promise<() => void>((resolve, reject) => {
            const onAbort = () => {
                const idx = this.waiters.indexOf(waiter);
                if (idx >= 0) {
                    this.waiters.splice(idx, 1);
                }
                waiter.removeAbortListener();
                reject(abortErrorFromSignal(signal!));
                this.pump();
            };
            const waiter: IFlightWaiter = {
                exclusive,
                grant: () => {
                    waiter.removeAbortListener();
                    resolve(this.createRelease(exclusive));
                },
                reject: (error) => {
                    waiter.removeAbortListener();
                    reject(error);
                },
                removeAbortListener: () => {
                    signal?.removeEventListener('abort', onAbort);
                },
            };
            signal?.addEventListener('abort', onAbort, {once: true});
            this.waiters.push(waiter);
        });
    }

    private createRelease(exclusive: boolean) {
        let released = false;
        const release = () => {
            if (released) {
                return;
            }
            released = true;
            if (exclusive) {
                this.exclusiveActive = false;
                if (this.activeExclusiveRelease === release) {
                    this.activeExclusiveRelease = null;
                }
                this.unprovenExclusiveHold = false;
                this.unprovenError = null;
            } else {
                this.sharedActive = Math.max(0, this.sharedActive - 1);
            }
            this.pump();
        };
        if (exclusive) {
            this.activeExclusiveRelease = release;
        }
        return release;
    }

    private pump() {
        if (this.exclusiveActive || this.waiters.length === 0) {
            return;
        }
        const first = this.waiters[0];
        if (!first) {
            return;
        }
        if (first.exclusive) {
            if (this.sharedActive === 0) {
                this.waiters.shift();
                this.exclusiveActive = true;
                first.grant();
            }
            return;
        }
        while (this.waiters.length > 0 && !this.waiters[0]!.exclusive) {
            const shared = this.waiters.shift()!;
            this.sharedActive += 1;
            shared.grant();
        }
    }
}

const rasterHostFlightGate = new PdfRasterFlightGate();

export function getPdfRasterHostFlightSnapshot() {
    return rasterHostFlightGate.getSnapshot();
}

/**
 * Accounts for the single-write staged Netpbm file, Chromium session metadata,
 * and any retained caller pages.
 */
export function estimatePdfRasterScratchBytes(expectedPageBytes: number, retainedCallerPagesBytes = 0) {
    const pageBytes = Math.max(0, Math.trunc(expectedPageBytes));
    const retained = Math.max(0, Math.trunc(retainedCallerPagesBytes));
    return pageBytes + SESSION_SCRATCH_OVERHEAD_BYTES + retained;
}

export interface IStagedNetpbmTileInput {
    tileIndex: number;
    left: number;
    top: number;
    tileWidth: number;
    tileHeight: number;
    bytes: Uint8Array;
}

export interface IStagedNetpbmTileFileHandle {
    write(buffer: Uint8Array, offset: number, length: number, position: number): Promise<{bytesWritten: number}>;
    stat(): Promise<{size: number}>;
    close(): Promise<void>;
}

export interface IStagedNetpbmTileWriterOptions {
    targetPath: string;
    width: number;
    height: number;
    channels: TPdfRasterChannels;
    tileCapPx: number;
    /** Optional file-handle opener override for unit tests (e.g. short-write / ENOSPC simulation). */
    openFile?: (path: string, flags: string, mode: number) => Promise<IStagedNetpbmTileFileHandle>;
}

export interface IStagedNetpbmTileWriter {
    readonly targetPath: string;
    readonly headerBytes: number;
    readonly expectedTotalBytes: number;
    readonly expectedTiles: number;
    writeTile(tile: IStagedNetpbmTileInput): Promise<void>;
    finish(): Promise<{bytes: number; headerBytes: number}>;
    abortAndCleanup(): Promise<void>;
}

function classifyStagingWriteError(error: unknown, context: string): PdfRasterHostError {
    if (error instanceof PdfRasterHostError) {
        return error;
    }
    const errnoCode =
        typeof error === 'object' && error !== null && 'code' in error && typeof (error as {code?: unknown}).code === 'string'
            ? (error as {code: string}).code
            : undefined;
    if (errnoCode === 'ENOSPC' || errnoCode === 'EDQUOT') {
        return new PdfRasterHostError('sink', 'SCRATCH_BUDGET_EXCEEDED', `${context}: disk full (${errnoCode})`, {cause: error});
    }
    return new PdfRasterHostError('sink', 'SINK_FAILED', `${context}: ${getErrorMessage(error)}`, {cause: error});
}

async function writeAllAt(
    handle: IStagedNetpbmTileFileHandle,
    buffer: Uint8Array,
    bufferOffset: number,
    length: number,
    fileOffset: number,
    context: string,
): Promise<void> {
    let totalWritten = 0;
    while (totalWritten < length) {
        let written: number;
        try {
            const result = await handle.write(buffer, bufferOffset + totalWritten, length - totalWritten, fileOffset + totalWritten);
            written = result.bytesWritten;
        } catch (error) {
            throw classifyStagingWriteError(error, context);
        }
        if (written <= 0) {
            throw new PdfRasterHostError(
                'sink',
                'SHORT_WRITE',
                `${context}: short write (${totalWritten} of ${length} bytes at offset ${fileOffset})`,
            );
        }
        totalWritten += written;
    }
}

/**
 * Main-owned exclusive staged P5/P6 Netpbm tile writer.
 * Creates the staged file exclusively (`wx`, `0o600`), writes the canonical P5/P6
 * header, writes each validated tile directly at main-derived exact byte offsets
 * (never trusting renderer file offsets or paths), verifies complete tile coverage
 * and exact file length, and guarantees handle closure + file removal on any failure
 * or cancellation.
 */
export async function createStagedNetpbmTileWriter(options: IStagedNetpbmTileWriterOptions): Promise<IStagedNetpbmTileWriter> {
    const {targetPath, width, height, channels, tileCapPx} = options;
    const layout = computePnmByteLength(width, height, channels);
    const columns = Math.ceil(width / tileCapPx);
    const rows = Math.ceil(height / tileCapPx);
    const expectedTiles = columns * rows;
    const openFile = options.openFile ?? ((path, flags, mode) => open(path, flags, mode));

    let handle: IStagedNetpbmTileFileHandle | null = null;
    try {
        handle = await openFile(targetPath, 'wx', 0o600);
    } catch (error) {
        throw classifyStagingWriteError(error, `Failed to open staged Netpbm file ${targetPath}`);
    }

    try {
        await writeAllAt(handle, layout.header, 0, layout.headerBytes, 0, 'Staged Netpbm header write failed');
    } catch (error) {
        await handle.close().catch(() => undefined);
        handle = null;
        await rm(targetPath, {force: true}).catch(() => undefined);
        throw error;
    }

    let nextTileIndex = 0;
    let pixelsWritten = 0;
    let bytesWritten = layout.headerBytes;
    let aborted = false;
    let finalized = false;
    let writing = false;
    let inFlightWrite: Promise<void> | null = null;
    let inFlightClose: Promise<void> | null = null;
    let cleanupPromise: Promise<void> | null = null;

    const abortAndCleanup = (): Promise<void> => {
        aborted = true;
        if (cleanupPromise !== null) {
            return cleanupPromise;
        }
        cleanupPromise = (async () => {
            if (inFlightWrite !== null) {
                await inFlightWrite.catch(() => undefined);
            }
            if (inFlightClose !== null) {
                await inFlightClose.catch(() => undefined);
            }
            if (handle !== null) {
                const openHandle = handle;
                handle = null;
                await openHandle.close().catch(() => undefined);
            }
            if (!finalized) {
                await rm(targetPath, {force: true}).catch(() => undefined);
            }
        })();
        return cleanupPromise;
    };

    const writeTile = async (tile: IStagedNetpbmTileInput): Promise<void> => {
        if (aborted || finalized || handle === null) {
            throw new PdfRasterHostError('sink', 'CANCELED', 'Staged Netpbm writer is closed or aborted');
        }
        if (writing) {
            await abortAndCleanup();
            throw new PdfRasterHostError('sink', 'INVALID_STATE', 'Concurrent tile writes are forbidden');
        }
        if (tile.tileIndex !== nextTileIndex || tile.tileIndex >= expectedTiles) {
            await abortAndCleanup();
            throw new PdfRasterHostError(
                'sink',
                'INVALID_MESSAGE',
                `Unexpected tile index ${tile.tileIndex}; expected ${nextTileIndex} of ${expectedTiles}`,
            );
        }
        const expectedLeft = (tile.tileIndex % columns) * tileCapPx;
        const expectedTop = Math.floor(tile.tileIndex / columns) * tileCapPx;
        const expectedTileWidth = Math.min(tileCapPx, width - expectedLeft);
        const expectedTileHeight = Math.min(tileCapPx, height - expectedTop);
        if (
            tile.left !== expectedLeft ||
            tile.top !== expectedTop ||
            tile.tileWidth !== expectedTileWidth ||
            tile.tileHeight !== expectedTileHeight
        ) {
            await abortAndCleanup();
            throw new PdfRasterHostError(
                'sink',
                'INVALID_MESSAGE',
                `Tile ${tile.tileIndex} geometry (${tile.left},${tile.top} ${tile.tileWidth}x${tile.tileHeight}) does not match expected (${expectedLeft},${expectedTop} ${expectedTileWidth}x${expectedTileHeight})`,
            );
        }
        const expectedPackedBytes = expectedTileWidth * expectedTileHeight * channels;
        if (tile.bytes.byteLength !== expectedPackedBytes) {
            await abortAndCleanup();
            throw new PdfRasterHostError(
                'sink',
                'INVALID_MESSAGE',
                `Tile ${tile.tileIndex} byte length ${tile.bytes.byteLength} does not match expected ${expectedPackedBytes}`,
            );
        }

        const activeHandle = handle;
        writing = true;
        const work = (async () => {
            try {
                if (expectedTileWidth === width) {
                    // Single-column tile rows are contiguous in the Netpbm file.
                    if (aborted) {
                        throw new PdfRasterHostError('sink', 'CANCELED', 'Staged Netpbm tile write aborted');
                    }
                    const fileOffset = layout.headerBytes + expectedTop * width * channels;
                    await writeAllAt(
                        activeHandle,
                        tile.bytes,
                        0,
                        expectedPackedBytes,
                        fileOffset,
                        `Staged Netpbm tile ${tile.tileIndex} write failed`,
                    );
                } else {
                    const rowBytes = expectedTileWidth * channels;
                    for (let row = 0; row < expectedTileHeight; row += 1) {
                        if (aborted) {
                            throw new PdfRasterHostError('sink', 'CANCELED', 'Staged Netpbm tile write aborted');
                        }
                        const fileOffset = layout.headerBytes + ((expectedTop + row) * width + expectedLeft) * channels;
                        await writeAllAt(
                            activeHandle,
                            tile.bytes,
                            row * rowBytes,
                            rowBytes,
                            fileOffset,
                            `Staged Netpbm tile ${tile.tileIndex} row ${row} write failed`,
                        );
                    }
                }
                if (aborted) {
                    throw new PdfRasterHostError('sink', 'CANCELED', 'Staged Netpbm tile write aborted');
                }
                nextTileIndex += 1;
                pixelsWritten += expectedTileWidth * expectedTileHeight;
                bytesWritten += expectedPackedBytes;
            } finally {
                writing = false;
                inFlightWrite = null;
            }
        })();
        inFlightWrite = work;
        try {
            await work;
        } catch (error) {
            await abortAndCleanup();
            throw error;
        }
    };

    const finish = async (): Promise<{bytes: number; headerBytes: number}> => {
        if (aborted || finalized || handle === null) {
            await abortAndCleanup();
            throw new PdfRasterHostError('verify', 'CANCELED', 'Staged Netpbm writer is closed or aborted');
        }
        if (writing) {
            await abortAndCleanup();
            throw new PdfRasterHostError('verify', 'INVALID_STATE', 'Cannot finish staged Netpbm while a tile write is in progress');
        }
        const expectedPixels = width * height;
        if (nextTileIndex !== expectedTiles || pixelsWritten !== expectedPixels || bytesWritten !== layout.totalBytes) {
            await abortAndCleanup();
            throw new PdfRasterHostError(
                'verify',
                'VERIFICATION_FAILED',
                `Incomplete tile coverage: tiles ${nextTileIndex}/${expectedTiles}, pixels ${pixelsWritten}/${expectedPixels}, bytes ${bytesWritten}/${layout.totalBytes}`,
            );
        }
        const activeHandle = handle;
        try {
            const fileStat = await activeHandle.stat();
            if (fileStat.size !== layout.totalBytes) {
                throw new PdfRasterHostError(
                    'verify',
                    'VERIFICATION_FAILED',
                    `Staged Netpbm size mismatch before close: actual ${fileStat.size}, expected ${layout.totalBytes}`,
                );
            }
            const closePromise = activeHandle.close();
            inFlightClose = closePromise;
            handle = null;
            try {
                await closePromise;
            } finally {
                if (inFlightClose === closePromise) {
                    inFlightClose = null;
                }
            }
            if (aborted) {
                throw new PdfRasterHostError('verify', 'CANCELED', 'Staged Netpbm writer was aborted while finalizing');
            }
            finalized = true;
            return {
                bytes: layout.totalBytes,
                headerBytes: layout.headerBytes,
            };
        } catch (error) {
            if (handle === activeHandle) {
                handle = null;
                await activeHandle.close().catch(() => undefined);
            }
            await abortAndCleanup();
            throw error instanceof PdfRasterHostError
                ? error
                : new PdfRasterHostError('verify', 'VERIFICATION_FAILED', getErrorMessage(error), {cause: error});
        }
    };

    return {
        targetPath,
        headerBytes: layout.headerBytes,
        expectedTotalBytes: layout.totalBytes,
        expectedTiles,
        writeTile,
        finish,
        abortAndCleanup,
    };
}

/**
 * Stream-verifies a staged Netpbm file on disk: exact file size, exact P5/P6
 * magic/dimensions/255 header, and exact expected total byte length.
 */
export async function verifyStagedNetpbmFile(
    filePath: string,
    expected: {width: number; height: number; channels: TPdfRasterChannels},
): Promise<IPnmHeaderInfo> {
    const expectedLayout = computePnmByteLength(expected.width, expected.height, expected.channels);
    const fileStat = await stat(filePath);
    if (!fileStat.isFile()) {
        throw new PdfRasterHostError('verify', 'VERIFICATION_FAILED', `Staged raster output is not a regular file: ${filePath}`);
    }
    if (fileStat.size !== expectedLayout.totalBytes) {
        throw new PdfRasterHostError(
            'verify',
            'VERIFICATION_FAILED',
            `Staged Netpbm size mismatch: actual ${fileStat.size}, expected ${expectedLayout.totalBytes}`,
        );
    }
    const handle = await open(filePath, 'r');
    try {
        const probe = new Uint8Array(Math.min(64, expectedLayout.totalBytes));
        let offset = 0;
        while (offset < probe.byteLength) {
            const {bytesRead} = await handle.read(probe, offset, probe.byteLength - offset, offset);
            if (bytesRead <= 0) {
                throw new PdfRasterHostError('verify', 'VERIFICATION_FAILED', 'Unexpected EOF reading staged Netpbm header');
            }
            offset += bytesRead;
        }
        const parsed = parsePnmHeader(probe);
        if (!parsed) {
            throw new PdfRasterHostError('verify', 'VERIFICATION_FAILED', 'Staged output does not begin with a valid P5/P6 255 header');
        }
        const expectedFormat = expected.channels === 1 ? 'P5' : 'P6';
        if (
            parsed.format !== expectedFormat ||
            parsed.channels !== expected.channels ||
            parsed.width !== expected.width ||
            parsed.height !== expected.height ||
            parsed.expectedTotalBytes !== expectedLayout.totalBytes
        ) {
            throw new PdfRasterHostError(
                'verify',
                'VERIFICATION_FAILED',
                `Staged Netpbm header mismatch: got ${parsed.format} ${parsed.width}x${parsed.height} (${parsed.expectedTotalBytes} B), expected ${expectedFormat} ${expected.width}x${expected.height} (${expectedLayout.totalBytes} B)`,
            );
        }
        return parsed;
    } finally {
        await handle.close();
    }
}

/**
 * Verifies the hidden renderer OS PID is valid, not the main process, and NOT
 * shared with any other Electron WebContents (such as a visible viewer tab).
 */
export function assertExclusiveRendererPid(
    ownWebContentsId: number,
    rendererPid: number,
    allWebContents: ReadonlyArray<Pick<WebContents, 'id' | 'isDestroyed' | 'getOSProcessId'>>,
) {
    if (!Number.isInteger(rendererPid) || rendererPid <= 0 || rendererPid === process.pid) {
        throw new PdfRasterHostError(
            'handshake',
            'EXCLUSIVE_RENDERER_UNPROVEN',
            `Hidden raster renderer reported invalid OS PID ${String(rendererPid)}`,
        );
    }
    for (const candidate of allWebContents) {
        if (candidate.id === ownWebContentsId || candidate.isDestroyed()) {
            continue;
        }
        let otherPid = 0;
        try {
            otherPid = candidate.getOSProcessId();
        } catch {
            continue;
        }
        if (otherPid === rendererPid) {
            throw new PdfRasterHostError(
                'handshake',
                'EXCLUSIVE_RENDERER_UNPROVEN',
                `Hidden raster renderer PID ${rendererPid} is shared with webContents ${candidate.id}`,
            );
        }
    }
}

/**
 * Proves that an exclusive renderer OS PID + creation-time identity has exited.
 * Escalates to SIGTERM then SIGKILL on ONLY that exact verified identity (never
 * signaling a recycled or shared PID). Returns `true` only when OS identity
 * verification proves exit.
 */
export async function proveExclusiveRendererExit(
    ownWebContentsId: number,
    rendererPid: number,
    rendererStartTime: string,
    options: {
        graceExitMs?: number;
        sigtermWaitMs?: number;
        sigkillWaitMs?: number;
        processOps?: Partial<IPdfRasterHostProcessOps>;
    } = {},
): Promise<boolean> {
    const ops: IPdfRasterHostProcessOps = {
        ...defaultProcessOps,
        ...options.processOps,
    };
    const graceExitMs = options.graceExitMs ?? DEFAULT_GRACE_EXIT_MS;
    const sigtermWaitMs = options.sigtermWaitMs ?? DEFAULT_SIGTERM_WAIT_MS;
    const sigkillWaitMs = options.sigkillWaitMs ?? DEFAULT_SIGKILL_WAIT_MS;

    const waitUntilExited = async (timeoutMs: number) => {
        const deadline = ops.now() + Math.max(0, timeoutMs);
        while (true) {
            const running = await ops.isRecordedProcessRunning(rendererPid, rendererStartTime);
            if (!running) {
                return true;
            }
            if (ops.now() >= deadline) {
                return false;
            }
            await ops.delay(EXIT_POLL_INTERVAL_MS);
        }
    };

    if (await waitUntilExited(graceExitMs)) {
        return true;
    }

    const canSafelySignal = async () => {
        try {
            assertExclusiveRendererPid(ownWebContentsId, rendererPid, ops.getAllWebContents());
        } catch {
            return false;
        }
        const observedStart = await ops.readProcessStartTime(rendererPid);
        if (observedStart === '' || observedStart === null || observedStart === 'denied') {
            return false;
        }
        return startTimesMatch(rendererStartTime, observedStart);
    };

    if (await canSafelySignal()) {
        try {
            ops.killPid(rendererPid, 'SIGTERM');
        } catch {
            // Process may have exited between check and signal.
        }
        if (await waitUntilExited(sigtermWaitMs)) {
            return true;
        }
    } else if (!(await ops.isRecordedProcessRunning(rendererPid, rendererStartTime))) {
        return true;
    }

    if (await canSafelySignal()) {
        try {
            ops.killPid(rendererPid, 'SIGKILL');
        } catch {
            // Process may have exited between check and signal.
        }
        if (await waitUntilExited(sigkillWaitMs)) {
            return true;
        }
    }

    return !(await ops.isRecordedProcessRunning(rendererPid, rendererStartTime));
}

const DEFAULT_LATE_EXIT_POLL_INTERVAL_MS = 250;
const MAX_LATE_EXIT_POLL_INTERVAL_MS = 2_000;

/**
 * Watches an exclusive renderer whose K1 exit proof timed out, resolving `true`
 * if/when OS PID + creation-time inspection later proves that exact process exited.
 * Uses unref'd timers so it never keeps the host process alive.
 */
function watchLateExclusiveRendererExit(
    rendererPid: number,
    rendererStartTime: string,
    processOps: IPdfRasterHostProcessOps,
    initialPollMs = DEFAULT_LATE_EXIT_POLL_INTERVAL_MS,
): Promise<boolean> {
    if (rendererPid <= 0 || rendererStartTime.length === 0) {
        return Promise.resolve(false);
    }
    let intervalMs = Math.max(1, Math.trunc(initialPollMs));
    const maxIntervalMs = Math.max(intervalMs, MAX_LATE_EXIT_POLL_INTERVAL_MS);
    return new Promise<boolean>((resolve) => {
        const scheduleNext = () => {
            const timer = setTimeout(() => {
                void checkExit();
            }, intervalMs);
            timer.unref();
            intervalMs = Math.min(maxIntervalMs, intervalMs * 2);
        };
        const checkExit = async () => {
            try {
                const running = await processOps.isRecordedProcessRunning(rendererPid, rendererStartTime);
                if (!running) {
                    resolve(true);
                    return;
                }
            } catch {
                // Keep polling on transient OS inspection failures; never treat an error as exit proof.
            }
            scheduleNext();
        };
        scheduleNext();
    });
}

export interface IBoundedPdfRangeReader {
    readonly size: number;
    readonly sourceWitness: IFileIdentity;
    assertSourceCurrent(): Promise<void>;
    readRange(offset: number, length: number): Promise<Uint8Array>;
    getStats(): {rangeRequests: number; aggregateReadBytes: number; uniqueReadBytes: number};
    close(): Promise<void>;
}

/**
 * Bounded positional PDF range reader backed by one pinned `FileHandle`.
 * Verifies source witness (`dev/ino/size/mtimeNs`) + optional revision hook on
 * open, every read, and explicit acceptance checks. Enforces <=1 MiB reads,
 * strictly 1 in-flight read, aggregate/unique byte caps, and short-read errors.
 */
export async function createBoundedPdfRangeReader(options: {
    sourcePath: string;
    expectedWitness?: IFileIdentity;
    assertRevisionCurrent?: () => Promise<void>;
    signal?: AbortSignal;
    limits: Pick<IPdfRasterOpenLimits, 'maxRangeReadBytes' | 'maxAggregateReadBytes' | 'maxUniqueRangeBytes'>;
}): Promise<IBoundedPdfRangeReader> {
    options.signal?.throwIfAborted();
    const resolvedPath = resolve(options.sourcePath);
    try {
        await options.assertRevisionCurrent?.();
    } catch (error) {
        if (isSourceReplacedError(error) && !(error instanceof PdfRasterHostError)) {
            throw new PdfRasterHostError('open', 'SOURCE_REPLACED', getErrorMessage(error), {cause: error});
        }
        throw error;
    }
    options.signal?.throwIfAborted();
    const initialPathIdentity = await readFileIdentity(resolvedPath);
    options.signal?.throwIfAborted();
    if (!initialPathIdentity) {
        throw new PdfRasterHostError('open', 'SOURCE_REPLACED', `PDF source does not exist: ${resolvedPath}`);
    }
    if (options.expectedWitness !== undefined && !isSameFileIdentity(initialPathIdentity, options.expectedWitness)) {
        throw new PdfRasterHostError('open', 'SOURCE_REPLACED', 'PDF source witness does not match pinned revision');
    }
    const handle: FileHandle = await open(resolvedPath, 'r');
    let closed = false;
    let inFlight = false;
    let rangeRequests = 0;
    let aggregateReadBytes = 0;
    let uniqueReadBytes = 0;
    const uniqueIntervals: IRangeInterval[] = [];

    let handleIdentity: IFileIdentity;
    let fileSize: number;
    try {
        options.signal?.throwIfAborted();
        const handleStat = await handle.stat({bigint: true});
        options.signal?.throwIfAborted();
        if (!handleStat.isFile()) {
            throw new PdfRasterHostError('open', 'DOCUMENT_OPEN_FAILED', 'PDF source is not a regular file');
        }
        handleIdentity = {
            dev: handleStat.dev.toString(),
            ino: handleStat.ino.toString(),
            size: handleStat.size.toString(),
            mtimeNs: handleStat.mtimeNs.toString(),
        };
        if (!isSameFileIdentity(handleIdentity, initialPathIdentity)) {
            throw new PdfRasterHostError('open', 'SOURCE_REPLACED', 'PDF source changed while opening read handle');
        }
        fileSize = Number(handleStat.size);
        if (!Number.isSafeInteger(fileSize) || fileSize < 1) {
            throw new PdfRasterHostError('open', 'DOCUMENT_OPEN_FAILED', `Invalid PDF source byte length: ${handleIdentity.size}`);
        }
    } catch (error) {
        closed = true;
        await handle.close().catch(() => undefined);
        throw error;
    }

    async function assertSourceCurrent() {
        try {
            await options.assertRevisionCurrent?.();
        } catch (error) {
            if (isSourceReplacedError(error) && !(error instanceof PdfRasterHostError)) {
                throw new PdfRasterHostError('range', 'SOURCE_REPLACED', getErrorMessage(error), {cause: error});
            }
            throw error;
        }
        const currentPathIdentity = await readFileIdentity(resolvedPath);
        if (!isSameFileIdentity(currentPathIdentity, handleIdentity)) {
            throw new PdfRasterHostError('range', 'SOURCE_REPLACED', 'PDF source was modified or replaced during rasterization');
        }
        if (!closed) {
            const currentHandleStat = await handle.stat({bigint: true});
            const currentHandleIdentity: IFileIdentity = {
                dev: currentHandleStat.dev.toString(),
                ino: currentHandleStat.ino.toString(),
                size: currentHandleStat.size.toString(),
                mtimeNs: currentHandleStat.mtimeNs.toString(),
            };
            if (!isSameFileIdentity(currentHandleIdentity, handleIdentity)) {
                throw new PdfRasterHostError('range', 'SOURCE_REPLACED', 'PDF source descriptor changed during rasterization');
            }
        }
    }

    async function readRange(offset: number, length: number): Promise<Uint8Array> {
        if (closed) {
            throw new PdfRasterHostError('range', 'CANCELED', 'PDF range reader is closed');
        }
        if (inFlight) {
            throw new PdfRasterHostError('range', 'RANGE_CONCURRENCY_VIOLATION', 'More than one outstanding positional PDF read');
        }
        if (
            !Number.isSafeInteger(offset) ||
            offset < 0 ||
            !Number.isSafeInteger(length) ||
            length < 1 ||
            length > options.limits.maxRangeReadBytes ||
            offset + length > fileSize
        ) {
            throw new PdfRasterHostError(
                'range',
                'RANGE_OUT_OF_BOUNDS',
                `Positional read ${offset}..${offset + length} is out of bounds (size=${fileSize}, cap=${options.limits.maxRangeReadBytes})`,
            );
        }
        if (aggregateReadBytes + length > options.limits.maxAggregateReadBytes) {
            throw new PdfRasterHostError(
                'range',
                'RANGE_LIMIT_EXCEEDED',
                `Aggregate range read bytes (${aggregateReadBytes + length}) exceeded cap (${options.limits.maxAggregateReadBytes})`,
            );
        }
        const provisionalIntervals = uniqueIntervals.map((interval) => ({...interval}));
        const uniqueDelta = addUniqueByteInterval(provisionalIntervals, offset, offset + length);
        if (uniqueReadBytes + uniqueDelta > options.limits.maxUniqueRangeBytes) {
            throw new PdfRasterHostError(
                'range',
                'RANGE_LIMIT_EXCEEDED',
                `Unique range read bytes (${uniqueReadBytes + uniqueDelta}) exceeded cap (${options.limits.maxUniqueRangeBytes})`,
            );
        }

        inFlight = true;
        try {
            await assertSourceCurrent();
            if (closed) {
                throw new PdfRasterHostError('range', 'CANCELED', 'PDF range reader closed before read');
            }
            const buffer = new Uint8Array(length);
            let totalRead = 0;
            while (totalRead < length) {
                const {bytesRead} = await handle.read(buffer, totalRead, length - totalRead, offset + totalRead);
                if (bytesRead <= 0) {
                    throw new PdfRasterHostError(
                        'range',
                        'SHORT_READ',
                        `Short positional read at offset ${offset + totalRead}: got ${totalRead} of ${length} bytes`,
                    );
                }
                totalRead += bytesRead;
            }
            await assertSourceCurrent();
            rangeRequests += 1;
            aggregateReadBytes += length;
            uniqueReadBytes += addUniqueByteInterval(uniqueIntervals, offset, offset + length);
            return buffer;
        } finally {
            inFlight = false;
        }
    }

    return {
        size: fileSize,
        sourceWitness: handleIdentity,
        assertSourceCurrent,
        readRange,
        getStats: () => ({
            rangeRequests,
            aggregateReadBytes,
            uniqueReadBytes,
        }),
        async close() {
            if (closed) {
                return;
            }
            closed = true;
            await handle.close().catch(() => undefined);
        },
    };
}

function resolveDefaultRasterAssetsDir() {
    const moduleDir = dirname(fileURLToPath(import.meta.url));
    const candidates = [
        join(moduleDir, 'pdf-raster'),
        join(moduleDir, '..', '..', 'dist-electron', 'pdf-raster'),
        join(process.cwd(), 'dist-electron', 'pdf-raster'),
    ];
    for (const candidate of candidates) {
        if (Array.from(STATIC_ENTRY_FILES.values()).every((file) => existsSync(join(candidate, file)))) {
            return candidate;
        }
    }
    throw new PdfRasterHostError(
        'handshake',
        'INVALID_STATE',
        `PDF raster host bundle assets not found (checked: ${candidates.join(', ')}); run "pnpm run build:electron"`,
    );
}

interface IRasterWasmPaths {
    pageOps: string;
    tile: string;
}

declare const __EVB_RASTER_WASM_PATHS__: IRasterWasmPaths | undefined;

// Only build-pinned URLs can resolve. No request path becomes a filesystem path.
export function resolveRasterAsset(
    pathname: string,
    rasterAssetsDir: string,
    wasmPaths = typeof __EVB_RASTER_WASM_PATHS__ === 'undefined' ? undefined : __EVB_RASTER_WASM_PATHS__,
): string | null {
    const entry = STATIC_ENTRY_FILES.get(pathname);
    if (entry !== undefined) {
        return join(rasterAssetsDir, entry);
    }
    if (!wasmPaths || (pathname !== wasmPaths.pageOps && pathname !== wasmPaths.tile)) {
        return null;
    }
    const pageOpsWasmPath = resolveNativePageOpsPath();
    return !pageOpsWasmPath || pathname === wasmPaths.pageOps ? pageOpsWasmPath : resolvePdfTileWasmPath({pageOpsWasmPath});
}

export async function assertPdfRasterScratchSpaceAvailable(
    scratchDir: string,
    requiredBytes: number,
    maxScratchBytes: number,
    minFreeDiskHeadroomBytes = DEFAULT_MIN_FREE_DISK_HEADROOM_BYTES,
) {
    if (requiredBytes > maxScratchBytes) {
        throw new PdfRasterHostError(
            'render',
            'SCRATCH_BUDGET_EXCEEDED',
            `Required raster scratch ${requiredBytes} bytes exceeds job scratch limit ${maxScratchBytes} bytes`,
        );
    }
    try {
        const fsInfo = await statfs(scratchDir);
        const availableBytes = Number(fsInfo.bavail) * Number(fsInfo.bsize);
        if (Number.isFinite(availableBytes) && availableBytes < requiredBytes + minFreeDiskHeadroomBytes) {
            throw new PdfRasterHostError(
                'render',
                'SCRATCH_BUDGET_EXCEEDED',
                `Available disk space (${availableBytes} B) is below required raster scratch (${requiredBytes} B) + headroom (${minFreeDiskHeadroomBytes} B)`,
            );
        }
    } catch (error) {
        if (error instanceof PdfRasterHostError) {
            throw error;
        }
        // statfs may be unsupported on exotic filesystems; budget ceiling still applies.
    }
}

function sampleRendererWorkingSetKb(rendererPid: number): number | null {
    try {
        const metrics = app.getAppMetrics();
        const match = metrics.find((entry) => entry.pid === rendererPid);
        if (!match) {
            return null;
        }
        const currentKb = Number.isFinite(match.memory.workingSetSize) ? match.memory.workingSetSize : 0;
        const peakKb =
            typeof match.memory.peakWorkingSetSize === 'number' && Number.isFinite(match.memory.peakWorkingSetSize)
                ? match.memory.peakWorkingSetSize
                : 0;
        const observed = Math.round(Math.max(currentKb, peakKb));
        return observed > 0 ? observed : null;
    } catch {
        return null;
    }
}

async function configureIsolatedRasterSession(jobSession: Session, rasterAssetsDir: string) {
    // jobSession serves only local static assets via protocol.handle('https', ...)
    // and cancels all other URLs in webRequest.onBeforeRequest. Bypass OS proxy
    // discovery (WinHTTP WPAD on Windows) so the first navigation never stalls.
    await jobSession.setProxy({mode: 'direct'});
    jobSession.setPermissionCheckHandler(() => false);
    jobSession.setPermissionRequestHandler((_webContents, _permission, callback) => {
        callback(false);
    });
    jobSession.webRequest.onBeforeRequest((details, callback) => {
        const url = details.url;
        const allowed = url.startsWith(`${PDF_RASTER_HOST_ORIGIN}/`) || url.startsWith(PDF_RASTER_BLOB_PREFIX);
        callback({cancel: !allowed});
    });

    jobSession.protocol.handle('https', async (request) => {
        if (request.method !== 'GET') {
            return new Response('Method Not Allowed', {
                status: 405,
                headers: {'content-security-policy': PDF_RASTER_CSP},
            });
        }
        let parsedUrl: URL;
        try {
            parsedUrl = new URL(request.url);
        } catch {
            return new Response('Bad Request', {
                status: 400,
                headers: {'content-security-policy': PDF_RASTER_CSP},
            });
        }
        if (parsedUrl.hostname !== PDF_RASTER_HOST_NAME) {
            return new Response('Forbidden', {
                status: 403,
                headers: {'content-security-policy': PDF_RASTER_CSP},
            });
        }

        const targetPath = resolveRasterAsset(parsedUrl.pathname, rasterAssetsDir);
        if (!targetPath) {
            return new Response('Not Found', {
                status: 404,
                headers: {'content-security-policy': PDF_RASTER_CSP},
            });
        }

        try {
            const bytes = await readFile(targetPath);
            const mimeType = MIME_TYPES.get(extname(targetPath).toLowerCase()) ?? 'application/octet-stream';
            return new Response(bytes, {
                status: 200,
                headers: {
                    'content-type': mimeType,
                    'content-security-policy': PDF_RASTER_CSP,
                    'cache-control': 'no-store',
                },
            });
        } catch {
            return new Response('Not Found', {
                status: 404,
                headers: {'content-security-policy': PDF_RASTER_CSP},
            });
        }
    });
}

interface IActivePageStream {
    seq: number;
    page: number;
    targetPath: string;
    deadline: number;
    writer: IStagedNetpbmTileWriter;
    tileWriteDurationMs: number;
    writingTile: boolean;
    streamError: Error | null;
}

function computeBoxNetpbmMatrix(
    box: IPdfRasterBox,
    rotation: TPdfRasterQuarterRotation,
    userUnit: number,
    dpi: number,
    region: IPdfRasterRegion | undefined,
): [number, number, number, number, number, number] {
    const totalScale = (dpi / 72) * userUnit;
    let a = 0;
    let b = 0;
    let c = 0;
    let d = 0;
    switch (rotation) {
        case 0:
            a = totalScale;
            d = -totalScale;
            break;
        case 90:
            b = totalScale;
            c = totalScale;
            break;
        case 180:
            a = -totalScale;
            d = totalScale;
            break;
        case 270:
            b = -totalScale;
            c = -totalScale;
            break;
    }
    const x0 = box.xPoints;
    const y0 = box.yPoints;
    const x1 = box.xPoints + box.widthPoints;
    const y1 = box.yPoints + box.heightPoints;
    const c0x = a * x0 + c * y0;
    const c0y = b * x0 + d * y0;
    const c1x = a * x1 + c * y1;
    const c1y = b * x1 + d * y1;
    const norm = (value: number) => (value === 0 ? 0 : value);
    const e = norm(-Math.min(c0x, c1x) - (region?.x ?? 0));
    const f = norm(-Math.min(c0y, c1y) - (region?.y ?? 0));
    return [norm(a), norm(b), norm(c), norm(d), e, f];
}

function resolveDirectPageOpsWasmPaths(): {pageOpsWasmPath: string; tileWasmPath: string} | null {
    const pageOpsWasmPath = resolveNativePageOpsPath();
    if (!pageOpsWasmPath) {
        return null;
    }
    const tileWasmPath = resolvePdfTileWasmPath({pageOpsWasmPath});
    if (!tileWasmPath) {
        return null;
    }
    return {pageOpsWasmPath, tileWasmPath};
}

function mapDirectPageOpsError(stage: TPdfRasterFailureStage, error: unknown, signal?: AbortSignal): Error {
    if (error instanceof PdfRasterHostError || error instanceof PdfDerivedViewError) {
        return error;
    }
    if (getUnprovenNativeTerminationDetail(error) !== undefined) {
        return error instanceof Error ? error : new Error(String(error));
    }
    if (isAbortError(error) || signal?.aborted) {
        return signal?.aborted ? abortErrorFromSignal(signal) : (error as Error);
    }
    if (error instanceof Error && /timed out after \d+ms$/u.test(error.message)) {
        return new PdfRasterHostError(stage, 'DEADLINE_EXCEEDED', error.message, {cause: error});
    }
    if (error instanceof PdfPageOpsNativeError) {
        const code: TPdfRasterFailureCode =
            error.code === 'too-large'
                ? 'RASTER_TOO_LARGE'
                : error.code === 'io'
                  ? 'SINK_FAILED'
                  : stage === 'open'
                    ? 'DOCUMENT_OPEN_FAILED'
                    : 'RENDER_FAILED';
        return new PdfRasterHostError(stage, code, error.message, {cause: error});
    }
    return new PdfRasterHostError(stage, stage === 'open' ? 'DOCUMENT_OPEN_FAILED' : 'RENDER_FAILED', getErrorMessage(error), {
        cause: error,
    });
}

/**
 * Direct utility-process PDF raster job routed through the pooled
 * `evb-pdf-page-ops` + cached `evb-pdf-tile.wasm` band-by-band Netpbm pipeline.
 * Avoids hidden Chromium `BrowserWindow` startup, extra RSS, and per-row async
 * file writes while enforcing identical source witnesses, revision fencing,
 * D21 broker budgets, scratch caps, P5/P6 verification, and K1 exit proofs.
 */
async function openPdfRasterJobDirectPageOps(options: IOpenPdfRasterJobOptions, pageOpsWasmPath: string): Promise<IPdfRasterJob> {
    if (!app.isReady()) {
        throw new PdfRasterHostError('handshake', 'INVALID_STATE', 'Electron app must be ready before opening a PDF raster host job');
    }
    options.signal?.throwIfAborted();

    const openStartedAt = performance.now();
    const jobId = `raster-${randomUUID()}`;
    const revisionId = options.revisionId ?? `rev-${randomBytes(8).toString('hex')}`;
    const presetConfig: IPdfRasterLimitPreset | undefined =
        options.limitPreset === undefined ? undefined : PDF_RASTER_LIMIT_PRESETS[options.limitPreset];
    const effectiveMaxJobTotalPixels = options.maxJobTotalPixels ?? presetConfig?.maxJobTotalPixels;
    const mergedLimitOverrides =
        presetConfig === undefined
            ? options.limits
            : {
                  maxPixels: presetConfig.maxPixels,
                  maxDimensionPx: presetConfig.maxDimensionPx,
                  ...options.limits,
              };
    const limits = resolvePdfRasterOpenLimits(mergedLimitOverrides, options.memoryAllowanceBytes);
    const maxScratchBytes = options.maxScratchBytes ?? PDF_RASTER_DEFAULT_MAX_SCRATCH_BYTES;
    const minFreeDiskHeadroomBytes = options.minFreeDiskHeadroomBytes ?? DEFAULT_MIN_FREE_DISK_HEADROOM_BYTES;
    const flightGate = options.flightGate ?? rasterHostFlightGate;

    if (options.derivedView !== undefined && resolve(options.sourcePath) !== resolve(options.derivedView.path)) {
        throw new PdfRasterHostError(
            'open',
            'INVALID_STATE',
            `Derived view path (${options.derivedView.path}) does not match raster sourcePath (${options.sourcePath})`,
        );
    }
    const effectiveExpectedSourceWitness = options.expectedSourceWitness ?? options.derivedView?.witness;
    const effectiveAssertRevisionCurrent =
        options.derivedView !== undefined
            ? async () => {
                  await options.derivedView!.assertCurrent();
                  await options.assertRevisionCurrent?.();
              }
            : options.assertRevisionCurrent;

    let ownedLease: IJobBrokerLease | null = null;
    let standaloneBroker: JobBroker | null = null;
    let resolveTerminationProof!: (proven: boolean) => void;
    let terminationProofSettled = false;
    const terminationProofPromise = new Promise<boolean>((resolveProof) => {
        resolveTerminationProof = (proven) => {
            if (terminationProofSettled) {
                return;
            }
            terminationProofSettled = true;
            resolveProof(proven);
        };
    });

    const activeEnclosingLease = getActiveJobBrokerLease(options.brokerRun);
    if (options.brokerRun !== undefined && activeEnclosingLease === undefined) {
        throw new PdfRasterHostError('handshake', 'INVALID_STATE', 'Enclosing JobBroker run context does not hold an active lease');
    }
    if (options.brokerRun !== undefined) {
        if (options.complexity !== undefined) {
            const explicitOpenResources = estimatePdfRasterPageResources(limits, options.complexity);
            if (explicitOpenResources.estimatedResidentBytes > activeEnclosingLease!.resources.estimatedResidentBytes) {
                throw new PdfRasterHostError(
                    'open',
                    'COMPLEXITY_BUDGET_EXCEEDED',
                    `Estimated raster memory (${explicitOpenResources.estimatedResidentBytes} B) exceeds enclosing lease budget (${activeEnclosingLease!.resources.estimatedResidentBytes} B)`,
                );
            }
        }
        options.brokerRun.onTerminationProof(terminationProofPromise);
    } else {
        standaloneBroker = options.broker ?? mainJobBroker;
        const openResources = estimatePdfRasterPageResources(limits, options.complexity);
        const brokerCapacityBytes = standaloneBroker.getSnapshot().capacity.estimatedResidentBytes;
        if (openResources.estimatedResidentBytes > brokerCapacityBytes) {
            throw new PdfRasterHostError(
                'open',
                'COMPLEXITY_BUDGET_EXCEEDED',
                `Estimated raster memory (${openResources.estimatedResidentBytes} B) exceeds broker capacity (${brokerCapacityBytes} B)`,
            );
        }
        ownedLease = await standaloneBroker.acquire({
            ownerId: options.ownerId ?? `pdf-raster:${jobId}`,
            kind: 'pdf-raster-host',
            priority: options.priority ?? 'user',
            memoryAdmissionTimeoutMs: null,
            resources: openResources,
            ...(options.signal === undefined ? {} : {signal: options.signal}),
        });
    }

    try {
        options.derivedView?.trackConsumerTerminationProof(terminationProofPromise);
    } catch (error) {
        resolveTerminationProof(true);
        ownedLease?.release();
        ownedLease = null;
        throw error;
    }

    const trackedProofs: Array<Promise<boolean>> = [];
    let observedUnprovenDetail: string | null = null;
    const onWorkerTerminationProof = (proof: Promise<boolean>) => {
        trackedProofs.push(proof);
        void proof
            .then((proven) => {
                if (proven === false && observedUnprovenDetail === null) {
                    observedUnprovenDetail = 'PDF page-ops worker exit could not be proven';
                }
            })
            .catch(() => {
                if (observedUnprovenDetail === null) {
                    observedUnprovenDetail = 'PDF page-ops worker exit proof failed';
                }
            });
    };
    const workerBrokerRun: IJobBrokerRunContext | undefined =
        options.brokerRun !== undefined
            ? {
                  ...options.brokerRun,
                  onTerminationProof: (proof) => {
                      onWorkerTerminationProof(proof);
                      options.brokerRun!.onTerminationProof(proof);
                  },
              }
            : ownedLease !== null && standaloneBroker !== null
              ? {
                    broker: standaloneBroker,
                    lease: ownedLease,
                    onTerminationProof: onWorkerTerminationProof,
                }
              : undefined;

    let jobDir: string | null = null;
    let stagedDir: string | null = null;
    let sourceWitness: IFileIdentity | null = null;
    let numPages = 0;
    let seqCounter = 0;
    let pagesRendered = 0;
    let cumulativeJobPixels = 0;
    let peakScratchReservedBytes = 0;
    let closeDurationMs: number | null = null;
    let terminationProven: boolean | null = null;
    let revoked = false;
    let closePromise: Promise<IPdfRasterCloseResult> | null = null;
    let activePageBusy = false;

    const SCRATCH_RM_OPTIONS = {
        recursive: true,
        force: true,
        maxRetries: 3,
        retryDelay: 50,
    } as const;

    const removeJobScratch = async (): Promise<boolean> => {
        if (stagedDir !== null) {
            await rm(stagedDir, SCRATCH_RM_OPTIONS);
        }
        if (jobDir === null) {
            return true;
        }
        try {
            await rm(jobDir, SCRATCH_RM_OPTIONS);
            return true;
        } catch (error) {
            logger.warn('Failed to remove PDF raster job scratch directory', {
                jobId,
                jobDir,
                error: getErrorMessage(error),
            });
            return false;
        }
    };

    const assertSourceWitnessCurrent = async (stage: TPdfRasterFailureStage) => {
        if (sourceWitness === null) {
            return;
        }
        const current = await readFileIdentity(options.sourcePath).catch(() => null);
        if (current === null || !isSameFileIdentity(current, sourceWitness)) {
            throw new PdfRasterHostError(stage, 'SOURCE_REPLACED', 'Source PDF file changed on disk during PDF raster job');
        }
    };

    const performClose = async (closeOptions: {keepStagedOutputs?: boolean; reason?: string} = {}): Promise<IPdfRasterCloseResult> => {
        if (closePromise !== null) {
            return closePromise;
        }
        closePromise = (async (): Promise<IPdfRasterCloseResult> => {
            const closeStartedAt = performance.now();
            revoked = true;
            const keepStagedOutputs = closeOptions.keepStagedOutputs ?? true;
            let proven = observedUnprovenDetail === null;
            if (trackedProofs.length > 0) {
                const results = await Promise.allSettled(trackedProofs);
                for (const result of results) {
                    if (result.status !== 'fulfilled' || result.value !== true) {
                        proven = false;
                        observedUnprovenDetail ??= 'PDF page-ops worker exit could not be proven';
                    }
                }
            }
            terminationProven = proven;
            resolveTerminationProof(proven);
            let scratchRemoved = false;
            if (proven) {
                ownedLease?.release();
                ownedLease = null;
                if (!keepStagedOutputs) {
                    scratchRemoved = await removeJobScratch();
                }
            } else {
                logger.warn('Direct PDF raster worker exit could not be proven; retaining broker lease and scratch directory', {
                    jobId,
                    jobDir,
                });
            }
            closeDurationMs = Math.round(performance.now() - closeStartedAt);
            if (!proven) {
                const detail = observedUnprovenDetail ?? 'PDF page-ops worker exit could not be proven';
                throw markUnprovenNativeTermination(new PdfRasterHostError('close', 'TERMINATION_UNPROVEN', detail), detail);
            }
            return {
                terminationProven: true,
                closeDurationMs,
                scratchRemoved,
                stagedDir: stagedDir ?? '',
            };
        })();
        return closePromise;
    };

    try {
        await effectiveAssertRevisionCurrent?.();
        const pinned = await readFileIdentity(options.sourcePath);
        if (pinned === null) {
            throw new PdfRasterHostError('open', 'DOCUMENT_OPEN_FAILED', `PDF source is not a regular file: ${options.sourcePath}`);
        }
        if (effectiveExpectedSourceWitness !== undefined && !isSameFileIdentity(pinned, effectiveExpectedSourceWitness)) {
            throw new PdfRasterHostError('open', 'SOURCE_REPLACED', 'Source PDF identity no longer matches expected witness');
        }
        sourceWitness = pinned;

        const scratchRoot = options.scratchRoot ?? getAppTempDir();
        await mkdir(scratchRoot, {recursive: true});
        jobDir = await mkdtemp(join(scratchRoot, 'pdf-raster-'));
        if (process.platform !== 'win32') {
            await chmod(jobDir, 0o700);
        }
        stagedDir = join(jobDir, 'staged');
        await mkdir(stagedDir, {recursive: true, mode: 0o700});
        if (process.platform !== 'win32') {
            await chmod(stagedDir, 0o700);
        }

        let docInfo: Awaited<ReturnType<typeof runDesktopPageOpsWasm<'readViewerData'>>>;
        try {
            docInfo = await runDesktopPageOpsWasm(
                pageOpsWasmPath,
                {kind: 'readViewerData', inputPath: options.sourcePath, query: {kind: 'document'}},
                {
                    timeoutMs: options.openTimeoutMs ?? DEFAULT_OPEN_TIMEOUT_MS,
                    commandLabel: 'evb-pdf-page-ops(raster-open)',
                    ...(options.signal === undefined ? {} : {signal: options.signal}),
                    ...(workerBrokerRun === undefined ? {} : {brokerRun: workerBrokerRun}),
                    onTerminationProof: onWorkerTerminationProof,
                },
            );
        } catch (error) {
            const unproven = getUnprovenNativeTerminationDetail(error);
            if (unproven !== undefined) {
                observedUnprovenDetail ??= unproven;
            }
            throw mapDirectPageOpsError('open', error, options.signal);
        }
        if (docInfo.kind !== 'document' || !Number.isSafeInteger(docInfo.pageCount) || docInfo.pageCount < 1) {
            throw new PdfRasterHostError('open', 'DOCUMENT_OPEN_FAILED', 'Cannot read the PDF page tree');
        }
        numPages = docInfo.pageCount;
        await assertSourceWitnessCurrent('open');
        await effectiveAssertRevisionCurrent?.();
        options.signal?.throwIfAborted();

        const openDurationMs = Math.round(performance.now() - openStartedAt);

        const probePage = async (request: IPdfRasterPageProbeRequest): Promise<IPdfRasterPageProbeResult> => {
            if (revoked || closePromise !== null) {
                throw new PdfRasterHostError('probe', 'INVALID_STATE', 'Raster job is closed');
            }
            if (activePageBusy) {
                throw new PdfRasterHostError(
                    'probe',
                    'INVALID_STATE',
                    'PDF raster job only supports one in-flight page operation at a time',
                );
            }
            if (!Number.isSafeInteger(request.page) || request.page < 1 || request.page > numPages) {
                throw new PdfRasterHostError('probe', 'INVALID_STATE', `Page ${request.page} is out of range 1..${numPages}`);
            }
            const combinedController = new AbortController();
            const onJobAbort = () => combinedController.abort(options.signal?.reason);
            const onPageAbort = () => combinedController.abort(request.signal?.reason);
            if (options.signal?.aborted) {
                throw abortErrorFromSignal(options.signal);
            }
            if (request.signal?.aborted) {
                throw abortErrorFromSignal(request.signal);
            }
            options.signal?.addEventListener('abort', onJobAbort, {once: true});
            request.signal?.addEventListener('abort', onPageAbort, {once: true});
            activePageBusy = true;
            try {
                await assertSourceWitnessCurrent('probe');
                await effectiveAssertRevisionCurrent?.();
                const pageData = await runDesktopPageOpsWasm(
                    pageOpsWasmPath,
                    {kind: 'readViewerData', inputPath: options.sourcePath, query: {kind: 'page', pageNumber: request.page}},
                    {
                        timeoutMs: request.timeoutMs ?? DEFAULT_PAGE_TIMEOUT_MS,
                        commandLabel: 'evb-pdf-page-ops(raster-probe)',
                        signal: combinedController.signal,
                        ...(workerBrokerRun === undefined ? {} : {brokerRun: workerBrokerRun}),
                        onTerminationProof: onWorkerTerminationProof,
                    },
                );
                if (pageData.kind !== 'page') {
                    throw new PdfRasterHostError('probe', 'DIMENSION_MISMATCH', `PDF page ${request.page} geometry could not be read`);
                }
                const {view, userUnit, rotation} = pageData;
                if (
                    !Array.isArray(view) ||
                    view.length !== 4 ||
                    !view.every((coord) => typeof coord === 'number' && Number.isFinite(coord)) ||
                    typeof userUnit !== 'number' ||
                    !Number.isFinite(userUnit) ||
                    userUnit <= 0 ||
                    typeof rotation !== 'number' ||
                    !Number.isFinite(rotation)
                ) {
                    throw new PdfRasterHostError('probe', 'DIMENSION_MISMATCH', `PDF page ${request.page} exposed invalid geometry`);
                }
                await assertSourceWitnessCurrent('probe');
                await effectiveAssertRevisionCurrent?.();
                seqCounter += 1;
                return {
                    seq: seqCounter,
                    page: request.page,
                    view: [view[0]!, view[1]!, view[2]!, view[3]!],
                    userUnit,
                    rotate: normalizePdfPageRotation(rotation),
                };
            } catch (error) {
                const unproven = getUnprovenNativeTerminationDetail(error);
                if (unproven !== undefined) {
                    observedUnprovenDetail ??= unproven;
                }
                throw mapDirectPageOpsError('probe', error, combinedController.signal);
            } finally {
                options.signal?.removeEventListener('abort', onJobAbort);
                request.signal?.removeEventListener('abort', onPageAbort);
                activePageBusy = false;
            }
        };

        const renderPage = async (request: IPdfRasterPageRequest): Promise<IPdfRasterPageResult> => {
            if (revoked || closePromise !== null) {
                throw new PdfRasterHostError('render', 'INVALID_STATE', 'Raster job is closed');
            }
            if (activePageBusy) {
                throw new PdfRasterHostError(
                    'render',
                    'INVALID_STATE',
                    'PDF raster job only supports one in-flight page operation at a time',
                );
            }
            if (!Number.isSafeInteger(request.page) || request.page < 1 || request.page > numPages) {
                throw new PdfRasterHostError('render', 'INVALID_STATE', `Page ${request.page} is out of range 1..${numPages}`);
            }
            if (!Number.isFinite(request.dpi) || request.dpi <= 0) {
                throw new PdfRasterHostError('render', 'INVALID_STATE', `Invalid raster DPI: ${request.dpi}`);
            }
            if (!Number.isFinite(request.userUnit) || request.userUnit <= 0) {
                throw new PdfRasterHostError('render', 'INVALID_STATE', `Invalid PDF UserUnit: ${request.userUnit}`);
            }
            if (
                !Number.isFinite(request.box.xPoints) ||
                !Number.isFinite(request.box.yPoints) ||
                !Number.isFinite(request.box.widthPoints) ||
                !Number.isFinite(request.box.heightPoints) ||
                request.box.widthPoints <= 0 ||
                request.box.heightPoints <= 0
            ) {
                throw new PdfRasterHostError('render', 'INVALID_STATE', `Invalid page box for page ${request.page}`);
            }
            const rotation = normalizePdfPageRotation(request.rotation);
            const resolvedDims = request.region
                ? {widthPx: request.region.width, heightPx: request.region.height}
                : resolvePdfRasterDimensions(
                      {
                          widthPoints: request.box.widthPoints,
                          heightPoints: request.box.heightPoints,
                          rotation,
                          userUnit: request.userUnit,
                      },
                      request.dpi,
                  );
            const width = resolvedDims.widthPx;
            const height = resolvedDims.heightPx;
            if (
                !Number.isSafeInteger(width) ||
                !Number.isSafeInteger(height) ||
                width < 1 ||
                height < 1 ||
                width > limits.maxDimensionPx ||
                height > limits.maxDimensionPx ||
                width * height > limits.maxPixels
            ) {
                throw new PdfRasterHostError(
                    'render',
                    'RASTER_TOO_LARGE',
                    `Page ${request.page} raster ${width}x${height} exceeds limits (${limits.maxDimensionPx}px, ${limits.maxPixels} pixels)`,
                );
            }
            const pagePixels = width * height;
            if (effectiveMaxJobTotalPixels !== undefined && cumulativeJobPixels + pagePixels > effectiveMaxJobTotalPixels) {
                throw new PdfRasterHostError(
                    'render',
                    'RASTER_TOO_LARGE',
                    `Cumulative job raster pixels (${cumulativeJobPixels + pagePixels}) exceed limit (${effectiveMaxJobTotalPixels})`,
                );
            }
            const channels: TPdfRasterChannels = request.channels ?? 3;
            const expectedPnm = computePnmByteLength(width, height, channels);
            const effectiveComplexity = resolveEffectivePageComplexity(pagePixels, request.complexity);
            const pageResources = estimatePdfRasterPageResources(limits, effectiveComplexity);
            const activeLease = ownedLease ?? getActiveJobBrokerLease(options.brokerRun);
            if (activeLease === undefined) {
                throw new PdfRasterHostError('render', 'INVALID_STATE', 'JobBroker lease is no longer active');
            }
            if (pageResources.estimatedResidentBytes > activeLease.resources.estimatedResidentBytes) {
                throw new PdfRasterHostError(
                    'render',
                    'COMPLEXITY_BUDGET_EXCEEDED',
                    `Page ${request.page} estimated raster memory (${pageResources.estimatedResidentBytes} B) exceeds lease budget (${activeLease.resources.estimatedResidentBytes} B)`,
                );
            }

            const retainedCallerBytes = Math.max(0, request.retainedCallerPagesBytes ?? 0);
            const requiredScratchBytes = retainedCallerBytes + expectedPnm.totalBytes;
            await assertPdfRasterScratchSpaceAvailable(stagedDir!, requiredScratchBytes, maxScratchBytes, minFreeDiskHeadroomBytes);
            peakScratchReservedBytes = Math.max(peakScratchReservedBytes, requiredScratchBytes);

            const combinedController = new AbortController();
            const onJobAbort = () => combinedController.abort(options.signal?.reason);
            const onPageAbort = () => combinedController.abort(request.signal?.reason);
            if (options.signal?.aborted) {
                throw abortErrorFromSignal(options.signal);
            }
            if (request.signal?.aborted) {
                throw abortErrorFromSignal(request.signal);
            }
            options.signal?.addEventListener('abort', onJobAbort, {once: true});
            request.signal?.addEventListener('abort', onPageAbort, {once: true});

            const pageRequiresExclusiveFlight = pageResources.estimatedResidentBytes >= PDF_RASTER_COMPLEXITY_EXCLUSIVE_THRESHOLD_BYTES;
            let releasePageFlight: (() => void) | null = null;
            let targetPath: string | null = null;
            activePageBusy = true;
            try {
                releasePageFlight = pageRequiresExclusiveFlight
                    ? await flightGate.acquireExclusive(combinedController.signal)
                    : await flightGate.acquireShared(combinedController.signal);

                await assertSourceWitnessCurrent('render');
                await effectiveAssertRevisionCurrent?.();
                combinedController.signal.throwIfAborted();

                const pageStartedAt = performance.now();
                seqCounter += 1;
                const pageSeq = seqCounter;
                const ext = channels === 1 ? 'pgm' : 'ppm';
                targetPath = join(stagedDir!, `page-${String(request.page).padStart(6, '0')}-${pageSeq}.${ext}`);
                const matrix = computeBoxNetpbmMatrix(request.box, rotation, request.userUnit, request.dpi, request.region);
                const tileIntent: 'none' | 'display' | 'print' =
                    request.annotations === 'disable' ? 'none' : request.intent === 'print' ? 'print' : 'display';
                const layerIntent: 'print' | undefined = tileIntent === 'none' && request.intent === 'print' ? 'print' : undefined;
                const layerPolicy = request.layerPolicy ?? 'intent-usage';

                const renderStartedAt = performance.now();
                await runDesktopPageOpsRenderPageToNetpbm(
                    pageOpsWasmPath,
                    {
                        inputPath: options.sourcePath,
                        outputPath: targetPath,
                        pageNumber: request.page,
                        width,
                        height,
                        channels,
                        matrix,
                        intent: tileIntent,
                        ...(layerIntent === undefined ? {} : {layerIntent}),
                        layerPolicy,
                        tileSizePx: limits.maxTilePx,
                    },
                    {
                        timeoutMs: request.timeoutMs ?? DEFAULT_PAGE_TIMEOUT_MS,
                        commandLabel: 'evb-pdf-page-ops(raster-page)',
                        signal: combinedController.signal,
                        ...(workerBrokerRun === undefined ? {} : {brokerRun: workerBrokerRun}),
                        onTerminationProof: onWorkerTerminationProof,
                    },
                );
                const renderDurationMs = Math.round(performance.now() - renderStartedAt);

                await assertSourceWitnessCurrent('verify');
                await effectiveAssertRevisionCurrent?.();
                combinedController.signal.throwIfAborted();

                const verifyStartedAt = performance.now();
                const verified = await verifyStagedNetpbmFile(targetPath, {width, height, channels});
                const verifyDurationMs = Math.round(performance.now() - verifyStartedAt);
                const totalDurationMs = Math.round(performance.now() - pageStartedAt);
                pagesRendered += 1;
                cumulativeJobPixels += pagePixels;
                return {
                    seq: pageSeq,
                    page: request.page,
                    outputPath: targetPath,
                    width: verified.width,
                    height: verified.height,
                    channels: verified.channels,
                    format: channels === 1 ? 'P5' : 'P6',
                    bytes: verified.expectedTotalBytes,
                    headerBytes: verified.headerBytes,
                    renderDurationMs,
                    downloadDurationMs: 0,
                    verifyDurationMs,
                    totalDurationMs,
                    rendererWorkingSetKb: null,
                };
            } catch (error) {
                if (targetPath !== null) {
                    await rm(targetPath, {force: true}).catch(() => undefined);
                }
                const unproven = getUnprovenNativeTerminationDetail(error);
                if (unproven !== undefined) {
                    observedUnprovenDetail ??= unproven;
                }
                throw mapDirectPageOpsError('render', error, combinedController.signal);
            } finally {
                options.signal?.removeEventListener('abort', onJobAbort);
                request.signal?.removeEventListener('abort', onPageAbort);
                releasePageFlight?.();
                activePageBusy = false;
            }
        };

        return {
            jobId,
            revisionId,
            numPages,
            rendererPid: 0,
            rendererStartTime: '',
            engineIdentity: 'evb-pdf-tile-direct',
            stagedDir: stagedDir!,
            sourceWitness: sourceWitness!,
            get isClosed() {
                return revoked || closePromise !== null;
            },
            probePage,
            renderPage,
            getMetrics: (): IPdfRasterJobMetrics => ({
                jobId,
                rendererPid: 0,
                rendererStartTime: '',
                engineIdentity: 'evb-pdf-tile-direct',
                rangeRequests: 0,
                aggregateReadBytes: 0,
                uniqueReadBytes: 0,
                pagesRendered,
                peakScratchReservedBytes,
                peakRendererWorkingSetKb: 0,
                rendererWorkingSetSamples: 0,
                openDurationMs,
                closeDurationMs,
                terminationProven,
            }),
            close: async (closeOpts = {}) => {
                const hadPriorClose = closePromise !== null;
                const result = await performClose({
                    ...(closeOpts.keepStagedOutputs === undefined ? {} : {keepStagedOutputs: closeOpts.keepStagedOutputs}),
                    ...(closeOpts.reason === undefined ? {} : {reason: closeOpts.reason}),
                });
                if (
                    hadPriorClose &&
                    closeOpts.keepStagedOutputs === false &&
                    result.terminationProven &&
                    !result.scratchRemoved &&
                    jobDir !== null
                ) {
                    const scratchRemoved = await removeJobScratch();
                    return {...result, scratchRemoved};
                }
                return result;
            },
            cleanupStagedOutputs: async () => {
                if (terminationProven !== true) {
                    throw new PdfRasterHostError(
                        'close',
                        terminationProven === false ? 'TERMINATION_UNPROVEN' : 'INVALID_STATE',
                        terminationProven === false
                            ? 'Cannot clean up staged outputs because PDF raster worker termination was not proven'
                            : 'Cannot clean up staged outputs before PDF raster worker exit is proven',
                    );
                }
                await removeJobScratch();
            },
        };
    } catch (error) {
        let closeError: unknown;
        try {
            await performClose({keepStagedOutputs: false, reason: getErrorMessage(error)});
        } catch (teardownError) {
            closeError = teardownError;
        }
        if (closeError !== undefined) {
            throw closeError;
        }
        throw error;
    }
}

/**
 * Opens one isolated PDF rasterization job. Routes production desktop callers
 * directly through the pooled `evb-pdf-page-ops` + `evb-pdf-tile.wasm` utility
 * process (bypassing hidden Chromium `BrowserWindow` startup), falling back to
 * the isolated hidden-renderer path only when Chromium-specific diagnostic/test
 * hooks are requested or native WASM artifacts are unavailable.
 */
export async function openPdfRasterJob(options: IOpenPdfRasterJobOptions): Promise<IPdfRasterJob> {
    if (
        options.assetsDir === undefined &&
        options.processOps === undefined &&
        options.onRendererReady === undefined &&
        options.onPageTileWritten === undefined
    ) {
        const directPaths = resolveDirectPageOpsWasmPaths();
        if (directPaths !== null) {
            return openPdfRasterJobDirectPageOps(options, directPaths.pageOpsWasmPath);
        }
    }
    if (!app.isReady()) {
        throw new PdfRasterHostError('handshake', 'INVALID_STATE', 'Electron app must be ready before opening a PDF raster host job');
    }
    options.signal?.throwIfAborted();

    const openStartedAt = performance.now();
    const jobId = `raster-${randomUUID()}`;
    const revisionId = options.revisionId ?? `rev-${randomBytes(8).toString('hex')}`;
    const nonce = randomBytes(16).toString('hex');
    const presetConfig: IPdfRasterLimitPreset | undefined =
        options.limitPreset === undefined ? undefined : PDF_RASTER_LIMIT_PRESETS[options.limitPreset];
    const effectiveMaxJobTotalPixels = options.maxJobTotalPixels ?? presetConfig?.maxJobTotalPixels;
    const mergedLimitOverrides =
        presetConfig === undefined
            ? options.limits
            : {
                  maxPixels: presetConfig.maxPixels,
                  maxDimensionPx: presetConfig.maxDimensionPx,
                  ...options.limits,
              };
    const limits = resolvePdfRasterOpenLimits(mergedLimitOverrides, options.memoryAllowanceBytes);
    const maxScratchBytes = options.maxScratchBytes ?? PDF_RASTER_DEFAULT_MAX_SCRATCH_BYTES;
    const minFreeDiskHeadroomBytes = options.minFreeDiskHeadroomBytes ?? DEFAULT_MIN_FREE_DISK_HEADROOM_BYTES;
    const rasterAssetsDir = options.assetsDir ?? resolveDefaultRasterAssetsDir();
    const preloadPath = join(rasterAssetsDir, 'preload.cjs');
    if (!existsSync(preloadPath)) {
        throw new PdfRasterHostError('handshake', 'INVALID_STATE', `PDF raster preload not found at ${preloadPath}`);
    }

    const processOps: IPdfRasterHostProcessOps = {
        ...defaultProcessOps,
        ...options.processOps,
    };
    const flightGate = options.flightGate ?? rasterHostFlightGate;

    if (options.derivedView !== undefined && resolve(options.sourcePath) !== resolve(options.derivedView.path)) {
        throw new PdfRasterHostError(
            'open',
            'INVALID_STATE',
            `Derived view path (${options.derivedView.path}) does not match raster sourcePath (${options.sourcePath})`,
        );
    }
    const effectiveExpectedSourceWitness = options.expectedSourceWitness ?? options.derivedView?.witness;
    const effectiveAssertRevisionCurrent =
        options.derivedView !== undefined
            ? async () => {
                  await options.derivedView!.assertCurrent();
                  await options.assertRevisionCurrent?.();
              }
            : options.assertRevisionCurrent;

    // 1. Validate enclosing broker lease OR acquire a standalone broker lease.
    let ownedLease: IJobBrokerLease | null = null;
    let resolveTerminationProof!: (proven: boolean) => void;
    let terminationProofSettled = false;
    const terminationProofPromise = new Promise<boolean>((resolveProof) => {
        resolveTerminationProof = (proven) => {
            if (terminationProofSettled) {
                return;
            }
            terminationProofSettled = true;
            resolveProof(proven);
        };
    });

    const activeEnclosingLease = getActiveJobBrokerLease(options.brokerRun);
    if (options.brokerRun !== undefined && activeEnclosingLease === undefined) {
        throw new PdfRasterHostError('handshake', 'INVALID_STATE', 'Enclosing JobBroker run context does not hold an active lease');
    }
    if (options.brokerRun !== undefined) {
        if (options.complexity !== undefined) {
            const explicitOpenResources = estimatePdfRasterPageResources(limits, options.complexity);
            if (explicitOpenResources.estimatedResidentBytes > activeEnclosingLease!.resources.estimatedResidentBytes) {
                throw new PdfRasterHostError(
                    'open',
                    'COMPLEXITY_BUDGET_EXCEEDED',
                    `Estimated raster memory (${explicitOpenResources.estimatedResidentBytes} B) exceeds enclosing lease budget (${activeEnclosingLease!.resources.estimatedResidentBytes} B)`,
                );
            }
        }
        options.brokerRun.onTerminationProof(terminationProofPromise);
    } else {
        const standaloneBroker = options.broker ?? mainJobBroker;
        // Standalone open sizes its lease from D21 (missing complexity => conservative +256 MiB).
        const openResources = estimatePdfRasterPageResources(limits, options.complexity);
        const brokerCapacityBytes = standaloneBroker.getSnapshot().capacity.estimatedResidentBytes;
        if (openResources.estimatedResidentBytes > brokerCapacityBytes) {
            throw new PdfRasterHostError(
                'open',
                'COMPLEXITY_BUDGET_EXCEEDED',
                `Estimated raster memory (${openResources.estimatedResidentBytes} B) exceeds broker capacity (${brokerCapacityBytes} B)`,
            );
        }
        ownedLease = await standaloneBroker.acquire({
            ownerId: options.ownerId ?? `pdf-raster:${jobId}`,
            kind: 'pdf-raster-host',
            priority: options.priority ?? 'user',
            memoryAdmissionTimeoutMs: null,
            resources: openResources,
            ...(options.signal === undefined ? {} : {signal: options.signal}),
        });
    }
    // Bind K1 renderer exit proof onto any derived view BEFORE launching the renderer
    // (including under standalone admission) so dispose() never deletes the stage on unproven exit.
    try {
        options.derivedView?.trackConsumerTerminationProof(terminationProofPromise);
    } catch (error) {
        resolveTerminationProof(true);
        ownedLease?.release();
        ownedLease = null;
        throw error;
    }

    let rangeReader: IBoundedPdfRangeReader | null = null;
    let jobDir: string | null = null;
    let sessionDir: string | null = null;
    let stagedDir: string | null = null;
    let jobSession: Session | null = null;
    let win: BrowserWindow | null = null;
    let windowLaunched = false;
    let port1: MessagePortMain | null = null;
    let rendererPid = 0;
    let rendererStartTime = '';
    let rendererWebContentsId = -1;
    let rendererCrashed = false;
    let rendererEngineIdentity = 'evb-pdf-tile';
    let numPages = 0;
    let seqCounter = 0;
    let pagesRendered = 0;
    let cumulativeJobPixels = 0;
    let peakScratchReservedBytes = SESSION_SCRATCH_OVERHEAD_BYTES;
    let peakRendererWorkingSetKb = 0;
    let rendererWorkingSetSamples = 0;
    let closeDurationMs: number | null = null;
    let terminationProven: boolean | null = null;
    let lateExitProofPromise: Promise<boolean> | undefined;
    const getLateExitProof = (): Promise<boolean> | undefined => {
        if (terminationProven !== false || rendererPid <= 0 || rendererStartTime.length === 0) {
            return undefined;
        }
        lateExitProofPromise ??= watchLateExclusiveRendererExit(
            rendererPid,
            rendererStartTime,
            processOps,
            options.lateExitPollMs ?? DEFAULT_LATE_EXIT_POLL_INTERVAL_MS,
        );
        return lateExitProofPromise;
    };
    let revoked = false;
    let activePageStream: IActivePageStream | null = null;
    let closePromise: Promise<IPdfRasterCloseResult> | null = null;
    let activePageBusy = false;

    const recordWorkingSetSample = (): number | null => {
        if (rendererPid <= 0) {
            return null;
        }
        const sampledKb = sampleRendererWorkingSetKb(rendererPid);
        if (sampledKb !== null && sampledKb > 0) {
            rendererWorkingSetSamples += 1;
            peakRendererWorkingSetKb = Math.max(peakRendererWorkingSetKb, sampledKb);
        }
        return sampledKb;
    };

    type TMessageWaiter = {
        match: (message: TPdfRasterRendererToMainMessage) => boolean;
        resolve: (message: TPdfRasterRendererToMainMessage) => void;
        reject: (error: Error) => void;
    };
    const messageWaiters = new Set<TMessageWaiter>();

    const rejectAllWaiters = (error: Error) => {
        for (const waiter of Array.from(messageWaiters)) {
            messageWaiters.delete(waiter);
            waiter.reject(error);
        }
    };

    const postToRenderer = (message: TPdfRasterMainToRendererMessage) => {
        if (!port1) {
            return;
        }
        try {
            port1.postMessage(message);
        } catch {
            // Port may already be closed.
        }
    };

    const waitForRendererMessage = <TType extends TPdfRasterRendererToMainMessage['type']>(
        predicate: (message: TPdfRasterRendererToMainMessage) => message is Extract<TPdfRasterRendererToMainMessage, {type: TType}>,
        timeoutMs: number,
        stage: TPdfRasterFailureStage,
        signal?: AbortSignal,
    ): Promise<Extract<TPdfRasterRendererToMainMessage, {type: TType}>> => {
        if (revoked) {
            return Promise.reject(new PdfRasterHostError(stage, 'CANCELED', 'Raster job is closed or canceled'));
        }
        if (rendererCrashed) {
            return Promise.reject(new PdfRasterHostError(stage, 'RENDERER_CRASHED', 'Hidden raster renderer crashed'));
        }
        if (signal?.aborted) {
            return Promise.reject(abortErrorFromSignal(signal));
        }
        return new Promise((resolveMessage, rejectMessage) => {
            const timer = setTimeout(
                () => {
                    cleanup();
                    rejectMessage(new PdfRasterHostError(stage, 'DEADLINE_EXCEEDED', `Timed out waiting for renderer at stage ${stage}`));
                },
                Math.max(1, timeoutMs),
            );
            timer.unref();
            const onAbort = () => {
                cleanup();
                rejectMessage(abortErrorFromSignal(signal!));
            };
            const cleanup = () => {
                clearTimeout(timer);
                signal?.removeEventListener('abort', onAbort);
                messageWaiters.delete(waiter);
            };
            const waiter: TMessageWaiter = {
                match: (message) => predicate(message) || message.type === 'failed',
                resolve: (message) => {
                    cleanup();
                    if (message.type === 'failed') {
                        rejectMessage(new PdfRasterHostError(message.stage, message.code, message.reason));
                        return;
                    }
                    resolveMessage(message as Extract<TPdfRasterRendererToMainMessage, {type: TType}>);
                },
                reject: (error) => {
                    cleanup();
                    rejectMessage(error);
                },
            };
            signal?.addEventListener('abort', onAbort, {once: true});
            messageWaiters.add(waiter);
        });
    };

    const pendingStreamCleanups = new Set<Promise<void>>();

    const beginAbortActivePageStream = (target?: IActivePageStream): Promise<void> => {
        const pending = target ?? activePageStream;
        if (!pending) {
            return Promise.resolve();
        }
        if (activePageStream === pending) {
            activePageStream = null;
        }
        const cleanup = pending.writer.abortAndCleanup();
        pendingStreamCleanups.add(cleanup);
        void cleanup.finally(() => {
            pendingStreamCleanups.delete(cleanup);
        });
        return cleanup;
    };

    const abortActivePageStream = async (target?: IActivePageStream) => {
        await beginAbortActivePageStream(target);
    };

    const SCRATCH_RM_OPTIONS = {
        recursive: true,
        force: true,
        maxRetries: 3,
        retryDelay: 50,
    } as const;

    const removeJobScratch = async (): Promise<boolean> => {
        // Always delete staged raster outputs first so a locked Windows Chromium
        // session file (e.g. session/DIPS or session/DIPS-wal held open in the
        // main process by session.fromPath()) never prevents staged output
        // removal or aborts cleanupStagedOutputs().
        if (stagedDir !== null) {
            await rm(stagedDir, SCRATCH_RM_OPTIONS);
        }
        if (jobDir === null) {
            return true;
        }
        try {
            await rm(jobDir, SCRATCH_RM_OPTIONS);
            return true;
        } catch (error) {
            logger.warn('Failed to remove PDF raster job scratch directory', {
                jobId,
                jobDir,
                error: getErrorMessage(error),
            });
            return false;
        }
    };

    const performClose = async (closeOptions: {keepStagedOutputs?: boolean; reason?: string; canceled?: boolean} = {}) => {
        if (closePromise !== null) {
            return closePromise;
        }
        closePromise = (async (): Promise<IPdfRasterCloseResult> => {
            const closeStartedAt = performance.now();
            revoked = true;
            const keepStagedOutputs = closeOptions.keepStagedOutputs ?? true;
            const reason = closeOptions.reason ?? 'Closed by host';
            const stopError = new PdfRasterHostError('close', closeOptions.canceled ? 'CANCELED' : 'INVALID_STATE', reason);

            // 1. Revoke reads & start aborting any active staged tile write immediately
            // without blocking renderer teardown if a disk write is stalled.
            void beginAbortActivePageStream();

            // 2. Cooperative renderer close if still alive and port bound.
            if (port1 !== null && !rendererCrashed && win !== null && !win.isDestroyed()) {
                const closedWaiter = new Promise<void>((resolveClosed) => {
                    const timer = setTimeout(() => {
                        messageWaiters.delete(waiter);
                        resolveClosed();
                    }, options.cooperativeShutdownMs ?? DEFAULT_COOPERATIVE_SHUTDOWN_MS);
                    timer.unref();
                    const waiter: TMessageWaiter = {
                        match: (message) => message.type === 'closed',
                        resolve: () => {
                            clearTimeout(timer);
                            messageWaiters.delete(waiter);
                            resolveClosed();
                        },
                        reject: () => {
                            clearTimeout(timer);
                            messageWaiters.delete(waiter);
                            resolveClosed();
                        },
                    };
                    messageWaiters.add(waiter);
                });
                postToRenderer(closeOptions.canceled ? {type: 'cancel', job: jobId, reason} : {type: 'close', job: jobId});
                await closedWaiter;
            }

            rejectAllWaiters(stopError);

            if (port1 !== null) {
                try {
                    port1.close();
                } catch {
                    // Best-effort port close.
                }
                port1 = null;
            }

            let rendererProcessNeverSpawned = false;
            if (win !== null && !win.isDestroyed()) {
                if (rendererPid <= 0 || rendererStartTime.length === 0) {
                    try {
                        const candidatePid = win.webContents.getOSProcessId();
                        if (candidatePid <= 0 && rendererPid <= 0 && !rendererCrashed) {
                            // Chromium has not spawned an OS renderer process for this
                            // WebContents yet (e.g. abort before loadURL bound a process)
                            // and no MessagePort or PDF data was ever transferred.
                            rendererProcessNeverSpawned = true;
                        } else {
                            assertExclusiveRendererPid(rendererWebContentsId, candidatePid, processOps.getAllWebContents());
                            const candidateStart = await processOps.readProcessStartTime(candidatePid);
                            if (candidateStart && candidateStart !== 'denied') {
                                rendererPid = candidatePid;
                                rendererStartTime = candidateStart;
                            }
                        }
                    } catch {
                        // Leave OS identity unproven so K1 retains the broker lease and scratch below.
                    }
                }
                if (win !== null && !win.isDestroyed()) {
                    recordWorkingSetSample();
                    try {
                        win.destroy();
                    } catch {
                        // Best-effort destroy.
                    }
                }
            }
            win = null;

            // 3. Prove OS PID + creation-time exit BEFORE releasing leases or deleting scratch (K1).
            // Exit is trivially proven ONLY if no BrowserWindow was launched or Chromium
            // had not yet spawned an OS renderer process before win.destroy(); once a
            // renderer process exists, missing PID or creation time is unproven under K1.
            let proven: boolean;
            if (!windowLaunched || rendererProcessNeverSpawned) {
                proven = true;
            } else if (rendererPid > 0 && rendererStartTime.length > 0) {
                proven = await proveExclusiveRendererExit(rendererWebContentsId, rendererPid, rendererStartTime, {
                    graceExitMs: options.graceExitMs ?? DEFAULT_GRACE_EXIT_MS,
                    sigtermWaitMs: options.sigtermWaitMs ?? DEFAULT_SIGTERM_WAIT_MS,
                    sigkillWaitMs: options.sigkillWaitMs ?? DEFAULT_SIGKILL_WAIT_MS,
                    ...(options.processOps === undefined ? {} : {processOps: options.processOps}),
                });
            } else {
                proven = false;
            }
            terminationProven = proven;
            resolveTerminationProof(proven);

            // 4. Close pinned source handle regardless so no fd leaks.
            await rangeReader?.close().catch(() => undefined);

            let scratchRemoved = false;
            if (proven) {
                // Release standalone lease ONLY after proven exit.
                ownedLease?.release();
                ownedLease = null;

                if (jobSession !== null) {
                    try {
                        await jobSession.clearStorageData();
                    } catch {
                        // Best-effort session storage clear.
                    }
                    try {
                        await jobSession.closeAllConnections();
                    } catch {
                        // Best-effort connection close.
                    }
                    jobSession = null;
                }

                if (keepStagedOutputs) {
                    if (sessionDir !== null) {
                        await rm(sessionDir, SCRATCH_RM_OPTIONS).catch(() => undefined);
                    }
                } else {
                    if (pendingStreamCleanups.size > 0) {
                        const waitGraceMs = Math.min(500, options.graceExitMs ?? 500);
                        await Promise.race([Promise.allSettled([...pendingStreamCleanups]), processOps.delay(waitGraceMs)]);
                    }
                    if (pendingStreamCleanups.size === 0) {
                        scratchRemoved = await removeJobScratch();
                    } else {
                        // A stalled tile write still owns its FileHandle; keep ownership
                        // and remove scratch as soon as its cleanup settles so teardown
                        // never stalls past the deadline or holds the flight slot.
                        const outstanding = [...pendingStreamCleanups];
                        void Promise.allSettled(outstanding).then(() => removeJobScratch().catch(() => undefined));
                    }
                }
            } else {
                // K1: Unproven termination retains broker lease and keeps scratch untouched.
                logger.warn('PDF raster renderer exit could not be proven; retaining broker lease and scratch directory', {
                    jobId,
                    rendererPid,
                    jobDir,
                });
            }

            closeDurationMs = Math.round(performance.now() - closeStartedAt);

            if (!proven) {
                const detail =
                    rendererPid > 0 && rendererStartTime.length > 0
                        ? `Hidden PDF raster renderer PID ${rendererPid} (startTime=${rendererStartTime}) could not be proven exited`
                        : `Hidden PDF raster renderer exit could not be proven because renderer OS identity was not established (pid=${rendererPid}, startTime=${rendererStartTime || 'unknown'})`;
                const unprovenError = markUnprovenNativeTermination(
                    new PdfRasterHostError('close', 'TERMINATION_UNPROVEN', detail),
                    detail,
                );
                throw unprovenError;
            }

            return {
                terminationProven: proven,
                closeDurationMs,
                scratchRemoved,
                stagedDir: stagedDir ?? '',
            };
        })();
        return closePromise;
    };

    const handleJobAbort = () => {
        void performClose({
            keepStagedOutputs: false,
            reason: options.signal?.reason instanceof Error ? options.signal.reason.message : 'PDF raster job aborted',
            canceled: true,
        }).catch(() => undefined);
    };

    try {
        // 2. Pin source & witness before allocating scratch or renderer.
        // Startup owns teardown until all resources are initialized; handleJobAbort is
        // only attached once open completes so a mid-startup cancel never caches a
        // premature pre-allocation closePromise.
        options.signal?.throwIfAborted();
        rangeReader = await createBoundedPdfRangeReader({
            sourcePath: options.sourcePath,
            ...(effectiveExpectedSourceWitness === undefined ? {} : {expectedWitness: effectiveExpectedSourceWitness}),
            ...(effectiveAssertRevisionCurrent === undefined ? {} : {assertRevisionCurrent: effectiveAssertRevisionCurrent}),
            ...(options.signal === undefined ? {} : {signal: options.signal}),
            limits,
        });
        options.signal?.throwIfAborted();

        // 3. Allocate exclusive 0700 job scratch root with dedicated disk-backed session & staged dir.
        const scratchBase = options.scratchRoot ?? getAppTempDir();
        await mkdir(scratchBase, {recursive: true});
        options.signal?.throwIfAborted();
        jobDir = await mkdtemp(join(scratchBase, 'pdf-raster-host-'));
        await chmod(jobDir, 0o700).catch(() => undefined);
        sessionDir = join(jobDir, 'session');
        stagedDir = join(jobDir, 'staged');
        await mkdir(sessionDir, {recursive: true, mode: 0o700});
        await mkdir(stagedDir, {recursive: true, mode: 0o700});

        await assertPdfRasterScratchSpaceAvailable(jobDir, SESSION_SCRATCH_OVERHEAD_BYTES, maxScratchBytes, minFreeDiskHeadroomBytes);
        options.signal?.throwIfAborted();

        // 4. Create dedicated disk-backed Electron session (never in-memory, never defaultSession).
        jobSession = session.fromPath(sessionDir, {cache: false});
        await configureIsolatedRasterSession(jobSession, rasterAssetsDir);
        options.signal?.throwIfAborted();

        // Fail closed on any unexpected download attempt from the sandboxed raster session.
        jobSession.on('will-download', (event, item) => {
            event.preventDefault();
            try {
                item.cancel();
            } catch {
                // Best-effort refuse.
            }
        });

        // 5. Launch hidden sandboxed BrowserWindow with exclusive session & minimal port-forwarder preload.
        win = new BrowserWindow({
            show: false,
            focusable: false,
            skipTaskbar: true,
            width: 64,
            height: 64,
            paintWhenInitiallyHidden: true,
            webPreferences: {
                sandbox: true,
                contextIsolation: true,
                nodeIntegration: false,
                nodeIntegrationInWorker: false,
                nodeIntegrationInSubFrames: false,
                webviewTag: false,
                javascript: true,
                spellcheck: false,
                backgroundThrottling: false,
                preload: preloadPath,
                session: jobSession,
            },
        });
        windowLaunched = true;
        rendererWebContentsId = win.webContents.id;

        // Deny popups, navigation, redirects, and webviews.
        win.webContents.setWindowOpenHandler(() => ({action: 'deny'}));
        win.webContents.on('will-navigate', (event, url) => {
            if (url !== PDF_RASTER_ENTRY_URL) {
                event.preventDefault();
            }
        });
        win.webContents.on('will-redirect', (event) => {
            event.preventDefault();
        });
        win.webContents.on('will-attach-webview', (event) => {
            event.preventDefault();
        });

        // Register crash/exit observation BEFORE issuing any work.
        win.webContents.on('render-process-gone', (_event, details) => {
            rendererCrashed = true;
            const crashError = new PdfRasterHostError(
                'render',
                'RENDERER_CRASHED',
                `Hidden PDF raster renderer exited unexpectedly (${details.reason}, exitCode=${details.exitCode})`,
            );
            rejectAllWaiters(crashError);
            void abortActivePageStream();
        });
        win.on('closed', () => {
            rejectAllWaiters(new PdfRasterHostError('close', 'RENDERER_CRASHED', 'Hidden PDF raster window closed unexpectedly'));
        });

        // 6. Load isolated entry page, prove exclusive renderer OS PID + creation time.
        options.signal?.throwIfAborted();
        if (options.signal) {
            let onLoadAbort: (() => void) | null = null;
            const loadPromise = win.loadURL(PDF_RASTER_ENTRY_URL);
            try {
                await Promise.race([
                    loadPromise,
                    new Promise<never>((_resolve, reject) => {
                        onLoadAbort = () => reject(abortErrorFromSignal(options.signal!));
                        options.signal!.addEventListener('abort', onLoadAbort, {once: true});
                    }),
                ]);
            } catch (loadError) {
                // Avoid unhandled rejection if loadURL rejects after abort triggers win.destroy().
                loadPromise.catch(() => undefined);
                throw loadError;
            } finally {
                if (onLoadAbort !== null) {
                    options.signal.removeEventListener('abort', onLoadAbort);
                }
            }
        } else {
            await win.loadURL(PDF_RASTER_ENTRY_URL);
        }
        options.signal?.throwIfAborted();

        const observedPid = win.webContents.getOSProcessId();
        assertExclusiveRendererPid(rendererWebContentsId, observedPid, processOps.getAllWebContents());
        rendererPid = observedPid;
        const observedStart = await processOps.readProcessStartTime(observedPid);
        if (!observedStart || observedStart === 'denied') {
            throw new PdfRasterHostError(
                'handshake',
                'EXCLUSIVE_RENDERER_UNPROVEN',
                `Could not capture OS creation time for hidden raster renderer PID ${observedPid}`,
            );
        }
        rendererStartTime = observedStart;
        options.signal?.throwIfAborted();

        recordWorkingSetSample();

        // 7. Bind one MessageChannelMain port to this webContents & job nonce.
        const {port1: mainPort, port2: rendererPort} = new MessageChannelMain();
        port1 = mainPort;
        mainPort.on('message', (event) => {
            const parsed = parsePdfRasterRendererToMainMessage(event.data);
            if (!parsed) {
                rejectAllWaiters(new PdfRasterHostError('handshake', 'INVALID_MESSAGE', 'Renderer sent an invalid protocol frame'));
                return;
            }
            if (parsed.job !== jobId) {
                rejectAllWaiters(new PdfRasterHostError('handshake', 'STALE_JOB', `Stale job frame: ${parsed.job}`));
                return;
            }
            if (parsed.type === 'read') {
                void (async () => {
                    if (revoked || !rangeReader) {
                        postToRenderer({
                            type: 'rangeError',
                            job: jobId,
                            requestId: parsed.requestId,
                            code: 'CANCELED',
                            reason: 'Range reads revoked',
                        });
                        return;
                    }
                    if (parsed.revision !== revisionId) {
                        postToRenderer({
                            type: 'rangeError',
                            job: jobId,
                            requestId: parsed.requestId,
                            code: 'STALE_JOB',
                            reason: `Range read revision mismatch: ${parsed.revision}`,
                        });
                        return;
                    }
                    try {
                        const bytes = await rangeReader.readRange(parsed.offset, parsed.length);
                        if (revoked) {
                            return;
                        }
                        postToRenderer({
                            type: 'range',
                            job: jobId,
                            requestId: parsed.requestId,
                            offset: parsed.offset,
                            bytes,
                        });
                    } catch (error) {
                        const code: TPdfRasterFailureCode =
                            error instanceof PdfRasterHostError
                                ? error.code
                                : isSourceReplacedError(error)
                                  ? 'SOURCE_REPLACED'
                                  : 'DOCUMENT_OPEN_FAILED';
                        const reason = getErrorMessage(error);
                        postToRenderer({
                            type: 'rangeError',
                            job: jobId,
                            requestId: parsed.requestId,
                            code,
                            reason,
                        });
                        if (code === 'SOURCE_REPLACED' || code === 'RANGE_LIMIT_EXCEEDED') {
                            rejectAllWaiters(new PdfRasterHostError('range', code, reason, {cause: error}));
                        }
                    }
                })();
                return;
            }
            if (parsed.type === 'tile') {
                void (async () => {
                    const stream = activePageStream;
                    if (revoked || !stream || stream.seq !== parsed.seq) {
                        const stateError = new PdfRasterHostError(
                            'sink',
                            revoked ? 'CANCELED' : 'INVALID_STATE',
                            `Unexpected tile ${parsed.tileIndex} for seq ${parsed.seq}`,
                        );
                        if (stream) {
                            stream.streamError = stateError;
                            await abortActivePageStream(stream);
                        }
                        rejectAllWaiters(stateError);
                        return;
                    }
                    if (stream.writingTile) {
                        const concurrencyError = new PdfRasterHostError(
                            'sink',
                            'INVALID_STATE',
                            `Concurrent tile ${parsed.tileIndex} arrived before previous tileAck`,
                        );
                        stream.streamError = concurrencyError;
                        await abortActivePageStream(stream);
                        rejectAllWaiters(concurrencyError);
                        return;
                    }
                    if (Date.now() > stream.deadline) {
                        const deadlineError = new PdfRasterHostError('sink', 'DEADLINE_EXCEEDED', 'Tile stream exceeded page deadline');
                        stream.streamError = deadlineError;
                        await abortActivePageStream(stream);
                        rejectAllWaiters(deadlineError);
                        return;
                    }
                    stream.writingTile = true;
                    const writeStartedAt = performance.now();
                    try {
                        await stream.writer.writeTile(parsed);
                        stream.tileWriteDurationMs += performance.now() - writeStartedAt;
                        stream.writingTile = false;
                        if (revoked || activePageStream !== stream) {
                            await stream.writer.abortAndCleanup();
                            return;
                        }
                        options.onPageTileWritten?.({
                            jobId,
                            seq: parsed.seq,
                            page: stream.page,
                            tileIndex: parsed.tileIndex,
                            targetPath: stream.targetPath,
                        });
                        if (revoked || activePageStream !== stream) {
                            await stream.writer.abortAndCleanup();
                            return;
                        }
                        postToRenderer({
                            type: 'tileAck',
                            job: jobId,
                            seq: parsed.seq,
                            tileIndex: parsed.tileIndex,
                        });
                    } catch (error) {
                        stream.writingTile = false;
                        const hostError =
                            error instanceof PdfRasterHostError
                                ? error
                                : new PdfRasterHostError('sink', 'SINK_FAILED', getErrorMessage(error), {cause: error});
                        stream.streamError = hostError;
                        await abortActivePageStream(stream);
                        rejectAllWaiters(hostError);
                    }
                })();
                return;
            }
            if (parsed.type === 'pageComplete' && activePageStream !== null && activePageStream.writingTile) {
                const concurrencyError = new PdfRasterHostError(
                    'verify',
                    'INVALID_STATE',
                    `Received pageComplete for seq ${parsed.seq} while a tile write was still in progress`,
                );
                activePageStream.streamError = concurrencyError;
                void abortActivePageStream(activePageStream);
                rejectAllWaiters(concurrencyError);
                return;
            }
            for (const waiter of Array.from(messageWaiters)) {
                if (waiter.match(parsed)) {
                    waiter.resolve(parsed);
                    return;
                }
            }
        });
        mainPort.start();

        const openTimeoutMs = options.openTimeoutMs ?? DEFAULT_OPEN_TIMEOUT_MS;
        const readyPromise = waitForRendererMessage(
            (msg): msg is Extract<TPdfRasterRendererToMainMessage, {type: 'ready'}> => msg.type === 'ready',
            openTimeoutMs,
            'handshake',
            options.signal,
        );
        win.webContents.postMessage(
            PDF_RASTER_PORT_CHANNEL,
            {
                type: PDF_RASTER_PORT_CHANNEL,
                job: jobId,
                nonce,
            },
            [rendererPort],
        );
        const readyMsg = await readyPromise;
        if (readyMsg.nonce !== nonce) {
            throw new PdfRasterHostError('handshake', 'INVALID_MESSAGE', 'Renderer handshake nonce mismatch');
        }
        rendererEngineIdentity = readyMsg.engineIdentity;

        options.onRendererReady?.({
            jobId,
            rendererPid,
            rendererStartTime,
            webContents: win.webContents,
        });
        options.signal?.throwIfAborted();

        // 8. Open the pinned PDF inside the isolated renderer via bounded range reads.
        const openedPromise = waitForRendererMessage(
            (msg): msg is Extract<TPdfRasterRendererToMainMessage, {type: 'opened'}> => msg.type === 'opened',
            openTimeoutMs,
            'open',
            options.signal,
        );
        postToRenderer({
            type: 'open',
            v: PDF_RASTER_PROTOCOL_VERSION,
            job: jobId,
            revision: revisionId,
            length: rangeReader.size,
            engineIdentity: rendererEngineIdentity,
            limits,
        });
        const openedMsg = await openedPromise;
        numPages = openedMsg.numPages;

        const openDurationMs = Math.round(performance.now() - openStartedAt);
        recordWorkingSetSample();

        const probePage = async (request: IPdfRasterPageProbeRequest): Promise<IPdfRasterPageProbeResult> => {
            if (revoked || closePromise !== null) {
                throw new PdfRasterHostError('probe', 'CANCELED', 'PDF raster job is closed or canceled');
            }
            if (activePageBusy) {
                throw new PdfRasterHostError('probe', 'INVALID_STATE', 'PDF raster host processes one page operation at a time');
            }
            if (rendererCrashed || !win || win.isDestroyed()) {
                throw new PdfRasterHostError('probe', 'RENDERER_CRASHED', 'Hidden PDF raster renderer is no longer alive');
            }
            if (!Number.isSafeInteger(request.page) || request.page < 1 || request.page > numPages) {
                throw new PdfRasterHostError('probe', 'PAGE_OUT_OF_RANGE', `Page ${String(request.page)} is out of range (1..${numPages})`);
            }
            options.signal?.throwIfAborted();
            request.signal?.throwIfAborted();

            const combinedController = new AbortController();
            const propagateAbort = (sourceSignal: AbortSignal) => {
                if (!combinedController.signal.aborted) {
                    combinedController.abort(abortErrorFromSignal(sourceSignal));
                }
            };
            const onJobSignal = () => propagateAbort(options.signal!);
            const onPageSignal = () => propagateAbort(request.signal!);
            options.signal?.addEventListener('abort', onJobSignal, {once: true});
            request.signal?.addEventListener('abort', onPageSignal, {once: true});

            activePageBusy = true;
            let dispatched = false;
            let retainBusyOnUnprovenExit = false;
            try {
                await rangeReader!.assertSourceCurrent();
                combinedController.signal.throwIfAborted();

                const seq = ++seqCounter;
                const timeoutMs = request.timeoutMs ?? options.openTimeoutMs ?? DEFAULT_OPEN_TIMEOUT_MS;
                const deadline = Date.now() + timeoutMs;

                const probedPromise = waitForRendererMessage(
                    (msg): msg is Extract<TPdfRasterRendererToMainMessage, {type: 'pageProbed'}> =>
                        msg.type === 'pageProbed' && msg.seq === seq,
                    timeoutMs,
                    'probe',
                    combinedController.signal,
                );
                dispatched = true;
                postToRenderer({
                    type: 'probePage',
                    job: jobId,
                    seq,
                    page: request.page,
                    deadline,
                });

                const probed = await probedPromise;
                await rangeReader!.assertSourceCurrent();
                combinedController.signal.throwIfAborted();

                return {
                    seq,
                    page: probed.page,
                    view: probed.view,
                    userUnit: probed.userUnit,
                    rotate: probed.rotate,
                };
            } catch (error) {
                const isDispatchedDeadline = dispatched && error instanceof PdfRasterHostError && error.code === 'DEADLINE_EXCEEDED';
                const isDispatchedSourceReplaced = dispatched && isSourceReplacedError(error);
                const isDispatchedRangeLimitExceeded =
                    dispatched && error instanceof PdfRasterHostError && error.code === 'RANGE_LIMIT_EXCEEDED';
                if (
                    dispatched &&
                    (combinedController.signal.aborted ||
                        revoked ||
                        isDispatchedDeadline ||
                        isDispatchedSourceReplaced ||
                        isDispatchedRangeLimitExceeded)
                ) {
                    options.signal?.removeEventListener('abort', handleJobAbort);
                    let closeError: unknown;
                    try {
                        await performClose({
                            keepStagedOutputs: isDispatchedRangeLimitExceeded && !combinedController.signal.aborted && !revoked,
                            reason: isDispatchedRangeLimitExceeded ? 'range-limit-exceeded' : getErrorMessage(error),
                            canceled: !isDispatchedSourceReplaced && !isDispatchedRangeLimitExceeded,
                        });
                    } catch (teardownError) {
                        closeError = teardownError;
                        if (terminationProven === false) {
                            retainBusyOnUnprovenExit = true;
                        }
                    }
                    if (closeError !== undefined) {
                        throw closeError;
                    }
                }
                throw error;
            } finally {
                options.signal?.removeEventListener('abort', onJobSignal);
                request.signal?.removeEventListener('abort', onPageSignal);
                if (!retainBusyOnUnprovenExit) {
                    activePageBusy = false;
                }
            }
        };

        const renderPage = async (request: IPdfRasterPageRequest): Promise<IPdfRasterPageResult> => {
            if (revoked || closePromise !== null) {
                throw new PdfRasterHostError('render', 'CANCELED', 'PDF raster job is closed or canceled');
            }
            if (activePageBusy) {
                throw new PdfRasterHostError('render', 'INVALID_STATE', 'PDF raster host renders one page at a time');
            }
            if (rendererCrashed || !win || win.isDestroyed()) {
                throw new PdfRasterHostError('render', 'RENDERER_CRASHED', 'Hidden PDF raster renderer is no longer alive');
            }
            options.signal?.throwIfAborted();
            request.signal?.throwIfAborted();

            const combinedController = new AbortController();
            const propagateAbort = (sourceSignal: AbortSignal) => {
                if (!combinedController.signal.aborted) {
                    combinedController.abort(abortErrorFromSignal(sourceSignal));
                }
            };
            const onJobSignal = () => propagateAbort(options.signal!);
            const onPageSignal = () => propagateAbort(request.signal!);
            options.signal?.addEventListener('abort', onJobSignal, {once: true});
            request.signal?.addEventListener('abort', onPageSignal, {once: true});

            activePageBusy = true;
            const totalStartedAt = performance.now();
            let dispatched = false;
            let pageRequiresExclusiveFlight = false;
            let releasePageFlight: (() => void) | null = null;
            let retainSlotOnUnprovenExit = false;
            let workingSetSampler: ReturnType<typeof setInterval> | null = null;
            let pageStream: IActivePageStream | null = null;
            let targetPath: string | null = null;
            let streamFinalized = false;
            let onStreamAbort: (() => void) | null = null;
            try {
                await rangeReader!.assertSourceCurrent();
                combinedController.signal.throwIfAborted();

                const rotation = normalizePdfPageRotation(request.rotation);
                if (typeof request.userUnit !== 'number' || !Number.isFinite(request.userUnit) || request.userUnit <= 0) {
                    throw new PdfRasterHostError(
                        'render',
                        'INVALID_MESSAGE',
                        `Page render request requires a finite positive userUnit (got ${String(request.userUnit)})`,
                    );
                }
                const userUnit = request.userUnit;
                const channels: TPdfRasterChannels = request.channels ?? 3;
                const intent: TPdfRasterIntent = request.intent ?? 'display';
                const layerPolicy: TPdfRasterLayerPolicy = request.layerPolicy ?? 'intent-usage';
                const annotations: TPdfRasterAnnotationMode = request.annotations ?? 'disable';
                const dimensions = request.region
                    ? {widthPx: request.region.width, heightPx: request.region.height}
                    : resolvePdfRasterDimensions(
                          {
                              widthPoints: request.box.widthPoints,
                              heightPoints: request.box.heightPoints,
                              rotation,
                              userUnit,
                          },
                          request.dpi,
                      );
                const {widthPx, heightPx} = dimensions;
                const pagePixels = widthPx * heightPx;
                if (
                    !Number.isSafeInteger(pagePixels) ||
                    widthPx > limits.maxDimensionPx ||
                    heightPx > limits.maxDimensionPx ||
                    pagePixels > limits.maxPixels
                ) {
                    throw new PdfRasterHostError(
                        'render',
                        'RASTER_TOO_LARGE',
                        `Planned raster ${widthPx}x${heightPx} exceeds limits (${limits.maxDimensionPx}px / ${limits.maxPixels} pixels)`,
                    );
                }
                if (
                    effectiveMaxJobTotalPixels !== undefined &&
                    (!Number.isSafeInteger(cumulativeJobPixels + pagePixels) ||
                        cumulativeJobPixels + pagePixels > effectiveMaxJobTotalPixels)
                ) {
                    throw new PdfRasterHostError(
                        'render',
                        'RASTER_TOO_LARGE',
                        `Planned raster ${widthPx}x${heightPx} pushes cumulative job pixels (${cumulativeJobPixels + pagePixels}) above limit (${effectiveMaxJobTotalPixels})`,
                    );
                }

                // Complexity-aware admission (D21) BEFORE painting or charging scratch:
                // resolve missing complexity PER PAGE conservatively (hasTransparencyGroup: true,
                // inventoryComplete: false) so no page bypasses D21 or inherits another page's inventory.
                const effectiveComplexity = resolveEffectivePageComplexity(pagePixels, request.complexity);
                const estimatedPageResources = estimatePdfRasterPageResources(limits, effectiveComplexity);
                const activeLease = activeEnclosingLease ?? ownedLease;
                if (activeLease !== null && estimatedPageResources.estimatedResidentBytes > activeLease.resources.estimatedResidentBytes) {
                    throw new PdfRasterHostError(
                        'render',
                        'COMPLEXITY_BUDGET_EXCEEDED',
                        `Estimated page resident memory (${estimatedPageResources.estimatedResidentBytes} B) exceeds active lease memory budget (${activeLease.resources.estimatedResidentBytes} B)`,
                    );
                }
                pageRequiresExclusiveFlight =
                    estimatedPageResources.estimatedResidentBytes > PDF_RASTER_COMPLEXITY_EXCLUSIVE_THRESHOLD_BYTES;

                const expectedLayout = computePnmByteLength(widthPx, heightPx, channels);
                const requiredScratch = estimatePdfRasterScratchBytes(expectedLayout.totalBytes, request.retainedCallerPagesBytes ?? 0);
                peakScratchReservedBytes = Math.max(peakScratchReservedBytes, requiredScratch);
                await assertPdfRasterScratchSpaceAvailable(jobDir!, requiredScratch, maxScratchBytes, minFreeDiskHeadroomBytes);
                combinedController.signal.throwIfAborted();

                releasePageFlight = pageRequiresExclusiveFlight
                    ? await flightGate.acquireExclusive(combinedController.signal)
                    : await flightGate.acquireShared(combinedController.signal);
                combinedController.signal.throwIfAborted();

                const seq = ++seqCounter;
                const timeoutMs = request.timeoutMs ?? DEFAULT_PAGE_TIMEOUT_MS;
                const deadline = Date.now() + timeoutMs;

                const ext = channels === 1 ? 'pgm' : 'ppm';
                targetPath = join(
                    stagedDir!,
                    `page-${String(request.page).padStart(4, '0')}-seq${seq}-${randomBytes(4).toString('hex')}.${ext}`,
                );
                const writerPromise = createStagedNetpbmTileWriter({
                    targetPath,
                    width: widthPx,
                    height: heightPx,
                    channels,
                    tileCapPx: limits.maxTilePx,
                });
                const writer = await new Promise<IStagedNetpbmTileWriter>((resolveWriter, rejectWriter) => {
                    let settled = false;
                    const cleanupLateWriter = () => {
                        void writerPromise
                            .then((lateWriter) => {
                                const cleanup = lateWriter.abortAndCleanup();
                                pendingStreamCleanups.add(cleanup);
                                void cleanup.finally(() => {
                                    pendingStreamCleanups.delete(cleanup);
                                });
                            })
                            .catch(() => undefined);
                    };
                    const onAbort = () => {
                        if (settled) {
                            return;
                        }
                        settled = true;
                        clearTimeout(timer);
                        cleanupLateWriter();
                        rejectWriter(
                            combinedController.signal.reason instanceof Error
                                ? combinedController.signal.reason
                                : new DOMException('PDF raster page canceled', 'AbortError'),
                        );
                    };
                    const timer = setTimeout(
                        () => {
                            if (settled) {
                                return;
                            }
                            settled = true;
                            combinedController.signal.removeEventListener('abort', onAbort);
                            cleanupLateWriter();
                            rejectWriter(
                                new PdfRasterHostError(
                                    'sink',
                                    'DEADLINE_EXCEEDED',
                                    `PDF raster staged header write exceeded timeout (${timeoutMs}ms)`,
                                ),
                            );
                        },
                        Math.max(1, timeoutMs),
                    );
                    timer.unref();
                    if (combinedController.signal.aborted) {
                        onAbort();
                        return;
                    }
                    combinedController.signal.addEventListener('abort', onAbort, {once: true});
                    writerPromise.then(
                        (readyWriter) => {
                            if (settled) {
                                return;
                            }
                            settled = true;
                            clearTimeout(timer);
                            combinedController.signal.removeEventListener('abort', onAbort);
                            resolveWriter(readyWriter);
                        },
                        (writerError) => {
                            if (settled) {
                                return;
                            }
                            settled = true;
                            clearTimeout(timer);
                            combinedController.signal.removeEventListener('abort', onAbort);
                            rejectWriter(writerError);
                        },
                    );
                });
                const remainingTimeoutMs = Math.max(1, deadline - Date.now());
                pageStream = {
                    seq,
                    page: request.page,
                    targetPath,
                    deadline,
                    writer,
                    tileWriteDurationMs: 0,
                    writingTile: false,
                    streamError: null,
                };
                activePageStream = pageStream;
                onStreamAbort = () => {
                    if (pageStream !== null) {
                        void abortActivePageStream(pageStream);
                    }
                };
                combinedController.signal.addEventListener('abort', onStreamAbort, {once: true});

                const pageCompletePromise = waitForRendererMessage(
                    (msg): msg is Extract<TPdfRasterRendererToMainMessage, {type: 'pageComplete'}> =>
                        msg.type === 'pageComplete' && msg.seq === seq,
                    remainingTimeoutMs,
                    'render',
                    combinedController.signal,
                );
                dispatched = true;
                recordWorkingSetSample();
                workingSetSampler = setInterval(() => {
                    recordWorkingSetSample();
                }, WORKING_SET_POLL_INTERVAL_MS);
                workingSetSampler.unref();
                postToRenderer({
                    type: 'render',
                    job: jobId,
                    seq,
                    page: request.page,
                    box: request.box,
                    rotation,
                    userUnit,
                    dpi: request.dpi,
                    ...(request.region === undefined ? {} : {region: request.region}),
                    width: widthPx,
                    height: heightPx,
                    intent,
                    layerPolicy,
                    annotations,
                    channels,
                    deadline,
                });

                const pageComplete = await pageCompletePromise;
                recordWorkingSetSample();
                const downloadDurationMs = Math.round(pageStream.tileWriteDurationMs);
                const renderDurationMs = Math.max(0, Math.round(performance.now() - totalStartedAt) - downloadDurationMs);
                combinedController.signal.throwIfAborted();

                if (pageComplete.bytes !== expectedLayout.totalBytes) {
                    await abortActivePageStream(pageStream);
                    throw new PdfRasterHostError(
                        'verify',
                        'VERIFICATION_FAILED',
                        `Renderer reported ${pageComplete.bytes} bytes, expected ${expectedLayout.totalBytes}`,
                    );
                }

                // Finalize exclusive writer (verifies exact tile coverage, pixel count, byte count, and file size)
                // then stream-verify on-disk P5/P6 header, dimensions, exact byte length, and source witness.
                const verifyStartedAt = performance.now();
                let headerInfo: IPnmHeaderInfo;
                const assertNotRevokedDuringVerify = () => {
                    if (revoked || closePromise !== null) {
                        throw new PdfRasterHostError('verify', 'CANCELED', 'PDF raster host closed during page verification');
                    }
                    combinedController.signal.throwIfAborted();
                };
                try {
                    await writer.finish();
                    streamFinalized = true;
                    if (activePageStream === pageStream) {
                        activePageStream = null;
                    }
                    assertNotRevokedDuringVerify();
                    headerInfo = await verifyStagedNetpbmFile(targetPath, {
                        width: widthPx,
                        height: heightPx,
                        channels,
                    });
                    assertNotRevokedDuringVerify();
                    await rangeReader!.assertSourceCurrent();
                    assertNotRevokedDuringVerify();
                } catch (error) {
                    await abortActivePageStream(pageStream);
                    await rm(targetPath, {force: true}).catch(() => undefined);
                    throw error;
                }
                const verifyDurationMs = Math.round(performance.now() - verifyStartedAt);

                pagesRendered += 1;
                cumulativeJobPixels += pagePixels;
                const workingSetKb = recordWorkingSetSample();

                return {
                    seq,
                    page: request.page,
                    outputPath: targetPath,
                    width: headerInfo.width,
                    height: headerInfo.height,
                    channels: headerInfo.channels,
                    format: headerInfo.format,
                    bytes: headerInfo.expectedTotalBytes,
                    headerBytes: headerInfo.headerBytes,
                    renderDurationMs,
                    downloadDurationMs,
                    verifyDurationMs,
                    totalDurationMs: Math.round(performance.now() - totalStartedAt),
                    rendererWorkingSetKb: workingSetKb,
                };
            } catch (error) {
                const hadStreamError = pageStream?.streamError !== null && pageStream?.streamError !== undefined;
                const isDispatchedDeadline = dispatched && error instanceof PdfRasterHostError && error.code === 'DEADLINE_EXCEEDED';
                const isDispatchedSourceReplaced = dispatched && isSourceReplacedError(error);
                const isDispatchedRangeLimitExceeded =
                    dispatched && error instanceof PdfRasterHostError && error.code === 'RANGE_LIMIT_EXCEEDED';
                const isRendererCrashed = rendererCrashed || (error instanceof PdfRasterHostError && error.code === 'RENDERER_CRASHED');
                const willCloseHost =
                    dispatched &&
                    (combinedController.signal.aborted ||
                        revoked ||
                        hadStreamError ||
                        isDispatchedDeadline ||
                        isDispatchedSourceReplaced ||
                        isDispatchedRangeLimitExceeded);
                if (pageStream !== null) {
                    if (willCloseHost) {
                        // Start aborting the tile writer without blocking deadline/cancel
                        // renderer teardown if an OS file write is stalled.
                        void beginAbortActivePageStream(pageStream);
                    } else if (isRendererCrashed) {
                        // Bound cleanup wait on crash so normal crashes delete the partial
                        // file before returning while a stalled OS write cannot wedge teardown.
                        const crashCleanup = beginAbortActivePageStream(pageStream);
                        await Promise.race([crashCleanup, processOps.delay(Math.min(500, options.graceExitMs ?? 500))]);
                    } else {
                        await abortActivePageStream(pageStream);
                    }
                }
                if (streamFinalized && targetPath !== null) {
                    await rm(targetPath, {force: true}).catch(() => undefined);
                }
                if (willCloseHost) {
                    options.signal?.removeEventListener('abort', handleJobAbort);
                    let closeError: unknown;
                    try {
                        await performClose({
                            keepStagedOutputs:
                                (isDispatchedRangeLimitExceeded || hadStreamError) && !combinedController.signal.aborted && !revoked,
                            reason: isDispatchedRangeLimitExceeded ? 'range-limit-exceeded' : getErrorMessage(error),
                            canceled: !isDispatchedSourceReplaced && !isDispatchedRangeLimitExceeded && !hadStreamError,
                        });
                    } catch (teardownError) {
                        closeError = teardownError;
                        if (terminationProven === false) {
                            retainSlotOnUnprovenExit = true;
                            const lateExitProof = getLateExitProof();
                            if (pageRequiresExclusiveFlight && releasePageFlight !== null) {
                                flightGate.markExclusiveHoldUnproven(
                                    teardownError instanceof Error ? teardownError : getErrorMessage(teardownError),
                                    lateExitProof,
                                );
                            } else if (releasePageFlight !== null && lateExitProof !== undefined) {
                                const heldSharedRelease = releasePageFlight;
                                void lateExitProof
                                    .then((exited) => {
                                        if (exited === true) {
                                            heldSharedRelease();
                                        }
                                    })
                                    .catch(() => undefined);
                            }
                        }
                    }
                    if (closeError !== undefined) {
                        throw closeError;
                    }
                }
                throw error;
            } finally {
                if (onStreamAbort !== null) {
                    combinedController.signal.removeEventListener('abort', onStreamAbort);
                    onStreamAbort = null;
                }
                if (workingSetSampler !== null) {
                    clearInterval(workingSetSampler);
                    workingSetSampler = null;
                }
                options.signal?.removeEventListener('abort', onJobSignal);
                request.signal?.removeEventListener('abort', onPageSignal);
                if (!retainSlotOnUnprovenExit) {
                    if (releasePageFlight !== null) {
                        const releaseFlight = releasePageFlight;
                        releasePageFlight = null;
                        releaseFlight();
                    }
                    activePageBusy = false;
                }
            }
        };

        options.signal?.throwIfAborted();
        options.signal?.addEventListener('abort', handleJobAbort, {once: true});

        return {
            jobId,
            revisionId,
            numPages,
            rendererPid,
            rendererStartTime,
            engineIdentity: rendererEngineIdentity,
            stagedDir: stagedDir!,
            sourceWitness: rangeReader.sourceWitness,
            get isClosed() {
                return revoked || closePromise !== null;
            },
            probePage,
            renderPage,
            getMetrics: (): IPdfRasterJobMetrics => {
                const stats = rangeReader?.getStats() ?? {rangeRequests: 0, aggregateReadBytes: 0, uniqueReadBytes: 0};
                return {
                    jobId,
                    rendererPid,
                    rendererStartTime,
                    engineIdentity: rendererEngineIdentity,
                    rangeRequests: stats.rangeRequests,
                    aggregateReadBytes: stats.aggregateReadBytes,
                    uniqueReadBytes: stats.uniqueReadBytes,
                    pagesRendered,
                    peakScratchReservedBytes,
                    peakRendererWorkingSetKb,
                    rendererWorkingSetSamples,
                    openDurationMs,
                    closeDurationMs,
                    terminationProven,
                };
            },
            close: async (closeOpts = {}) => {
                options.signal?.removeEventListener('abort', handleJobAbort);
                const hadPriorClose = closePromise !== null;
                const result = await performClose({
                    ...(closeOpts.keepStagedOutputs === undefined ? {} : {keepStagedOutputs: closeOpts.keepStagedOutputs}),
                    ...(closeOpts.reason === undefined ? {} : {reason: closeOpts.reason}),
                });
                if (
                    hadPriorClose &&
                    closeOpts.keepStagedOutputs === false &&
                    result.terminationProven &&
                    !result.scratchRemoved &&
                    jobDir !== null
                ) {
                    const scratchRemoved = await removeJobScratch();
                    return {
                        ...result,
                        scratchRemoved,
                    };
                }
                return result;
            },
            cleanupStagedOutputs: async () => {
                if (terminationProven !== true) {
                    throw new PdfRasterHostError(
                        'close',
                        terminationProven === false ? 'TERMINATION_UNPROVEN' : 'INVALID_STATE',
                        terminationProven === false
                            ? 'Cannot clean up staged outputs because hidden PDF raster renderer termination was not proven'
                            : 'Cannot clean up staged outputs before hidden PDF raster renderer exit is proven',
                    );
                }
                await removeJobScratch();
            },
        };
    } catch (error) {
        options.signal?.removeEventListener('abort', handleJobAbort);
        let closeError: unknown;
        try {
            await performClose({
                keepStagedOutputs: false,
                reason: getErrorMessage(error),
                canceled: Boolean(options.signal?.aborted),
            });
        } catch (teardownError) {
            closeError = teardownError;
        }
        // If termination itself was unproven (K1), that takes precedence so callers never fall back or delete scratch.
        if (closeError !== undefined) {
            throw closeError;
        }
        throw error;
    }
}

export interface IRasterizePdfPagesOptions extends IOpenPdfRasterJobOptions {
    pages: ReadonlyArray<IPdfRasterPageRequest>;
}

/**
 * Convenience pilot entry point: opens one isolated hidden-renderer job, renders
 * each requested page sequentially into verified P5/P6 staged files, proves
 * renderer OS exit before releasing leases, and returns the staged results.
 */
function deriveBatchOpenComplexity(options: IRasterizePdfPagesOptions): IPdfRasterPageComplexity | undefined {
    const presetConfig = options.limitPreset === undefined ? undefined : PDF_RASTER_LIMIT_PRESETS[options.limitPreset];
    const limits = resolvePdfRasterOpenLimits(
        presetConfig === undefined
            ? options.limits
            : {
                  maxPixels: presetConfig.maxPixels,
                  maxDimensionPx: presetConfig.maxDimensionPx,
                  ...options.limits,
              },
        options.memoryAllowanceBytes,
    );
    let maxComplexity: IPdfRasterPageComplexity | undefined = options.complexity;
    let maxBytes =
        options.complexity === undefined ? -1 : estimatePdfRasterPageResources(limits, options.complexity).estimatedResidentBytes;
    for (const page of options.pages) {
        const rotation = normalizePdfPageRotation(page.rotation);
        const dims = page.region
            ? {widthPx: page.region.width, heightPx: page.region.height}
            : resolvePdfRasterDimensions(
                  {
                      widthPoints: page.box.widthPoints,
                      heightPoints: page.box.heightPoints,
                      rotation,
                      userUnit: page.userUnit,
                  },
                  page.dpi,
              );
        const pixels = dims.widthPx * dims.heightPx;
        const candidate = resolveEffectivePageComplexity(pixels, page.complexity);
        const estimated = estimatePdfRasterPageResources(limits, candidate).estimatedResidentBytes;
        if (estimated > maxBytes) {
            maxBytes = estimated;
            maxComplexity = candidate;
        }
    }
    return maxComplexity;
}

export async function rasterizePdfPagesWithHost(options: IRasterizePdfPagesOptions): Promise<{
    pages: IPdfRasterPageResult[];
    metrics: IPdfRasterJobMetrics;
    closeResult: IPdfRasterCloseResult;
    cleanupStagedOutputs: () => Promise<void>;
}> {
    // Use batch maximum solely to size standalone lease admission; each page in
    // renderPage resolves its own per-page complexity independently (D21).
    const derivedComplexity = options.brokerRun === undefined ? deriveBatchOpenComplexity(options) : options.complexity;
    const job = await openPdfRasterJob({
        ...options,
        ...(derivedComplexity === undefined ? {} : {complexity: derivedComplexity}),
    });
    const results: IPdfRasterPageResult[] = [];
    let retainedCallerPagesBytes = 0;
    try {
        for (const pageRequest of options.pages) {
            const rendered = await job.renderPage({
                ...pageRequest,
                retainedCallerPagesBytes: (pageRequest.retainedCallerPagesBytes ?? 0) + retainedCallerPagesBytes,
            });
            results.push(rendered);
            retainedCallerPagesBytes += rendered.bytes;
        }
        const closeResult = await job.close({keepStagedOutputs: true, reason: 'Batch completed'});
        return {
            pages: results,
            metrics: job.getMetrics(),
            closeResult,
            cleanupStagedOutputs: job.cleanupStagedOutputs,
        };
    } catch (error) {
        let closeError: unknown;
        try {
            await job.close({
                keepStagedOutputs: false,
                reason: getErrorMessage(error),
            });
        } catch (teardownError) {
            closeError = teardownError;
        }
        if (closeError !== undefined) {
            throw closeError;
        }
        throw error;
    }
}
