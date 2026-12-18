import { isAbortError } from '@contracts/isAbortError';
import type { TPageNumber } from '@contracts/pageNumbers';

import type { IPdfDocument, IPdfPage, IPdfRenderTask, IPdfDocumentPageLease, TPdfDocumentPageLeaseRetention } from '@app/types/pdfDocument';
import {
    runCoordinatedPdfPageRender,
    type TPdfPageOperationSettlementCapture,
} from '@app/modules/pdf-viewer/engine/pdf-page-render-coordinator/coordinatedPdfPageRender';
import type { TPdfRenderContinuationPriority } from '@app/modules/pdf-viewer/engine/pdf-render-continuation-scheduler/pdfRenderContinuationScheduler';
import {
    createPdfRenderSupervisor,
    type IPdfRenderSupervisor,
} from '@app/modules/pdf-viewer/engine/pdf-render-supervisor/pdfRenderSupervisor';
import type { IWorkspaceSurfaceBudgetController, IWorkspaceSurfaceLease } from '@app/modules/document-viewer/public/memoryBudget';
import { RGBA_BYTES_PER_PIXEL, workspaceSurfaceBudgetController } from '@app/modules/document-viewer/public/memoryBudget';
import { PDF_LARGE_CONTENT_RENDER_TIMEOUT_MS, resolvePdfPageRenderTimeoutMs } from '@app/constants/timeouts';
import { getErrorMessage } from '@app/utils/error';
import { logPdfRenderTrace } from '@app/utils/pdfRenderTrace';
import type { IPageRenderStallPayload } from '@app/modules/pdf-viewer/engine/pdf-page-render-timeout/pdfPageRenderTimeoutTypes';

export type TPdfRasterLane =
    | 'navigation-target'
    | 'viewport-visible'
    | 'viewport-detail'
    | 'viewport-nearby'
    | 'thumbnail-current'
    | 'thumbnail-visible'
    | 'prefetch';

export interface IPdfRasterDocumentFence {
    readonly loadToken: number;
    readonly documentVersion: number;
    readonly documentRevision: string | null;
}

export interface IPdfRasterDemand {
    readonly pageNumber: TPageNumber;
    readonly renderKey: string;
    readonly lane: TPdfRasterLane;
    readonly ordinal: number;
    readonly estimatedPixels: number;
    readonly retention: TPdfDocumentPageLeaseRetention;
    readonly documentFence: IPdfRasterDocumentFence;
    readonly consumerGeneration: number;
}

export interface IPdfRasterDemandPolicy<TInput> {
    expand(input: TInput): readonly IPdfRasterDemand[];
    compareWithinLane(left: IPdfRasterDemand, right: IPdfRasterDemand): number;
}

export interface IPdfRasterPrepareContext {
    /**
     * Bounded pixel budget granted when live committed surfaces and overlap
     * leave less headroom than the full requested raster. Undefined when the
     * full requested raster fits or bounded fallback is disabled.
     */
    readonly maxGrantedPixels?: number | undefined;
    /** Total replacement byte grant (base + appearance copies) when bounded fallback is active. */
    readonly replacementGrantBytes?: number | undefined;
    /** Reads the latest replacement byte grant after any post-annotation reclaim. */
    readonly readReplacementGrantBytes?: (() => number) | undefined;
    /** Workspace surface headroom available before this replacement started. */
    readonly availableBytesBeforeRender?: number | undefined;
    /** True when the scheduler granted fewer pixels than requested due to workspace overlap. */
    readonly budgetDowngraded?: boolean | undefined;
}

export interface IPdfRasterRenderTarget<TPrepared> {
    readonly id: string;
    readonly acceptsBoundedGrant?: boolean | undefined;
    prepare(
        demand: IPdfRasterDemand,
        page: IPdfPage,
        signal: AbortSignal,
        captureSettlement: TPdfPageOperationSettlementCapture,
        reserveAdditionalBytes: (bytes: number) => void,
        prepareContext?: IPdfRasterPrepareContext,
    ): Promise<TPrepared | null>;
    /** Relayout of a committed canvas needs no coordinated page paint. */
    reusesRaster?(prepared: TPrepared): boolean;
    start(prepared: TPrepared, page: IPdfPage): IPdfRenderTask;
    commit(prepared: TPrepared, demand: IPdfRasterDemand, commitRaster: () => boolean): boolean | Promise<boolean>;
    additionalResourceBytes?(prepared: TPrepared): number;
    grantedPixels?(prepared: TPrepared): number;
    discard(prepared: TPrepared): void;
    onRenderStall?: ((payload: IPageRenderStallPayload) => void) | undefined;
    /** A still-current demand ended without a raster: its render failed or the target declined it. */
    onRenderUncommitted?: ((outcome: TPdfRasterOutcome) => void) | undefined;
    release(pageNumber: TPageNumber, reason: string, renderKey: string): void;
    /** Independent regions of one page can survive another region's commit. */
    regionRetention?(demand: IPdfRasterDemand): 'visible' | 'cached' | undefined;
    /** The target still shows this page, so its resident stays charged. */
    retains?(pageNumber: TPageNumber): boolean;
}

export type TPdfRasterOutcome =
    | {
          readonly status: 'committed';
          readonly demand: IPdfRasterDemand;
      }
    | {
          readonly status: 'cancelled' | 'discarded';
          readonly demand: IPdfRasterDemand;
      }
    | {
          readonly status: 'failed';
          readonly demand: IPdfRasterDemand;
          readonly error: unknown;
      };

export interface IPdfRasterInvalidation {
    readonly reason: string;
    readonly documentFence?: IPdfRasterDocumentFence | undefined;
    readonly pages?: readonly number[] | undefined;
    readonly sourceId?: string | undefined;
}

export interface IPdfRasterSchedulerSnapshot {
    readonly accepting: boolean;
    readonly queueDepth: number;
    readonly queuedByLane: Readonly<Record<TPdfRasterLane, number>>;
    readonly inFlightByLane: Readonly<Record<TPdfRasterLane, number>>;
    readonly inFlightPages: ReadonlyArray<{
        readonly lane: TPdfRasterLane;
        readonly pageNumber: TPageNumber;
        readonly sourceId: string;
        readonly targetId: string;
    }>;
    readonly residentPages: ReadonlyArray<{
        readonly lane: TPdfRasterLane;
        readonly pageNumber: TPageNumber;
        readonly sourceId: string;
        readonly targetId: string;
    }>;
    readonly reservedPixels: number;
}

export interface IPdfPageRasterScheduler {
    readonly surfaceBudget?: IWorkspaceSurfaceBudgetController;
    readonly documentFence: IPdfRasterDocumentFence;
    setDemand<TInput, TPrepared>(request: {
        sourceId: string;
        input: TInput;
        policy: IPdfRasterDemandPolicy<TInput>;
        target: IPdfRasterRenderTarget<TPrepared>;
    }): void;
    request<TPrepared>(request: {
        sourceId: string;
        demand: IPdfRasterDemand;
        target: IPdfRasterRenderTarget<TPrepared>;
    }): Promise<TPdfRasterOutcome>;
    invalidate(scope: IPdfRasterInvalidation): void;
    cancelSource(sourceId: string, options?: { demoteResidents?: boolean }): Promise<void>;
    releaseSource(sourceId: string): Promise<void>;
    availableSurfaceBytes?(): number;
    subscribeHeadroomChange?(listener: () => void): () => void;
    snapshot(): IPdfRasterSchedulerSnapshot;
    dispose(): Promise<void>;
}

interface ICreatePdfPageRasterSchedulerOptions {
    documentFence: IPdfRasterDocumentFence;
    leasePage: (
        pageNumber: TPageNumber,
        retention?: TPdfDocumentPageLeaseRetention,
        signal?: AbortSignal,
    ) => Promise<IPdfDocumentPageLease>;
    maxConcurrency?: number | undefined;
    renderSupervisor?: IPdfRenderSupervisor | undefined;
    surfaceBudget?: IWorkspaceSurfaceBudgetController | undefined;
}

interface IRasterWork<TPrepared = unknown> {
    controller: AbortController;
    coordinatedOperationSettlements: Set<Promise<void>>;
    demand: IPdfRasterDemand;
    execution: Promise<void> | null;
    key: string;
    oneShot: boolean;
    pageLease: IPdfDocumentPageLease | null;
    policyCompare: (left: IPdfRasterDemand, right: IPdfRasterDemand) => number;
    prepared: TPrepared | null;
    reservation: IWorkspaceSurfaceLease | null;
    resolve: ((outcome: TPdfRasterOutcome) => void) | null;
    targetReleased: boolean;
    sequence: number;
    sourceId: string;
    stage: 'queued' | 'leased' | 'preparing' | 'rendering' | 'committing';
    target: IPdfRasterRenderTarget<TPrepared>;
}

interface IResidentRaster {
    demand: IPdfRasterDemand;
    key: string;
    reservation: IWorkspaceSurfaceLease;
    sourceId: string;
    target: IPdfRasterRenderTarget<unknown>;
}

const LANE_ORDER: Record<TPdfRasterLane, number> = {
    'navigation-target': 600,
    'viewport-visible': 500,
    'viewport-detail': 610,
    'viewport-nearby': 300,
    'thumbnail-current': 200,
    'thumbnail-visible': 200,
    prefetch: 100,
};
const LANE_CONTINUATION_PRIORITY: Record<TPdfRasterLane, TPdfRenderContinuationPriority> = {
    'navigation-target': 'navigation-target',
    'viewport-visible': 'visible',
    'viewport-detail': 'visible',
    'viewport-nearby': 'nearby',
    'thumbnail-current': 'thumbnail',
    'thumbnail-visible': 'thumbnail',
    prefetch: 'prefetch',
};
const MAX_COMMITTING_OVERLAP = 1;
const MIN_BOUNDED_FALLBACK_BYTES = 4 * 1024 * 1024;
let nextSchedulerScopeId = 0;

function resolveBoundedRequiredBytes(requestedBytes: number, availableBytes: number, effectiveMaxBytes: number) {
    if (availableBytes >= requestedBytes) {
        return null;
    }
    const floorBytes = Math.min(
        requestedBytes,
        Math.max(RGBA_BYTES_PER_PIXEL, Math.min(MIN_BOUNDED_FALLBACK_BYTES, Math.floor(effectiveMaxBytes / 4))),
    );
    return Math.min(requestedBytes, Math.max(availableBytes, floorBytes));
}

function createLaneCounts() {
    return {
        'navigation-target': 0,
        'viewport-visible': 0,
        'viewport-detail': 0,
        'viewport-nearby': 0,
        'thumbnail-current': 0,
        'thumbnail-visible': 0,
        prefetch: 0,
    } satisfies Record<TPdfRasterLane, number>;
}

function isSameDocumentFence(left: IPdfRasterDocumentFence, right: IPdfRasterDocumentFence) {
    return (
        left.loadToken === right.loadToken &&
        left.documentVersion === right.documentVersion &&
        left.documentRevision === right.documentRevision
    );
}

function createWorkKey(targetId: string, demand: IPdfRasterDemand) {
    return `${targetId}\0${String(demand.pageNumber)}\0${demand.renderKey}`;
}

function createDemandIdentity(sourceId: string, targetId: string, pageNumber: TPageNumber) {
    return `${sourceId}\0${targetId}\0${String(pageNumber)}`;
}

export function createPdfPageRasterScheduler(options: ICreatePdfPageRasterSchedulerOptions): IPdfPageRasterScheduler {
    const maxConcurrency = Math.max(1, Math.trunc(options.maxConcurrency ?? 2));
    const renderSupervisor = options.renderSupervisor ?? createPdfRenderSupervisor();
    const surfaceBudget = options.surfaceBudget ?? workspaceSurfaceBudgetController;
    const surfaceScopeId = `pdf-raster-scheduler:${++nextSchedulerScopeId}`;
    const queued = new Map<string, IRasterWork>();
    const inFlight = new Map<string, IRasterWork>();
    const residents = new Map<string, IResidentRaster>();
    const demandKeysBySource = new Map<string, Set<string>>();
    const currentDemandByIdentity = new Map<string, IPdfRasterDemand>();
    let accepting = true;
    let committingCount = 0;
    let disposal: Promise<void> | null = null;
    let nextSequence = 0;
    let pumpScheduled = false;

    function getIndexedWork(key: string) {
        return queued.get(key) ?? inFlight.get(key);
    }

    function isDemandCurrent(work: IRasterWork) {
        if (!accepting || work.controller.signal.aborted || !isSameDocumentFence(work.demand.documentFence, options.documentFence)) {
            return false;
        }
        if (work.oneShot) {
            return true;
        }
        const identity = createDemandIdentity(work.sourceId, work.target.id, work.demand.pageNumber);
        const current = currentDemandByIdentity.get(identity);
        return (
            current?.renderKey === work.demand.renderKey &&
            current.consumerGeneration === work.demand.consumerGeneration &&
            demandKeysBySource.get(work.sourceId)?.has(work.key) === true
        );
    }

    function releaseReservation(work: IRasterWork) {
        work.reservation?.release();
        work.reservation = null;
    }

    function captureWorkSettlement(work: IRasterWork, settlement: Promise<void>) {
        work.coordinatedOperationSettlements.add(settlement);
        void settlement.then(() => work.coordinatedOperationSettlements.delete(settlement));
    }

    function isPageVisiblyDemanded(work: IRasterWork) {
        const lane = (
            currentDemandByIdentity.get(createDemandIdentity(work.sourceId, work.target.id, work.demand.pageNumber)) ??
            residents.get(work.key)?.demand
        )?.lane;
        if (work.target.regionRetention) {
            return lane !== 'prefetch' && work.target.regionRetention(work.demand) === 'visible';
        }
        return lane === 'navigation-target' || lane === 'viewport-visible';
    }

    function hasCommittedResidentForPage(targetId: string, pageNumber: TPageNumber) {
        const prefix = `${targetId}\0${String(pageNumber)}\0`;
        for (const key of residents.keys()) {
            if (key.startsWith(prefix)) {
                return true;
            }
        }
        return false;
    }

    function releaseTarget(work: IRasterWork, reason: string) {
        if (work.targetReleased) {
            return;
        }
        work.targetReleased = true;
        // A committed raster for this page (any render key) stays its visual
        // until replaced; only the resident's own release may clear the page.
        if (hasCommittedResidentForPage(work.target.id, work.demand.pageNumber)) {
            return;
        }
        work.target.release(work.demand.pageNumber, reason, work.demand.renderKey);
    }

    function discardPrepared(work: IRasterWork) {
        if (work.prepared === null) {
            return;
        }
        work.target.discard(work.prepared);
        work.prepared = null;
    }

    function settleWork(work: IRasterWork, outcome: TPdfRasterOutcome | 'committed' | 'cancelled' | 'discarded') {
        work.resolve?.(
            typeof outcome === 'string'
                ? {
                      status: outcome,
                      demand: work.demand,
                  }
                : outcome,
        );
        work.resolve = null;
    }

    const settledTraceWorks = new WeakSet<IRasterWork>();

    function traceJobSuperseded(work: IRasterWork, reason: string) {
        if (settledTraceWorks.has(work)) {
            return;
        }
        settledTraceWorks.add(work);
        logPdfRenderTrace('pdf-raster-job-superseded', () => ({
            loadToken: work.demand.documentFence.loadToken,
            version: work.demand.documentFence.documentVersion,
            revision: work.demand.documentFence.documentRevision,
            pageNumber: work.demand.pageNumber,
            lane: work.demand.lane,
            renderKey: work.demand.renderKey,
            sequence: work.sequence,
            targetId: work.target.id,
            stage: work.stage,
            reason,
        }));
    }

    function cancelWork(work: IRasterWork, reason: string) {
        traceJobSuperseded(work, reason);
        work.controller.abort();
        queued.delete(work.key);
        settleWork(work, 'cancelled');
        if (work.stage !== 'rendering' && work.stage !== 'committing') {
            releaseReservation(work);
            if (work.prepared !== null) {
                discardPrepared(work);
            }
            releaseTarget(work, reason);
        }
    }

    function releaseResident(resident: IResidentRaster, reason: string) {
        if (residents.get(resident.key) === resident) {
            residents.delete(resident.key);
        }
        resident.reservation.release();
        resident.target.release(resident.demand.pageNumber, reason, resident.demand.renderKey);
    }

    function compareWork(left: IRasterWork, right: IRasterWork) {
        return (
            LANE_ORDER[right.demand.lane] - LANE_ORDER[left.demand.lane] ||
            (left.demand.lane === right.demand.lane ? left.policyCompare(left.demand, right.demand) : 0) ||
            left.demand.ordinal - right.demand.ordinal ||
            left.sequence - right.sequence
        );
    }

    // Only the minimum is needed, and the queue can change between dequeues
    // within one pump, so this scans live entries instead of snapshotting and
    // sorting the whole queue. `compareWork` remains the only ordering source.
    function takeNextWork() {
        let next: IRasterWork | null = null;
        for (const work of queued.values()) {
            if (inFlight.has(work.key)) {
                continue;
            }
            if (next === null || compareWork(work, next) < 0) {
                next = work;
            }
        }
        if (next) {
            queued.delete(next.key);
        }
        return next;
    }

    function schedulePump() {
        if (pumpScheduled || !accepting) {
            return;
        }
        pumpScheduled = true;
        queueMicrotask(() => {
            pumpScheduled = false;
            pump();
        });
    }

    // An attempt that ends without a raster settles. A failed render becomes
    // the target's failure state and a declined one is dropped; either way the
    // next demand change asks again. Nothing here retries on a timer.
    function settleUncommitted(work: IRasterWork, outcome: TPdfRasterOutcome) {
        const current = isDemandCurrent(work);
        // A settled attempt is never reused: renewed demand queues a fresh one.
        work.controller.abort();
        settleWork(work, outcome);
        if (!current) {
            return;
        }
        try {
            work.target.onRenderUncommitted?.(outcome);
        } catch (error) {
            logPdfRenderTrace('pdf-raster-render-failed-callback-failed', {
                error: getErrorMessage(error),
                demand: work.demand,
            });
        }
    }

    function reclaimSpeculativeInFlightWork(excludeWork: IRasterWork, requiredLaneOrder: number, bytesNeeded: number) {
        if (bytesNeeded <= 0) {
            return;
        }
        const candidates = [...inFlight.values()]
            .filter(
                (other) =>
                    other !== excludeWork &&
                    !other.controller.signal.aborted &&
                    LANE_ORDER[other.demand.lane] < requiredLaneOrder &&
                    other.reservation !== null,
            )
            .sort((left, right) => LANE_ORDER[left.demand.lane] - LANE_ORDER[right.demand.lane] || right.sequence - left.sequence);
        let reclaimed = 0;
        for (const candidate of candidates) {
            if (reclaimed >= bytesNeeded) {
                break;
            }
            const candidateBytes = candidate.reservation?.bytes ?? 0;
            cancelWork(candidate, 'surface-budget-reclaim');
            reclaimed += candidateBytes;
        }
    }

    async function executeWork(work: IRasterWork) {
        const startedAtMs = typeof performance === 'undefined' ? Date.now() : performance.now();
        let committed = false;
        let requeue = false;
        let reusedRaster = false;
        const commitRaster = () => {
            if (committed) {
                return true;
            }
            if (!isDemandCurrent(work) || !work.reservation) {
                traceJobSuperseded(work, 'commit-stale');
                return false;
            }
            const reservation = work.reservation;
            work.prepared = null;
            work.reservation = null;
            const resident: IResidentRaster = {
                demand: work.demand,
                key: work.key,
                reservation,
                sourceId: work.sourceId,
                target: work.target,
            };
            const pagePrefix = `${work.target.id}\0${String(work.demand.pageNumber)}\0`;
            for (const [key, previous] of [...residents]) {
                if (key.startsWith(pagePrefix) && !previous.target.regionRetention?.(previous.demand)) {
                    releaseResident(previous, 'raster-replaced');
                }
            }
            residents.set(work.key, resident);
            surfaceBudget.enforceBudget();
            committed = true;
            settledTraceWorks.add(work);
            logPdfRenderTrace('pdf-raster-job-committed', () => ({
                loadToken: work.demand.documentFence.loadToken,
                version: work.demand.documentFence.documentVersion,
                revision: work.demand.documentFence.documentRevision,
                pageNumber: work.demand.pageNumber,
                lane: work.demand.lane,
                renderKey: work.demand.renderKey,
                sequence: work.sequence,
                targetId: work.target.id,
                reusedRaster,
                elapsedMs: (typeof performance === 'undefined' ? Date.now() : performance.now()) - startedAtMs,
            }));
            settleWork(work, 'committed');
            return true;
        };
        try {
            if (!isDemandCurrent(work)) {
                traceJobSuperseded(work, 'pre-lease-stale');
                settleWork(work, 'cancelled');
                return;
            }
            work.stage = 'leased';
            const pageLease = await options.leasePage(work.demand.pageNumber, work.demand.retention, work.controller.signal);
            work.pageLease = pageLease;
            if (!isDemandCurrent(work)) {
                traceJobSuperseded(work, 'post-lease-stale');
                settleWork(work, 'cancelled');
                return;
            }
            const category = work.demand.lane.startsWith('thumbnail') ? 'pdf-thumbnail-canvas' : 'pdf-page-canvas';
            const isRequired = work.demand.lane === 'navigation-target' || work.demand.lane === 'viewport-visible';
            const requestedBytes = Math.max(1, Math.ceil(work.demand.estimatedPixels)) * RGBA_BYTES_PER_PIXEL;
            let reservedBaseBytes = requestedBytes;
            let maxGrantedPixels: number | undefined;
            let availableBytesBeforeRender: number | undefined;
            let replacementGrantBytes: number | null = null;
            if (isRequired) {
                let snapshot = surfaceBudget.getSnapshot();
                let nonReclaimableBytes = Math.max(0, snapshot.reservedBytes - (snapshot.reclaimableBytes ?? 0));
                let availableBytes = Math.max(0, snapshot.effectiveMaxBytes - nonReclaimableBytes);
                if (nonReclaimableBytes + requestedBytes > snapshot.effectiveMaxBytes) {
                    // Reclaim speculative/background work before deciding whether a required
                    // visible or navigation raster needs a bounded fallback grant, while
                    // keeping live committed pixels intact until replacement commits.
                    reclaimSpeculativeInFlightWork(
                        work,
                        LANE_ORDER['viewport-visible'],
                        nonReclaimableBytes + requestedBytes - snapshot.effectiveMaxBytes,
                    );
                    surfaceBudget.enforceBudget();
                    snapshot = surfaceBudget.getSnapshot();
                    nonReclaimableBytes = Math.max(0, snapshot.reservedBytes - (snapshot.reclaimableBytes ?? 0));
                    availableBytes = Math.max(0, snapshot.effectiveMaxBytes - nonReclaimableBytes);
                    if (work.target.acceptsBoundedGrant === true && availableBytes < requestedBytes) {
                        const boundedBytes = resolveBoundedRequiredBytes(requestedBytes, availableBytes, snapshot.effectiveMaxBytes);
                        if (boundedBytes !== null && boundedBytes < requestedBytes) {
                            reservedBaseBytes = boundedBytes;
                            maxGrantedPixels = Math.max(1, Math.floor(boundedBytes / RGBA_BYTES_PER_PIXEL));
                        }
                    }
                }
                availableBytesBeforeRender = availableBytes;
                if (work.target.acceptsBoundedGrant === true) {
                    // Track the total replacement headroom (base + appearance copies)
                    // even when the base fits initially so post-annotation appearance
                    // copies shrink the base canvas instead of exceeding the workspace cap.
                    replacementGrantBytes = Math.max(reservedBaseBytes, availableBytes);
                }
            }
            const reservationRequest: Parameters<typeof surfaceBudget.reserve>[0] = {
                scopeId: surfaceScopeId,
                category,
                bytes: reservedBaseBytes,
                priority: LANE_ORDER[work.demand.lane],
                // A raster on screen stays charged until replaced.
                canEvict: () => residents.has(work.key) && !isPageVisiblyDemanded(work),
                evict: () => {
                    const resident = residents.get(work.key);
                    if (resident) {
                        releaseResident(resident, 'surface-budget-eviction');
                    }
                },
            };
            work.reservation = isRequired ? surfaceBudget.reserve(reservationRequest) : surfaceBudget.tryReserve(reservationRequest);
            // A speculative raster that does not fit waits until it is needed.
            if (!work.reservation) {
                settleUncommitted(work, { status: 'discarded', demand: work.demand });
                return;
            }
            work.stage = 'preparing';
            const reserveAdditionalBytes = (bytes: number) => {
                if (!isDemandCurrent(work)) {
                    throw new DOMException('The raster resource demand changed', 'AbortError');
                }
                const additional = Math.max(0, Math.ceil(bytes));
                const desiredTotalBytes = reservedBaseBytes + additional;
                let nextTotalBytes = desiredTotalBytes;
                if (replacementGrantBytes !== null) {
                    const computeLiveAvailableBytes = () => {
                        const currentSnapshot = surfaceBudget.getSnapshot();
                        const otherNonReclaimableBytes = Math.max(
                            0,
                            currentSnapshot.reservedBytes - (currentSnapshot.reclaimableBytes ?? 0) - (work.reservation?.bytes ?? 0),
                        );
                        return Math.max(0, currentSnapshot.effectiveMaxBytes - otherNonReclaimableBytes);
                    };
                    let liveAvailableBytes = computeLiveAvailableBytes();
                    if (desiredTotalBytes > liveAvailableBytes) {
                        reclaimSpeculativeInFlightWork(work, LANE_ORDER['viewport-visible'], desiredTotalBytes - liveAvailableBytes);
                        surfaceBudget.enforceBudget();
                        liveAvailableBytes = computeLiveAvailableBytes();
                    }
                    replacementGrantBytes = liveAvailableBytes;
                    if (desiredTotalBytes > replacementGrantBytes) {
                        // On a bounded replacement, the base canvas shrinks to absorb
                        // appearance bytes inside live headroom; only when appearance
                        // bytes alone exceed live headroom does a mandatory floor
                        // overage get charged explicitly.
                        nextTotalBytes = Math.max(replacementGrantBytes, RGBA_BYTES_PER_PIXEL + additional);
                    }
                }
                if (!work.reservation?.resize(nextTotalBytes)) {
                    throw new RangeError(`PDF appearance resources exceed the workspace budget for page ${String(work.demand.pageNumber)}`);
                }
            };
            const prepareContext: IPdfRasterPrepareContext | undefined =
                replacementGrantBytes === null
                    ? undefined
                    : {
                          ...(maxGrantedPixels === undefined ? {} : { maxGrantedPixels, budgetDowngraded: true }),
                          replacementGrantBytes,
                          readReplacementGrantBytes: () => replacementGrantBytes!,
                          ...(availableBytesBeforeRender === undefined ? {} : { availableBytesBeforeRender }),
                      };
            work.prepared = await work.target.prepare(
                work.demand,
                pageLease.page,
                work.controller.signal,
                (settlement) => captureWorkSettlement(work, settlement),
                reserveAdditionalBytes,
                prepareContext,
            );
            if (!work.prepared) {
                releaseReservation(work);
                settleUncommitted(work, { status: 'discarded', demand: work.demand });
                return;
            }
            if (!isDemandCurrent(work)) {
                traceJobSuperseded(work, 'post-prepare-stale');
                discardPrepared(work);
                releaseReservation(work);
                settleWork(work, 'cancelled');
                return;
            }
            const actualGrantedPixels = work.target.grantedPixels?.(work.prepared);
            const actualBaseBytes =
                typeof actualGrantedPixels === 'number' && Number.isFinite(actualGrantedPixels) && actualGrantedPixels > 0
                    ? Math.max(1, Math.ceil(actualGrantedPixels)) * RGBA_BYTES_PER_PIXEL
                    : reservedBaseBytes;
            const additionalBytes = Math.max(0, Math.ceil(work.target.additionalResourceBytes?.(work.prepared) ?? 0));
            const reconciledTotalBytes = actualBaseBytes + additionalBytes;
            if (reconciledTotalBytes !== work.reservation.bytes) {
                if (!work.reservation.resize(reconciledTotalBytes) && additionalBytes > 0) {
                    throw new RangeError(`PDF appearance resources exceed the workspace budget for page ${String(work.demand.pageNumber)}`);
                }
                reservedBaseBytes = actualBaseBytes;
            }
            reusedRaster = work.target.reusesRaster?.(work.prepared) === true;
            if (!reusedRaster) {
                work.stage = 'rendering';
                await runCoordinatedPdfPageRender({
                    owner: work.target.id,
                    pageNumber: work.demand.pageNumber,
                    pdfPage: pageLease.page,
                    priority: LANE_ORDER[work.demand.lane],
                    continuation: {
                        key: `${surfaceScopeId}:${work.key}`,
                        priority: LANE_CONTINUATION_PRIORITY[work.demand.lane],
                    },
                    signal: work.controller.signal,
                    shouldStart: () => isDemandCurrent(work),
                    startRender: () => work.target.start(work.prepared, pageLease.page),
                    watchdog: {
                        key: `raster-canvas-render:${surfaceScopeId}:${String(work.sequence)}`,
                        metadata: {
                            lane: work.demand.lane,
                            renderKey: work.demand.renderKey,
                            sourceId: work.sourceId,
                            targetId: work.target.id,
                        },
                        onRenderStall: (payload) => work.target.onRenderStall?.(payload),
                        payload: {
                            pageNumber: work.demand.pageNumber,
                            stage: 'canvas-render',
                            timeoutMs: pageLease.page.largeContentSpan
                                ? PDF_LARGE_CONTENT_RENDER_TIMEOUT_MS
                                : resolvePdfPageRenderTimeoutMs(),
                        },
                        renderSupervisor,
                        shouldNotify: () =>
                            isDemandCurrent(work) && (work.demand.lane === 'navigation-target' || work.demand.lane === 'viewport-visible'),
                    },
                    captureSettlement: (settlement) => captureWorkSettlement(work, settlement),
                });
            }
            if (!isDemandCurrent(work)) {
                traceJobSuperseded(work, 'post-render-stale');
                discardPrepared(work);
                releaseReservation(work);
                settleWork(work, 'cancelled');
                return;
            }
            work.stage = 'committing';
            committingCount += 1;
            schedulePump();
            try {
                const accepted = await work.target.commit(work.prepared, work.demand, commitRaster);
                if (!committed && (!accepted || !commitRaster())) {
                    discardPrepared(work);
                    releaseReservation(work);
                    settleUncommitted(work, { status: 'discarded', demand: work.demand });
                }
            } finally {
                committingCount -= 1;
            }
        } catch (error) {
            discardPrepared(work);
            releaseReservation(work);
            const cancelled = isAbortError(error) || (error instanceof Error && error.name === 'RenderingCancelledException');
            if (!isDemandCurrent(work)) {
                traceJobSuperseded(work, cancelled ? 'cancelled-stale' : 'error-stale');
                settleWork(work, 'cancelled');
            } else if (cancelled) {
                // The shared page coordinator pre-empted this render for a
                // higher-priority owner; it runs again once that one settles.
                work.stage = 'queued';
                requeue = true;
            } else {
                settleUncommitted(work, { status: 'failed', demand: work.demand, error });
            }
        } finally {
            if (work.coordinatedOperationSettlements.size > 0) {
                await Promise.allSettled(work.coordinatedOperationSettlements);
            }
            work.pageLease?.release();
            work.pageLease = null;
            if (inFlight.get(work.key) === work) {
                inFlight.delete(work.key);
            }
            if (requeue && isDemandCurrent(work)) {
                queued.set(work.key, work);
            } else if (requeue) {
                traceJobSuperseded(work, 'requeue-stale');
                settleWork(work, 'cancelled');
            }
            if (!committed && queued.get(work.key) !== work) {
                releaseTarget(work, 'raster-not-committed');
            }
            schedulePump();
        }
    }

    function pump() {
        if (!accepting) {
            return;
        }
        while (inFlight.size < maxConcurrency + Math.min(MAX_COMMITTING_OVERLAP, committingCount)) {
            const work = takeNextWork();
            if (!work) {
                return;
            }
            if (!isDemandCurrent(work)) {
                traceJobSuperseded(work, 'pump-stale');
                settleWork(work, 'cancelled');
                continue;
            }
            inFlight.set(work.key, work);
            const execution = executeWork(work);
            work.execution = execution;
            void execution;
        }
    }

    function enqueue<TPrepared>(
        sourceId: string,
        demand: IPdfRasterDemand,
        target: IPdfRasterRenderTarget<TPrepared>,
        policyCompare: (left: IPdfRasterDemand, right: IPdfRasterDemand) => number,
        oneShot: boolean,
        resolve: ((outcome: TPdfRasterOutcome) => void) | null,
    ) {
        const key = createWorkKey(target.id, demand);
        const resident = residents.get(key);
        if (resident) {
            if (resident.demand.lane !== demand.lane) {
                resident.reservation.setPriority?.(LANE_ORDER[demand.lane]);
            }
            resident.demand = demand;
            resolve?.({
                status: 'committed',
                demand,
            });
            return key;
        }
        const existing = getIndexedWork(key);
        if (existing && !existing.controller.signal.aborted) {
            // Reuse live work; an aborted predecessor must settle before its queued successor starts.
            existing.demand = demand;
            if (resolve) {
                const previousResolve = existing.resolve;
                existing.resolve = (outcome) => {
                    previousResolve?.(outcome);
                    resolve(outcome);
                };
            }
            return key;
        }
        const work: IRasterWork<TPrepared> = {
            controller: new AbortController(),
            coordinatedOperationSettlements: new Set(),
            demand,
            execution: null,
            key,
            oneShot,
            pageLease: null,
            policyCompare,
            prepared: null,
            reservation: null,
            resolve,
            sequence: nextSequence++,
            sourceId,
            stage: 'queued',
            target,
            targetReleased: false,
        };
        queued.set(key, work);
        schedulePump();
        return key;
    }

    function setDemand<TInput, TPrepared>(request: {
        sourceId: string;
        input: TInput;
        policy: IPdfRasterDemandPolicy<TInput>;
        target: IPdfRasterRenderTarget<TPrepared>;
    }) {
        if (!accepting) {
            return;
        }
        const demands = request.policy
            .expand(request.input)
            .filter((demand) => isSameDocumentFence(demand.documentFence, options.documentFence));
        const nextKeys = new Set<string>();
        const previousKeys = demandKeysBySource.get(request.sourceId) ?? new Set<string>();
        for (const demand of demands) {
            const identity = createDemandIdentity(request.sourceId, request.target.id, demand.pageNumber);
            currentDemandByIdentity.set(identity, demand);
            nextKeys.add(enqueue(request.sourceId, demand, request.target, request.policy.compareWithinLane, false, null));
        }
        const demandedPages = new Set(demands.map((demand) => demand.pageNumber));
        demandKeysBySource.set(request.sourceId, nextKeys);
        for (const key of previousKeys) {
            if (nextKeys.has(key)) {
                continue;
            }
            const work = getIndexedWork(key);
            if (work?.sourceId === request.sourceId) {
                cancelWork(work, 'demand-replaced');
            }
            const resident = residents.get(key);
            if (resident?.sourceId !== request.sourceId) {
                continue;
            }
            // A demanded or retained page keeps its raster and charge.
            if (demandedPages.has(resident.demand.pageNumber) || resident.target.retains?.(resident.demand.pageNumber)) {
                nextKeys.add(key);
            } else {
                releaseResident(resident, 'demand-replaced');
            }
        }
        for (const [identity, demand] of currentDemandByIdentity) {
            if (
                identity.startsWith(`${request.sourceId}\0${request.target.id}\0`) &&
                !nextKeys.has(createWorkKey(request.target.id, demand))
            ) {
                currentDemandByIdentity.delete(identity);
            }
        }
        schedulePump();
    }

    function request<TPrepared>(requestOptions: { sourceId: string; demand: IPdfRasterDemand; target: IPdfRasterRenderTarget<TPrepared> }) {
        if (!accepting || !isSameDocumentFence(requestOptions.demand.documentFence, options.documentFence)) {
            return Promise.resolve({
                status: 'cancelled',
                demand: requestOptions.demand,
            } satisfies TPdfRasterOutcome);
        }
        return new Promise<TPdfRasterOutcome>((resolve) => {
            enqueue(
                requestOptions.sourceId,
                requestOptions.demand,
                requestOptions.target,
                (left, right) => left.ordinal - right.ordinal,
                true,
                resolve,
            );
        });
    }

    function invalidate(scope: IPdfRasterInvalidation) {
        if (scope.documentFence && !isSameDocumentFence(scope.documentFence, options.documentFence)) {
            return;
        }
        const pages = scope.pages ? new Set(scope.pages) : null;
        const matches = (sourceId: string, demand: IPdfRasterDemand) =>
            (scope.sourceId === undefined || sourceId === scope.sourceId) && (!pages || pages.has(demand.pageNumber));
        const invalidatesDocument = Boolean(scope.documentFence) && scope.sourceId === undefined && !pages;
        if (invalidatesDocument) {
            accepting = false;
        }
        for (const work of new Set([...queued.values(), ...inFlight.values()])) {
            if (matches(work.sourceId, work.demand)) {
                cancelWork(work, scope.reason);
            }
        }
        for (const resident of [...residents.values()]) {
            if (matches(resident.sourceId, resident.demand)) {
                releaseResident(resident, scope.reason);
            }
        }
        for (const [sourceId, keys] of demandKeysBySource) {
            if (scope.sourceId === undefined || sourceId === scope.sourceId) {
                for (const key of [...keys]) {
                    const work = getIndexedWork(key);
                    const resident = residents.get(key);
                    const demand = work?.demand ?? resident?.demand;
                    if (demand && (!pages || pages.has(demand.pageNumber))) {
                        keys.delete(key);
                    }
                }
            }
        }
    }

    // Cancels the source's pending work only. Its committed rasters stay on
    // screen until the next demand replaces or releases them. Callers pass
    // `demoteResidents: true` only when the source is becoming inactive so an
    // active view's visible pages stay protected across interrupted work.
    async function cancelSource(sourceId: string, cancelOptions?: { demoteResidents?: boolean }) {
        const cancelled = [...new Set([...queued.values(), ...inFlight.values()])].filter((work) => work.sourceId === sourceId);
        const workSettlements = cancelled.map((work) => work.execution).filter((execution) => execution !== null);
        for (const work of cancelled) {
            cancelWork(work, 'source-cancelled');
        }
        const keys = demandKeysBySource.get(sourceId);
        for (const key of [...(keys ?? [])]) {
            if (!residents.has(key)) {
                keys?.delete(key);
            }
        }
        if (cancelOptions?.demoteResidents === true) {
            // Demote retained residents from an inactive consumer so the shared
            // surface budget can evict them before active views' pages.
            for (const resident of residents.values()) {
                if (resident.sourceId === sourceId) {
                    resident.demand = {
                        ...resident.demand,
                        lane: 'prefetch',
                    };
                    resident.reservation.setPriority?.(LANE_ORDER.prefetch);
                }
            }
        } else {
            // Carry visible demand onto a still-displayed resident before
            // clearing currentDemandByIdentity, so interrupting a replacement
            // render after returning to a warm tab keeps its canvas protected.
            for (const resident of residents.values()) {
                if (resident.sourceId !== sourceId) {
                    continue;
                }
                const activeDemand = currentDemandByIdentity.get(
                    createDemandIdentity(resident.sourceId, resident.target.id, resident.demand.pageNumber),
                );
                if (
                    activeDemand &&
                    (activeDemand.lane === 'navigation-target' || activeDemand.lane === 'viewport-visible') &&
                    resident.demand.lane !== activeDemand.lane
                ) {
                    resident.demand = {
                        ...resident.demand,
                        lane: activeDemand.lane,
                    };
                    resident.reservation.setPriority?.(LANE_ORDER[activeDemand.lane]);
                }
            }
        }
        for (const identity of [...currentDemandByIdentity.keys()]) {
            if (identity.startsWith(`${sourceId}\0`)) {
                currentDemandByIdentity.delete(identity);
            }
        }
        await Promise.allSettled(workSettlements);
    }

    // Ends one consumer: its pending work and its committed rasters. Other
    // sources keep theirs, including rasters of the same pages.
    async function releaseSource(sourceId: string) {
        const cancellation = cancelSource(sourceId);
        invalidate({
            reason: 'source-released',
            sourceId,
        });
        demandKeysBySource.delete(sourceId);
        await cancellation;
    }

    function snapshot(): IPdfRasterSchedulerSnapshot {
        const queuedByLane = createLaneCounts();
        const inFlightByLane = createLaneCounts();
        let reservedPixels = 0;
        for (const work of queued.values()) {
            queuedByLane[work.demand.lane] += 1;
            reservedPixels += (work.reservation?.bytes ?? 0) / RGBA_BYTES_PER_PIXEL;
        }
        for (const work of inFlight.values()) {
            inFlightByLane[work.demand.lane] += 1;
            reservedPixels += (work.reservation?.bytes ?? 0) / RGBA_BYTES_PER_PIXEL;
        }
        for (const resident of residents.values()) {
            reservedPixels += resident.reservation.bytes / RGBA_BYTES_PER_PIXEL;
        }
        return {
            accepting,
            queueDepth: queued.size,
            queuedByLane,
            inFlightByLane,
            inFlightPages: [...inFlight.values()].map((work) => ({
                lane: work.demand.lane,
                pageNumber: work.demand.pageNumber,
                sourceId: work.sourceId,
                targetId: work.target.id,
            })),
            residentPages: [...residents.values()].map((resident) => ({
                lane: resident.demand.lane,
                pageNumber: resident.demand.pageNumber,
                sourceId: resident.sourceId,
                targetId: resident.target.id,
            })),
            reservedPixels,
        };
    }

    async function runDisposal() {
        const workSettlements = [...inFlight.values()].map((work) => work.execution).filter((execution) => execution !== null);
        invalidate({
            documentFence: options.documentFence,
            reason: 'scheduler-disposed',
        });
        await Promise.allSettled(workSettlements);
        surfaceBudget.releaseScope(surfaceScopeId);
    }

    function dispose() {
        // `accepting` already flips on whole-document invalidation, so it cannot
        // gate disposal: the scope must be released exactly once, and every
        // caller must await the same in-flight settlement.
        disposal ??= runDisposal();
        return disposal;
    }

    function availableSurfaceBytes() {
        const snapshot = surfaceBudget.getSnapshot();
        const nonReclaimableBytes = Math.max(0, snapshot.reservedBytes - (snapshot.reclaimableBytes ?? 0));
        return Math.max(0, snapshot.effectiveMaxBytes - nonReclaimableBytes);
    }

    function subscribeHeadroomChange(listener: () => void) {
        return surfaceBudget.subscribeHeadroomChange?.(listener) ?? (() => undefined);
    }

    return {
        documentFence: options.documentFence,
        surfaceBudget,
        setDemand,
        request,
        invalidate,
        cancelSource,
        releaseSource,
        availableSurfaceBytes,
        subscribeHeadroomChange,
        snapshot,
        dispose,
    };
}

const pdfDocumentRasterSchedulers = new WeakMap<IPdfDocument, IPdfPageRasterScheduler>();

export function ensurePdfPageRasterScheduler(
    document: IPdfDocument,
    options: {
        documentFence: IPdfRasterDocumentFence;
        leasePage: ICreatePdfPageRasterSchedulerOptions['leasePage'];
        maxConcurrency?: number | undefined;
    },
) {
    const existing = pdfDocumentRasterSchedulers.get(document);
    if (existing) {
        return existing;
    }
    const scheduler = createPdfPageRasterScheduler({
        documentFence: options.documentFence,
        leasePage: options.leasePage,
        maxConcurrency: options.maxConcurrency,
    });
    pdfDocumentRasterSchedulers.set(document, scheduler);
    return scheduler;
}

export async function disposePdfPageRasterScheduler(document: IPdfDocument) {
    const scheduler = pdfDocumentRasterSchedulers.get(document);
    pdfDocumentRasterSchedulers.delete(document);
    await scheduler?.dispose();
}
