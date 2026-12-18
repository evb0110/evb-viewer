import { getErrorMessage } from '@contracts/getErrorMessage';
import { getDocumentMutationErrorPayload } from '@contracts/documentMutationErrors';
import type { IPdfDocument, IPdfPage, TPdfDocumentPageLeaseRetention } from '@app/types/pdfDocument';
import { clamp } from 'es-toolkit/math';
import type { ComputedRef, Ref } from 'vue';
import type { TaggedUnion } from 'type-fest';
import type { TDocumentRevisionToken } from '@contracts/documentRevision';
import type { TDocumentRef } from '@contracts/documentRef';
import {
    getPageIdentityDeltaNextPageCount,
    mapPageNumberThroughPageIdentityDelta,
    type IPageIdentityDelta,
} from '@contracts/electronApiPageOps';
import {
    recordPdfDocumentLoadedRevision,
    releasePdfDocumentOriginalAnnotations,
    releasePdfTextBoxHistory,
    takePdfTextBoxHistory,
} from '@app/modules/pdf-viewer/engine/pdf-document-source/pdfDocumentLoadedRevision';
import { requirePageNumber } from '@contracts/pageNumbers';
import type { TPageNumber } from '@contracts/pageNumbers';
import type { IFailureReceipt } from '@contracts/diagnostics/failureReceipt';
import type { IPdfPageMetric, TPdfSource } from '@app/types/pdfUi';
import { getDocumentFilesCapability } from '@app/utils/platformDocuments';
import { BrowserLogger } from '@app/utils/browserLogger';
import { logPdfRenderTrace } from '@app/utils/pdfRenderTrace';
import { createOpaqueTraceSourceId } from '@contracts/pdfDiagnostics';
import { getPerformanceProfile } from '@app/utils/performanceProfile';
import { runGuardedTask } from '@app/utils/asyncGuard';
import {
    createDocumentTransitionChannel,
    type IDocumentTransition,
    cloneSparsePageMetrics,
    forEachKnownPageMetric,
    markSparsePageMetrics,
    PDF_PAGE_METRICS_DENSE_LIMIT,
} from '@app/modules/document-viewer/public';
import { resolveDocumentViewportCurrentPage } from '@app/modules/document-viewer/public/openSurface';
import type { IDocumentViewerRuntime } from '@app/modules/document-viewer/public/viewerRuntime';
import { isPathPdfSource } from '@app/modules/pdf-viewer/engine/pdf-document-source/isPathPdfSource';
import { buildTrustedPdfGeometrySeed } from '@app/modules/pdf-viewer/runtime/lifecycle/buildTrustedPdfGeometrySeed';
import { commitPdfLoadedOpeningPageGeometry } from '@app/modules/pdf-viewer/runtime/lifecycle/commitPdfLoadedOpeningPageGeometry';
import { pdfSourcesMatch } from '@app/modules/pdf-viewer/runtime/pdfSourcesMatch';
import {
    createPdfSourceJob,
    settlePdfSourceJob,
    type IPdfSourceJob,
} from '@app/modules/pdf-viewer/runtime/sessions/pdfDocumentSessionSlot';
import { pdfDocumentTeardownCoordinator } from '@app/modules/pdf-viewer/engine/pdf-document-source/pdfDocumentTeardownCoordinator';
import {
    createPdfDocumentSourceLoader,
    createPdfDocumentPageCache,
    createStalePdfDocumentError,
    registerPdfDocumentPageLeaseOwner,
} from '@app/modules/pdf-viewer/engine/pdf-document-source/pdfDocumentSource';
import {
    disposePdfPageRasterScheduler,
    ensurePdfPageRasterScheduler,
    type IPdfPageRasterScheduler,
} from '@app/modules/pdf-viewer/engine/pdf-page-raster-scheduler/pdfPageRasterScheduler';

// Below the measured native crossover, Blob opens keep page geometry
// independent of background whole-document metadata reads.
const PDF_BLOB_NATIVE_GEOMETRY_MIN_PAGES = 1_000;
// On low-tier hosts, individual page geometry scanning switches directly to
// explicit sparse layout above this cutoff and bounds worker concurrency so
// opening a large fallback PDF never stalls on thousands of eager getPage()
// requests. `PDF_PAGE_METRICS_DENSE_LIMIT` stays untouched for Blob bulk-reader
// eligibility and medium/high hosts.
export const PDF_LOW_TIER_FALLBACK_GEOMETRY_DENSE_LIMIT = 128;
const PDF_FALLBACK_GEOMETRY_CONCURRENCY_DEFAULT = 32;
const PDF_FALLBACK_GEOMETRY_CONCURRENCY_LOW_TIER = 4;

type TPdfDocumentLoadState = TaggedUnion<
    'status',
    {
        idle: { version: number };
        loading: {
            version: number;
            document: IPdfDocument | null;
            source: TPdfSource | null;
        };
        ready: {
            version: number;
            document: IPdfDocument;
            source: TPdfSource;
        };
        failed: {
            version: number;
            error: unknown;
        };
    }
>;

/** Currentness coordinates every downstream session of one view captures and revalidates. */
export interface IPdfDocumentFence {
    readonly loadToken: number;
    readonly documentVersion: number;
    readonly documentRevision: string | null;
    readonly openSurfaceGeneration: number;
}

/** What the document owner decided about this load before any presentation ran. */
export interface IPdfDocumentLoadPlan {
    readonly isReload: boolean;
    readonly isSelectiveReload: boolean;
    readonly pagesToInvalidate: readonly number[] | null;
    readonly preserveVisibleContent: boolean;
    readonly preservePageStructure: boolean;
    readonly preservePageMetrics?: boolean;
    readonly rotationDelta?: 90 | 180 | 270;
}

export type TPdfDocumentPhase = 'loading' | 'ready' | 'settled' | 'invalidated';

export interface IPdfDocumentTransition extends IDocumentTransition<IPdfDocumentFence> {
    readonly phase: TPdfDocumentPhase;
    readonly plan: IPdfDocumentLoadPlan;
    readonly reason: string;
    /**
     * The same document rewritten in place, as a page operation or a save
     * does, rather than a different document opened. The old presentation is
     * still a truthful picture of the new bytes for everything but the edit,
     * so it can stay on screen until the replacement is ready to paint.
     */
    readonly isSameDocumentRewrite: boolean;
}

/**
 * A transition subscriber's returned promise is part of document lifecycle
 * settlement. In particular, an `invalidated` subscriber must return its
 * render/task cancellation promise rather than detach it: document cleanup
 * and document destruction start only after every subscriber has settled.
 */
type TPdfDocumentTransitionSubscriber = (transition: IPdfDocumentTransition) => void | Promise<void>;

export interface ICreatePdfDocumentSessionOptions {
    src?: Readonly<Ref<TPdfSource | null>> | undefined;
    reloadSrc?: Readonly<Ref<TPdfSource | null>> | undefined;
    documentLifecycleKey?: Readonly<Ref<string | null>> | undefined;
    documentRevisionToken?: Readonly<Ref<TDocumentRevisionToken | null>> | undefined;
    workingCopyPath?: Readonly<Ref<TDocumentRef | null>> | undefined;
    admitOpeningSource?: ((source: TDocumentRef, pageCount: () => Promise<number | null>) => Promise<void>) | undefined;
    isAnySaving?: Readonly<Ref<boolean>> | undefined;
}

/** One viewer of the document: its open surface, its activity and what it shows. */
export interface IAttachPdfDocumentViewOptions {
    chassisAuthority?: IDocumentViewerRuntime | null | undefined;
    openSurfaceDocumentId?: (() => string) | undefined;
    originalDocumentId?: ComputedRef<string | null> | undefined;
    currentPage?: ComputedRef<number> | undefined;
    isActive?: ComputedRef<boolean> | undefined;
    emitDocument?: ((document: IPdfDocument | null) => void) | undefined;
    emitTotalPages?: ((total: number) => void) | undefined;
    emitLoadError?: ((error: unknown) => void) | undefined;
    /**
     * Pages whose shared geometry a rotation preview or a staged rotation
     * changed (`rotationDelta`), or restored (`null`). The view keeps its own
     * reading point through it.
     */
    onPageRotationGeometry?: ((pages: readonly number[], rotationDelta: 90 | 180 | 270 | null) => void) | undefined;
}

interface IPdfStagedRevisionSwap {
    readonly revision: string;
    readonly invalidatedPages: readonly number[];
    readonly rotationDelta?: 90 | 180 | 270;
    readonly pageIdentityDelta?: IPageIdentityDelta;
    readonly preservePageMetrics: boolean;
}

/** An admitted source job while its views present it; the plan is decided when its load starts. */
interface IPdfDocumentPresentingLoad {
    readonly job: IPdfSourceJob;
    readonly token: number;
    started: boolean;
    plan: IPdfDocumentLoadPlan;
    stagedRevisionSwap: IPdfStagedRevisionSwap | null;
    readonly preserveSavedSurface: boolean;
    /** Each view that presents this load, with the view token it began with (null: it skipped). */
    readonly views: Map<IPdfDocumentViewPresenter, Promise<number | null>>;
}

type TPdfViewLoad = Pick<IPdfDocumentPresentingLoad, 'token' | 'plan' | 'stagedRevisionSwap' | 'preserveSavedSurface'>;

/** What the document asks of each view that presents it. */
interface IPdfDocumentViewPresenter {
    isActive(): boolean;
    beginLoad(load: TPdfViewLoad): Promise<number | null>;
    abortLoad(token: number | null, error: unknown): Promise<void>;
    completeLoad(token: number | null, signal?: AbortSignal): Promise<void>;
    invalidate(reason: string, isSameDocumentRewrite?: boolean): Promise<void>;
    cancelStagedRevisionSwap(revision: string): void;
    clearPresentedDocument(document?: IPdfDocument): void;
    present(): void;
    presentPageRotationGeometry(pages: readonly number[], rotationDelta: 90 | 180 | 270 | null): void;
    dispose(): Promise<void>;
}

function isRewriteOfSameDocument(previous: TPdfSource | null, next: TPdfSource) {
    return (
        isPathPdfSource(previous) &&
        isPathPdfSource(next) &&
        previous.path === next.path &&
        (previous.revision ?? null) === (next.revision ?? null)
    );
}

/** Also the plan of a view that presents a document for the first time: it has nothing to preserve. */
const IDLE_PLAN: IPdfDocumentLoadPlan = {
    isReload: false,
    isSelectiveReload: false,
    pagesToInvalidate: null,
    preserveVisibleContent: false,
    preservePageStructure: false,
    preservePageMetrics: false,
};

/** A reload for a view whose surface cannot keep its picture through a staged page mutation. */
function withoutPreservedPresentation(plan: IPdfDocumentLoadPlan): IPdfDocumentLoadPlan {
    const { rotationDelta: _rotationDelta, ...regularPlan } = plan;
    return {
        ...regularPlan,
        isSelectiveReload: false,
        pagesToInvalidate: null,
        preserveVisibleContent: false,
        preservePageStructure: false,
        preservePageMetrics: false,
    };
}

function normalizePdfDocumentLifecycleKey(value: string | null | undefined, fallback: string) {
    const normalized = value?.trim();
    if (normalized === undefined || normalized.length === 0) {
        return fallback;
    }
    return normalized;
}

/**
 * Owns the loaded document, page geometry, the
 * load-token/render-version pair, the per-document raster scheduler and the
 * load plan. The workspace document creates one for all its views; each
 * viewer attaches a view, which presents the document on its own open
 * surface and carries the fence and transitions its sessions subscribe to.
 *
 * Downstream sessions never receive an "on settled" callback into the loading
 * path; they subscribe to typed transitions and revalidate the carried fence.
 */
export const createPdfDocumentSession = (options: ICreatePdfDocumentSessionOptions = {}) => {
    const fallbackLifecycleKey = `pdf-viewer:${crypto.randomUUID()}`;
    const loadState = shallowRef<TPdfDocumentLoadState>({
        status: 'idle',
        version: 0,
    });
    const pdfDocument = computed(() => {
        const state = loadState.value;
        return state.status === 'loading' || state.status === 'ready' ? state.document : null;
    });
    const acceptedSource = computed<TPdfSource | null>(() => {
        const state = loadState.value;
        return (state.status === 'loading' || state.status === 'ready') && state.document ? state.source : null;
    });
    const numPages = ref(0);
    const isLoading = computed(() => loadState.value.status === 'loading');
    const basePageWidth = ref<number | null>(null);
    const basePageHeight = ref<number | null>(null);
    const pageMetrics = shallowRef<IPdfPageMetric[]>([]);
    const geometrySource = shallowRef<TPdfSource | null>(null);
    const pageMetricsVersion = ref(0);
    const loadError = computed(() => (loadState.value.status === 'failed' ? loadState.value.error : null));

    // Every page's geometry is installed before first layout (the native
    // table for path-backed files, a dense viewer read otherwise) and is
    // final for the revision. Only a Blob source above the dense limit still
    // measures its pages here, one missing page at a time.
    const pageMetricLoads = new Map<number, Promise<IPdfPageMetric | null>>();
    let activeLifecycleKey = fallbackLifecycleKey;
    let trustedGeometrySeedPending = false;
    let activeRasterScheduler: IPdfPageRasterScheduler | null = null;

    let documentLoadToken = 0;
    let currentJob: IPdfSourceJob | null = null;
    let activePlan: IPdfDocumentLoadPlan = IDLE_PLAN;
    let presentingLoad: IPdfDocumentPresentingLoad | null = null;
    let inFlightLoad: IPdfDocumentPresentingLoad | null = null;
    const isReleased = (signal?: AbortSignal) => signal?.reason?.status === 'released';
    let pendingPreserveVisibleContent = false;
    let pendingPageMutationRevisionSwap: IPdfStagedRevisionSwap | null = null;
    let pendingPageMutationGeometryPreview: {
        pages: readonly number[];
        rotationDelta: 90 | 180 | 270;
        previousMetrics: ReadonlyMap<number, IPdfPageMetric | undefined>;
        previousBasePageWidth: number | null;
        previousBasePageHeight: number | null;
    } | null = null;
    let residencyTransitionGeneration = 0;
    let pendingRangeReadFailure: {
        version: number;
        receipt: IFailureReceipt;
    } | null = null;

    // The views that present this document. Residency and every load follow them.
    const views = shallowRef(new Set<IPdfDocumentViewPresenter>());
    const isAnyViewActive = () => [...views.value].some((view) => view.isActive());
    let disposed = false;
    let lifecycleBarrier: Promise<void> = Promise.resolve();

    function getRenderVersion() {
        return loadState.value.version;
    }

    const pageCache = createPdfDocumentPageCache({
        getDocument: () => pdfDocument.value,
        getRenderVersion,
    });

    const sourceLoader = createPdfDocumentSourceLoader({
        getRenderVersion,
        onRangeReadFailure: (error, version) => {
            if (version !== getRenderVersion() || pendingRangeReadFailure?.version === version) {
                return undefined;
            }
            // Save publishes the working-copy revision before it can measure and
            // adopt the new path. A final repaint of the old reader can land in
            // that gap. Retire its queue so cancellation cannot retry the old tile.
            const source = acceptedSource.value;
            if (options.isAnySaving?.value && isPathPdfSource(source) && source.revision) {
                const change = getDocumentMutationErrorPayload(error)?.details;
                if (
                    change?.documentRef === source.path &&
                    change.expectedRevision === source.revision &&
                    change.actualRevision &&
                    change.actualRevision !== source.revision &&
                    change.actualRevision === options.documentRevisionToken?.value
                ) {
                    activeRasterScheduler?.invalidate({ documentFence: activeRasterScheduler.documentFence, reason: 'saved-revision' });
                    return createStalePdfDocumentError('Save replaced the PDF revision');
                }
            }
            const receipt = BrowserLogger.error('pdf-document', 'Failed to read PDF range chunk', error, {
                code: 'RENDERER_PDF_RANGE_READ_FAILED',
            });
            if (!pdfDocument.value) {
                pendingRangeReadFailure = {
                    version,
                    receipt,
                };
                // The pending open rejects with the original failure. Cancelling
                // it here would make the loader treat it as a superseded open.
                return undefined;
            }
            invalidateDocumentAfterRangeReadFailure(error);
            return undefined;
        },
    });

    function forEachView(run: (view: IPdfDocumentViewPresenter) => Promise<void>) {
        return Promise.all([...views.value].map(run)).then(() => undefined);
    }

    function enqueueLifecycleOperation(operation: () => void | Promise<void>) {
        const queued = lifecycleBarrier
            .catch(() => {})
            .then(async () => {
                if (!disposed) {
                    await operation();
                }
            });
        lifecycleBarrier = queued;
        return queued;
    }

    const runSessionTask = (task: () => Promise<unknown>, message: string) =>
        runGuardedTask(task, {
            category: 'user-visible-operation',
            scope: 'pdf-viewer',
            message,
        });

    function destroyPdfDocument(document: IPdfDocument, message: string, lifecycleKey = activeLifecycleKey) {
        pdfDocumentTeardownCoordinator.track(lifecycleKey, {
            message,
            run: async () => {
                try {
                    await disposePdfPageRasterScheduler(document);
                } finally {
                    try {
                        await document.loadingTask.destroy();
                    } finally {
                        await releasePdfDocumentOriginalAnnotations(document);
                    }
                }
            },
        });
    }

    function isValidPageMetric(metric: IPdfPageMetric | null | undefined): metric is IPdfPageMetric {
        return (
            typeof metric?.width === 'number' &&
            Number.isFinite(metric.width) &&
            metric.width > 0 &&
            typeof metric?.height === 'number' &&
            Number.isFinite(metric.height) &&
            metric.height > 0
        );
    }

    function incrementRenderVersion() {
        pageMetricLoads.clear();
        const version = loadState.value.version + 1;
        loadState.value = {
            ...loadState.value,
            version,
        };
        return version;
    }

    function bumpPageMetricsVersion() {
        pageMetricsVersion.value += 1;
    }

    function publishPageGeometry(seed: NonNullable<ReturnType<typeof buildTrustedPdfGeometrySeed>>, source: TPdfSource | null) {
        numPages.value = seed.numPages;
        basePageWidth.value = seed.basePageWidth;
        basePageHeight.value = seed.basePageHeight;
        pageMetrics.value = seed.pageMetrics;
        geometrySource.value = source;
        trustedGeometrySeedPending = source === null;
        bumpPageMetricsVersion();
        return true;
    }

    function seedTrustedPageGeometry(input: Parameters<typeof buildTrustedPdfGeometrySeed>[0]) {
        const seed = buildTrustedPdfGeometrySeed(input);
        return seed ? publishPageGeometry(seed, null) : false;
    }

    function hasExactPageGeometry(pageNumber: TPageNumber) {
        return isValidPageMetric(pageMetrics.value[pageNumber - 1]);
    }

    function updateBaseMetrics(metric: IPdfPageMetric) {
        basePageWidth.value = Math.max(basePageWidth.value ?? 0, metric.width);
        basePageHeight.value = Math.max(basePageHeight.value ?? 0, metric.height);
    }

    function replaceTrustedBaseMetrics() {
        let width = 0;
        let height = 0;
        forEachKnownPageMetric(pageMetrics.value, (metric) => {
            width = Math.max(width, metric.width);
            height = Math.max(height, metric.height);
        });
        basePageWidth.value = width > 0 ? width : null;
        basePageHeight.value = height > 0 ? height : null;
    }

    async function loadPageMetric(
        document: IPdfDocument,
        pageNumber: TPageNumber,
        version: number,
        options?: {
            readonly retention?: 'render-cache' | 'transient-background';
            readonly signal?: AbortSignal | undefined;
        },
    ): Promise<IPdfPageMetric | null> {
        if (pageNumber < 1 || pageNumber > document.numPages) {
            return null;
        }

        const cachedMetric = pageMetrics.value[pageNumber - 1];
        if (isValidPageMetric(cachedMetric)) {
            return cachedMetric;
        }

        const useTransient = options?.retention === 'transient-background';
        const signal = options?.signal;
        if (signal?.aborted) {
            return null;
        }

        const inFlight = pageMetricLoads.get(pageNumber);
        if (inFlight && !signal) {
            return inFlight;
        }

        const isStaleMetricLoad = () =>
            version !== getRenderVersion() ||
            document !== pdfDocument.value ||
            Boolean(signal?.aborted) ||
            Boolean(pendingPageMutationGeometryPreview?.pages.includes(pageNumber));
        const runLoad = async (): Promise<IPdfPageMetric | null> => {
            if (useTransient) {
                let lease: Awaited<ReturnType<typeof pageCache.leaseTransientBackgroundPage>>;
                try {
                    lease = await pageCache.leaseTransientBackgroundPage(pageNumber, signal);
                } catch (error) {
                    if (isStaleMetricLoad()) {
                        return null;
                    }
                    throw error;
                }
                try {
                    if (isStaleMetricLoad()) {
                        return null;
                    }
                    const metric = readPdfPageMetric(lease.page);
                    if (!isValidPageMetric(metric)) {
                        return null;
                    }
                    pageMetrics.value[pageNumber - 1] = metric;
                    triggerRef(pageMetrics);
                    updateBaseMetrics(metric);
                    bumpPageMetricsVersion();
                    return metric;
                } finally {
                    lease.release();
                }
            }
            // A later render may reuse this handle. Only the cache owns its cleanup.
            let page: IPdfPage;
            try {
                page = await pageCache.getPage(pageNumber, signal);
            } catch (error) {
                // A superseded read may reject in the worker or in the cache.
                // Ignore either outcome once this document has been replaced.
                if (isStaleMetricLoad()) {
                    return null;
                }
                throw error;
            }
            if (isStaleMetricLoad()) {
                return null;
            }

            const metric = readPdfPageMetric(page);
            if (!isValidPageMetric(metric)) {
                return null;
            }
            pageMetrics.value[pageNumber - 1] = metric;
            triggerRef(pageMetrics);
            updateBaseMetrics(metric);
            bumpPageMetricsVersion();
            return metric;
        };

        if (signal) {
            return runLoad();
        }
        let loadPromise: Promise<IPdfPageMetric | null> | null = null;
        loadPromise = runLoad().finally(() => {
            if (loadPromise && pageMetricLoads.get(pageNumber) === loadPromise) {
                pageMetricLoads.delete(pageNumber);
            }
        });

        pageMetricLoads.set(pageNumber, loadPromise);
        return loadPromise;
    }

    /** Measures the pages in a range that have no geometry yet (sparse sources only). */
    async function ensurePageMetricsInRange(
        startPage: number,
        endPage: number,
        options?: {
            readonly retention?: 'render-cache' | 'transient-background';
            readonly signal?: AbortSignal | undefined;
        },
    ) {
        const document = pdfDocument.value;
        const totalPages = numPages.value;
        if (!document || totalPages <= 0) {
            return false;
        }

        const rangeStart = clamp(Math.min(startPage, endPage), 1, totalPages);
        const rangeEnd = clamp(Math.max(startPage, endPage), 1, totalPages);
        const missingPageCount = rangeEnd - rangeStart + 1;
        let hasMissingPage = false;
        for (let pageNumber = rangeStart; pageNumber <= rangeEnd; pageNumber += 1) {
            if (!isValidPageMetric(pageMetrics.value[pageNumber - 1])) {
                hasMissingPage = true;
                break;
            }
        }

        if (!hasMissingPage) {
            return false;
        }

        const version = getRenderVersion();
        const concurrency = Math.min(4, missingPageCount);
        let nextPageNumber = rangeStart;

        await Promise.all(
            Array.from({ length: concurrency }, async () => {
                while (nextPageNumber <= rangeEnd) {
                    const pageNumber = nextPageNumber;
                    nextPageNumber += 1;
                    if (version !== getRenderVersion() || options?.signal?.aborted) {
                        return;
                    }
                    if (isValidPageMetric(pageMetrics.value[pageNumber - 1])) {
                        continue;
                    }
                    await loadPageMetric(document, requirePageNumber(pageNumber, totalPages), version, options);
                }
            }),
        );

        return version === getRenderVersion() && document === pdfDocument.value;
    }

    function resetLoadMetadata() {
        geometrySource.value = null;
        basePageWidth.value = null;
        basePageHeight.value = null;
        pageMetrics.value = [];
        bumpPageMetricsVersion();
    }

    function readPdfPageMetric(page: IPdfPage): IPdfPageMetric {
        const viewport = page.getViewport({ scale: 1 });
        return {
            width: viewport.width,
            height: viewport.height,
            rotation: viewport.rotation,
            userUnit: viewport.userUnit,
        };
    }

    /**
     * Compare the bulk geometry with the first page read for painting.
     * Report disagreement without shifting the layout under the reader.
     */
    async function verifyNativePageGeometry(document: IPdfDocument) {
        const installed = pageMetrics.value[0];
        const page = await pageCache.getPage(requirePageNumber(1, document.numPages)).catch(() => null);
        const measured = page && document === pdfDocument.value ? readPdfPageMetric(page) : null;
        if (
            installed &&
            measured &&
            (Math.abs(measured.width - installed.width) > 0.01 ||
                Math.abs(measured.height - installed.height) > 0.01 ||
                measured.rotation !== installed.rotation)
        ) {
            BrowserLogger.warn('pdf-document', 'Bulk page geometry disagrees with the viewer page, keeping the installed table', {
                installed,
                measured,
            });
        }
    }

    function leaseOwnedPage(
        document: IPdfDocument,
        pageNumber: TPageNumber,
        retention: TPdfDocumentPageLeaseRetention = 'render-cache',
        signal?: AbortSignal,
    ) {
        if (pdfDocument.value !== document) {
            throw createStalePdfDocumentError('Rendering cancelled: PDF page lease owner became stale');
        }
        if (retention === 'transient-background') {
            return pageCache.leaseTransientBackgroundPage(pageNumber, signal);
        }
        if (retention === 'transient-render') {
            return pageCache.leaseTransientRenderPage(pageNumber, signal);
        }
        return pageCache.leasePage(pageNumber, signal);
    }

    async function readPdfPageGeometry(document: IPdfDocument, version: number) {
        const lowTier = getPerformanceProfile().tier === 'low';
        const fallbackDenseLimit = lowTier ? PDF_LOW_TIER_FALLBACK_GEOMETRY_DENSE_LIMIT : PDF_PAGE_METRICS_DENSE_LIMIT;
        // Keep the established sparse path for exceptionally large browser
        // sources and larger low-tier fallback opens. Native path-backed
        // documents use the bulk reader above on every tier.
        // The old dimensions of rewritten pages are measured again on demand.
        if (document.numPages > fallbackDenseLimit) {
            markSparsePageMetrics(pageMetrics.value);
            let invalidatedAny = false;
            for (const pageNumber of activePlan.pagesToInvalidate ?? []) {
                if (pageNumber - 1 in pageMetrics.value) {
                    Reflect.deleteProperty(pageMetrics.value, pageNumber - 1);
                    invalidatedAny = true;
                }
            }
            if (invalidatedAny) {
                triggerRef(pageMetrics);
                bumpPageMetricsVersion();
            }
            return;
        }
        // Sources without matching native provenance read their geometry
        // through the viewer and publish once, so navigation never uses a mixture
        // of exact heights and page-count-sized estimates.
        // Keep the initial opening pages warm in the render cache for immediate
        // first paint, and measure remaining pages via transient background
        // leases so scanning a large document never thrashes the render LRU,
        // evicts page 1, or emits thousands of per-page cache-eviction traces.
        const PDF_GEOMETRY_WARM_CACHE_PAGE_LIMIT = 12;
        const warmCacheEnd = Math.min(document.numPages, PDF_GEOMETRY_WARM_CACHE_PAGE_LIMIT);
        const metrics = new Array<IPdfPageMetric>(document.numPages);
        let failedPageCount = 0;
        let firstFailure: unknown;
        const isCurrent = () => version === getRenderVersion() && document === pdfDocument.value;

        let nextPage = 1;
        const maxConcurrency = lowTier ? PDF_FALLBACK_GEOMETRY_CONCURRENCY_LOW_TIER : PDF_FALLBACK_GEOMETRY_CONCURRENCY_DEFAULT;
        const workerCount = Math.min(maxConcurrency, document.numPages);
        await Promise.all(
            Array.from({ length: workerCount }, async () => {
                while (nextPage <= document.numPages && isCurrent()) {
                    const pageNumber = nextPage++;
                    let lease: Awaited<ReturnType<typeof pageCache.leaseTransientBackgroundPage>> | null = null;
                    try {
                        let page;
                        if (pageNumber <= warmCacheEnd) {
                            page = await pageCache.getPage(requirePageNumber(pageNumber, document.numPages));
                        } else {
                            lease = await pageCache.leaseTransientBackgroundPage(requirePageNumber(pageNumber, document.numPages));
                            page = lease.page;
                        }
                        if (!isCurrent()) {
                            return;
                        }
                        const metric = readPdfPageMetric(page);
                        if (!isValidPageMetric(metric)) {
                            throw new Error('PDF page has invalid geometry');
                        }
                        metrics[pageNumber - 1] = metric;
                    } catch (error) {
                        if (!isCurrent()) {
                            return;
                        }
                        if (pageNumber === 1) {
                            throw error;
                        }
                        // An unreadable later page must not prevent the readable
                        // part of a malformed document from opening. Keep a hole
                        // so the normal page request still reports its failure.
                        failedPageCount += 1;
                        firstFailure ??= error;
                    } finally {
                        lease?.release();
                    }
                }
            }),
        );
        if (isCurrent() && failedPageCount > 0) {
            BrowserLogger.warn('pdf-document', 'Unable to measure PDF pages', { failedPageCount, error: firstFailure });
        }
        if (!isCurrent()) {
            return;
        }
        pageMetrics.value = metrics;
        replaceTrustedBaseMetrics();
        bumpPageMetricsVersion();
    }

    function startLoad(preservePageStructure: boolean) {
        const shouldPreservePageStructure = preservePageStructure || trustedGeometrySeedPending;
        const savedState = shouldPreservePageStructure
            ? {
                  numPages: numPages.value,
                  basePageWidth: basePageWidth.value,
                  basePageHeight: basePageHeight.value,
                  pageMetrics: cloneSparsePageMetrics(pageMetrics.value),
              }
            : null;
        trustedGeometrySeedPending = false;

        // Cancel any in-progress load - latest wins
        cleanup();

        if (savedState) {
            // Restore the marked sparse metrics array before numPages so
            // synchronous layout watchers never build a dense placeholder table.
            pageMetrics.value = savedState.pageMetrics;
            basePageWidth.value = savedState.basePageWidth;
            basePageHeight.value = savedState.basePageHeight;
            bumpPageMetricsVersion();
            numPages.value = savedState.numPages;
        }

        const version = incrementRenderVersion();
        loadState.value = {
            status: 'loading',
            version,
            document: null,
            source: null,
        };

        return version;
    }

    function finishLoad(version: number) {
        // Only clear loading state if this is still the current load
        if (version === getRenderVersion() && loadState.value.status === 'loading') {
            loadState.value = {
                status: 'idle',
                version,
            };
        }
    }

    function handleLoadError(error: unknown, version: number) {
        // Ignore cancellation errors from destroyed loading tasks
        if (version !== getRenderVersion()) {
            return null;
        }
        const rangeReadFailure = pendingRangeReadFailure?.version === version ? pendingRangeReadFailure : null;
        pendingRangeReadFailure = null;
        if (rangeReadFailure) {
            BrowserLogger.error('pdf-document', 'Failed to load PDF', error, rangeReadFailure.receipt);
        } else {
            BrowserLogger.error('pdf-document', 'Failed to load PDF', error, { code: 'RENDERER_PDF_DOCUMENT_LOAD_FAILED' });
        }
        loadState.value = {
            status: 'failed',
            version,
            error,
        };
        return null;
    }

    function clearAcceptedDocumentState() {
        activeRasterScheduler = null;
        pageCache.cleanupAll();
        pageMetricLoads.clear();
        const document = pdfDocument.value;
        if (document) {
            destroyPdfDocument(document, 'Failed to destroy PDF document after load failure');
        }
        const state = loadState.value;
        if (state.status === 'loading') {
            loadState.value = {
                ...state,
                document: null,
            };
        } else if (state.status === 'ready') {
            loadState.value = {
                status: 'idle',
                version: state.version,
            };
        }
        numPages.value = 0;
        resetLoadMetadata();
    }

    function cleanupFailedLoadAttempt(version: number) {
        if (version !== getRenderVersion()) {
            return;
        }
        sourceLoader.cancelPendingOpen();
        clearAcceptedDocumentState();
    }

    function invalidateDocumentAfterRangeReadFailure(error: unknown) {
        const failedVersion = incrementRenderVersion();
        clearAcceptedDocumentState();
        loadState.value = {
            status: 'failed',
            version: failedVersion,
            error,
        };
    }

    async function loadPdf(
        src: TPdfSource,
        loadOptions?: {
            lifecycleKey?: string | null | undefined;
            preservePageStructure?: boolean | undefined;
            preservePageMetrics?: boolean | undefined;
            signal?: AbortSignal;
        },
    ) {
        const signal = loadOptions?.signal;
        if (signal?.aborted) {
            return null;
        }
        const loadStartedAtMs = typeof performance === 'undefined' ? Date.now() : performance.now();
        const sourceKind = src instanceof Blob ? 'blob' : 'path';
        const sourceId = createOpaqueTraceSourceId(src);
        const declaredSizeBytes =
            src instanceof Blob ? src.size : typeof src.size === 'number' && Number.isSafeInteger(src.size) ? src.size : null;
        const version = startLoad(loadOptions?.preservePageStructure === true);
        const lifecycleKey = normalizePdfDocumentLifecycleKey(loadOptions?.lifecycleKey, fallbackLifecycleKey);
        const loadToken = documentLoadToken;
        const path = isPathPdfSource(src) ? src.path : options.workingCopyPath?.value;
        const revision = (isPathPdfSource(src) ? src.revision : undefined) ?? options.documentRevisionToken?.value;
        const emitLoadSettled = (status: 'ready' | 'stale' | 'aborted' | 'failed', resolvedNumPages: number | null = null) => {
            const nowMs = typeof performance === 'undefined' ? Date.now() : performance.now();
            logPdfRenderTrace('pdf-document-load-settled', {
                loadToken,
                version,
                sourceKind,
                sourceId,
                revision: revision ?? null,
                status,
                numPages: resolvedNumPages,
                elapsedMs: nowMs - loadStartedAtMs,
            });
        };
        logPdfRenderTrace('pdf-document-load-start', {
            loadToken,
            version,
            sourceKind,
            sourceId,
            revision: revision ?? null,
            declaredSizeBytes,
            isReload: activePlan.isReload,
            preservePageMetrics: loadOptions?.preservePageMetrics === true,
        });
        const sourceRef = options.reloadSrc?.value === src ? options.reloadSrc : options.src?.value === src ? options.src : null;
        const isCurrent = () =>
            version === getRenderVersion() &&
            loadToken === documentLoadToken &&
            !signal?.aborted &&
            (!sourceRef || pdfSourcesMatch(sourceRef.value, src));
        const isNativeGeometryCurrent = () =>
            isCurrent() &&
            (isPathPdfSource(src) || (path === options.workingCopyPath?.value && revision === options.documentRevisionToken?.value));
        const readGeometry = async () => {
            if (!path || !revision) {
                return null;
            }
            try {
                const read = getDocumentFilesCapability().getPdfNativePageSizes;
                if (!read) {
                    return null;
                }
                const geometry = await read(path, {
                    mode: 'exact',
                    expectedDocumentRevisionToken: revision,
                });
                const seed =
                    isNativeGeometryCurrent() &&
                    geometry.kind === 'exact' &&
                    geometry.documentRef === path &&
                    geometry.documentRevisionToken === revision
                        ? buildTrustedPdfGeometrySeed({
                              ...geometry,
                              pageNumber: requirePageNumber(1),
                          })
                        : null;
                if (seed && !loadOptions?.preservePageStructure) {
                    publishPageGeometry(seed, src);
                }
                return seed;
            } catch (error) {
                if (version === getRenderVersion()) {
                    BrowserLogger.warn('pdf-document', 'Bulk PDF geometry unavailable; using individual page metrics', error);
                }
                return null;
            }
        };
        const pageCount = Promise.withResolvers<number | null>();

        try {
            // Bind this opening's reader before asynchronous loading; only the
            // accepted proxy resolves its count. No geometry query owns admission.
            const admission = Promise.allSettled(
                path && !activePlan.isReload && options.admitOpeningSource
                    ? [options.admitOpeningSource(path, () => pageCount.promise)]
                    : [],
            );
            await pdfDocumentTeardownCoordinator.waitForIdle(lifecycleKey, signal);
            if (!isCurrent()) {
                emitLoadSettled(signal?.aborted ? 'aborted' : 'stale');
                return null;
            }
            const nativeGeometryRead = loadOptions?.preservePageMetrics !== true && isPathPdfSource(src) ? readGeometry() : null;
            const document = await sourceLoader.open(src, version, revision);
            if (!document) {
                emitLoadSettled(signal?.aborted ? 'aborted' : 'stale');
                return null;
            }
            const preservePageMetrics = loadOptions?.preservePageMetrics === true && document.numPages === numPages.value;
            const nativeGeometry = await (nativeGeometryRead ??
                (!preservePageMetrics &&
                (isPathPdfSource(src) ||
                    (document.numPages > PDF_BLOB_NATIVE_GEOMETRY_MIN_PAGES && document.numPages <= PDF_PAGE_METRICS_DENSE_LIMIT))
                    ? readGeometry()
                    : null));
            const retire = (message: string) => {
                destroyPdfDocument(document, message, lifecycleKey);
            };
            if (!isCurrent()) {
                retire('Failed to destroy stale PDF document');
                emitLoadSettled(signal?.aborted ? 'aborted' : 'stale');
                return null;
            }
            if (
                !Number.isSafeInteger(document.numPages) ||
                document.numPages < 1 ||
                (nativeGeometry && isNativeGeometryCurrent() && nativeGeometry.numPages !== document.numPages)
            ) {
                retire('Failed to destroy PDF document after page-count rejection');
                throw new RangeError('The PDF reader returned an invalid or inconsistent page count');
            }
            try {
                pageCount.resolve(document.numPages);
                const [result] = await admission;
                if (result?.status === 'rejected') {
                    throw result.reason;
                }
            } catch (error) {
                retire('Failed to destroy PDF document after source admission rejection');
                throw error;
            }
            if (!isCurrent()) {
                retire('Failed to destroy stale PDF document');
                emitLoadSettled(signal?.aborted ? 'aborted' : 'stale');
                return null;
            }

            activeLifecycleKey = lifecycleKey;
            loadState.value = {
                status: 'loading',
                version,
                document,
                source: src,
            };
            const leasePage = (pageNumber: TPageNumber, retention: TPdfDocumentPageLeaseRetention = 'render-cache', signal?: AbortSignal) =>
                leaseOwnedPage(document, pageNumber, retention, signal);
            registerPdfDocumentPageLeaseOwner(document, (pageNumber, retention) =>
                leaseOwnedPage(document, requirePageNumber(pageNumber, document.numPages), retention),
            );
            activeRasterScheduler = ensurePdfPageRasterScheduler(document, {
                documentFence: {
                    loadToken: documentLoadToken,
                    documentVersion: version,
                    documentRevision: options.documentRevisionToken?.value == null ? null : String(options.documentRevisionToken.value),
                },
                leasePage,
                maxConcurrency: Math.min(2, getPerformanceProfile().concurrentPdfRenders),
            });
            if (!preservePageMetrics && loadOptions?.preservePageMetrics === true && !(nativeGeometry && isNativeGeometryCurrent())) {
                pageMetrics.value = [];
                bumpPageMetricsVersion();
            }
            const willUseSparseFallback =
                !preservePageMetrics &&
                !(nativeGeometry && isNativeGeometryCurrent()) &&
                document.numPages >
                    (getPerformanceProfile().tier === 'low' ? PDF_LOW_TIER_FALLBACK_GEOMETRY_DENSE_LIMIT : PDF_PAGE_METRICS_DENSE_LIMIT);
            if (willUseSparseFallback) {
                // Mark sparse mode before publishing numPages so synchronous layout
                // watchers never build a dense placeholder table for large fallback opens.
                markSparsePageMetrics(pageMetrics.value);
                bumpPageMetricsVersion();
            }
            numPages.value = document.numPages;
            const geometrySourceKind = preservePageMetrics
                ? 'preserved'
                : nativeGeometry && isNativeGeometryCurrent()
                  ? 'native-exact'
                  : 'page-metrics';
            if (!preservePageMetrics) {
                if (nativeGeometry && isNativeGeometryCurrent()) {
                    if (loadOptions?.preservePageStructure) {
                        publishPageGeometry(nativeGeometry, src);
                    }
                    await verifyNativePageGeometry(document);
                } else {
                    await readPdfPageGeometry(document, version);
                }
            }
            if (isCurrent()) {
                geometrySource.value = src;
            }
            if (!isValidPageMetric(pageMetrics.value[0])) {
                await loadPageMetric(document, requirePageNumber(1, document.numPages), version);
                if (version === getRenderVersion() && document === pdfDocument.value && !isValidPageMetric(pageMetrics.value[0])) {
                    resetLoadMetadata();
                }
            }
            if (!isCurrent() || document !== pdfDocument.value) {
                if (signal?.aborted) {
                    cleanupFailedLoadAttempt(version);
                }
                emitLoadSettled(signal?.aborted ? 'aborted' : 'stale');
                return null;
            }

            const nowMs = typeof performance === 'undefined' ? Date.now() : performance.now();
            logPdfRenderTrace('pdf-document-geometry-ready', {
                loadToken,
                version,
                sourceKind,
                sourceId,
                revision: revision ?? null,
                numPages: document.numPages,
                geometrySource: geometrySourceKind,
                sparseFallback: willUseSparseFallback,
                elapsedMs: nowMs - loadStartedAtMs,
            });
            loadState.value = {
                status: 'ready',
                version,
                document,
                source: src,
            };
            emitLoadSettled('ready', document.numPages);

            return {
                version,
                document,
            };
        } catch (error) {
            if (loadToken !== documentLoadToken) {
                emitLoadSettled('stale');
                return null;
            }
            cleanupFailedLoadAttempt(version);
            if (signal?.aborted) {
                emitLoadSettled('aborted');
                return null;
            }
            emitLoadSettled('failed');
            return handleLoadError(error, version);
        } finally {
            pageCount.resolve(null);
            finishLoad(version);
        }
    }

    function cleanup() {
        restorePageMutationGeometryPreview();
        pendingRangeReadFailure = null;
        const version = incrementRenderVersion();
        const document = pdfDocument.value;
        const rasterScheduler = activeRasterScheduler;
        if (rasterScheduler) {
            rasterScheduler.invalidate({
                documentFence: rasterScheduler.documentFence,
                reason: 'document-cleanup',
            });
            activeRasterScheduler = null;
        }
        pageCache.cleanupAll();
        sourceLoader.cancelPendingOpen();
        if (document) {
            destroyPdfDocument(document, 'Failed to destroy PDF document');
        }

        numPages.value = 0;
        resetLoadMetadata();
        loadState.value = {
            status: 'idle',
            version,
        };
    }

    function computeLoadPlan(isReload: boolean, preserveSavedSurface: boolean): IPdfDocumentLoadPlan {
        const stagedMutation = pendingPageMutationRevisionSwap;
        const pagesToInvalidate = stagedMutation?.invalidatedPages ?? null;
        const isSelectiveReload = isReload && pagesToInvalidate !== null;
        const preserveVisibleContent = isReload && (pendingPreserveVisibleContent || preserveSavedSurface);
        const stagedMutationMatchesRevision = stagedMutation?.revision === String(options.documentRevisionToken?.value ?? '');
        pendingPreserveVisibleContent = false;
        return {
            isReload,
            isSelectiveReload,
            pagesToInvalidate,
            preserveVisibleContent,
            preservePageStructure: isSelectiveReload || preserveVisibleContent,
            preservePageMetrics:
                (isSelectiveReload && stagedMutationMatchesRevision && stagedMutation?.preservePageMetrics === true) ||
                (!isSelectiveReload && preserveSavedSurface && numPages.value > 0),
            ...(isSelectiveReload && stagedMutationMatchesRevision && stagedMutation?.rotationDelta !== undefined
                ? { rotationDelta: stagedMutation.rotationDelta }
                : {}),
        };
    }

    async function invalidate(reason: string, isSameDocumentRewrite = false) {
        documentLoadToken += 1;
        presentingLoad = null;
        await forEachView((view) => view.invalidate(reason, isSameDocumentRewrite));
    }

    function cancelStagedRevisionSwap() {
        const staged = pendingPageMutationRevisionSwap;
        if (staged) {
            views.value.forEach((view) => view.cancelStagedRevisionSwap(staged.revision));
        }
        pendingPageMutationRevisionSwap = null;
    }

    // The job loads once a view in it began; it is stale only when every view
    // still in it lost its generation. A view that joins meanwhile counts; one
    // that leaves ends the wait on it, and neither holds nor fails the others.
    async function didAnyViewBegin(presenting: IPdfDocumentPresentingLoad): Promise<boolean> {
        const joined = [...presenting.views.values()];
        let stop = () => {};
        const began =
            joined.length === 0 ||
            (await new Promise<boolean | null>((resolve, reject) => {
                stop = watch(views, () => resolve(null), { flush: 'sync' });
                void Promise.all(
                    joined.map((token) =>
                        token.then(
                            (begun) => begun !== null && resolve(true),
                            (error: unknown) => {
                                if ([...presenting.views.values()].includes(token)) {
                                    reject(error);
                                }
                            },
                        ),
                    ),
                ).then(() => resolve(false));
            }).finally(() => stop()));
        const current = [...presenting.views.values()];
        return (
            began ||
            ((began === null || current.length !== joined.length || current.some((token, index) => token !== joined[index])) &&
                didAnyViewBegin(presenting))
        );
    }

    async function load(presenting: IPdfDocumentPresentingLoad, isReload: boolean) {
        const { job } = presenting;
        const { signal } = job.abort;
        presenting.started = true;
        inFlightLoad = presenting;
        try {
            activePlan = computeLoadPlan(isReload, presenting.preserveSavedSurface);
            presenting.plan = activePlan;
            presenting.stagedRevisionSwap = pendingPageMutationRevisionSwap;
            pendingPageMutationRevisionSwap = null;
            views.value.forEach((view) => {
                if (!presenting.views.has(view)) {
                    presenting.views.set(view, view.beginLoad(presenting));
                }
            });
            const began = await didAnyViewBegin(presenting);
            if (presenting.token !== documentLoadToken) {
                return;
            }
            if (!began) {
                // Every view's surface lost its generation: this source is stale.
                settlePdfSourceJob(job, { status: 'superseded' });
                return;
            }

            let loaded: Awaited<ReturnType<typeof loadPdf>> = null;
            let thrownLoadError: unknown = null;
            // A same-path Save replaces the reader, but its commands can still
            // undo an edit to an appearance imported from the original PDF.
            const history = presenting.preserveSavedSurface && pdfDocument.value ? takePdfTextBoxHistory(pdfDocument.value) : undefined;
            try {
                loaded = await loadPdf((isReload ? job.reloadSource : null) ?? (job.source as TPdfSource), {
                    lifecycleKey: options.documentLifecycleKey?.value,
                    preservePageStructure: activePlan.preservePageStructure,
                    preservePageMetrics: activePlan.preservePageMetrics,
                    signal,
                });
            } catch (error) {
                thrownLoadError = error;
            }
            if (history) {
                if (loaded && isPathPdfSource(job.source)) {
                    recordPdfDocumentLoadedRevision(
                        loaded.document,
                        job.source.revision ?? options.documentRevisionToken?.value ?? null,
                        history,
                    );
                } else {
                    await releasePdfTextBoxHistory(history);
                }
            }

            if (presenting.token !== documentLoadToken) {
                return;
            }
            const error = signal.aborted ? null : (thrownLoadError ?? loadError.value);
            // A view that joins while the others present is part of the same job.
            const settled = new Set<IPdfDocumentViewPresenter>();
            for (
                let joined = [...presenting.views];
                joined.length > 0;
                joined = [...presenting.views].filter(([view]) => !settled.has(view))
            ) {
                await Promise.all(
                    joined.map(async ([view, token]) => {
                        settled.add(view);
                        const viewToken = await token;
                        await (loaded && !signal.aborted ? view.completeLoad(viewToken, signal) : view.abortLoad(viewToken, error));
                    }),
                );
            }
            if (loaded && isReleased(signal)) {
                cleanupFailedLoadAttempt(loaded.version);
                views.value.forEach((view) => view.clearPresentedDocument(loaded!.document));
                loaded = null;
            }
            settlePdfSourceJob(job, loaded ? { status: 'presented' } : error ? { status: 'failed', error } : { status: 'superseded' });
        } finally {
            if (inFlightLoad === presenting) {
                inFlightLoad = null;
            }
            if (presentingLoad === presenting) {
                presentingLoad = null;
            }
        }
    }

    /** Starts the admitted job's load behind the lifecycle work before it; a later job or a release skips it. */
    function runJob(job: IPdfSourceJob, isReload: boolean, invalidation: Promise<void> = Promise.resolve(), preserveSavedSurface = false) {
        const { signal } = job.abort;
        if (signal.aborted) {
            return job;
        }
        const presenting: IPdfDocumentPresentingLoad = {
            job,
            token: ++documentLoadToken,
            started: false,
            plan: IDLE_PLAN,
            stagedRevisionSwap: null,
            preserveSavedSurface,
            views: new Map(),
        };
        presentingLoad = presenting;
        signal.addEventListener(
            'abort',
            () => {
                if (presentingLoad === presenting && !presenting.started) {
                    presentingLoad = null;
                }
            },
            { once: true },
        );
        runSessionTask(
            () =>
                enqueueLifecycleOperation(async () => {
                    await invalidation;
                    if (presentingLoad === presenting) {
                        await load(presenting, isReload);
                    } else if (!presentingLoad && currentJob === job && signal.aborted && pdfDocument.value) {
                        views.value.forEach((view) => view.present());
                    }
                }).catch((error: unknown) => {
                    // A failed presentation takes no more views.
                    if (presentingLoad === presenting) {
                        presentingLoad = null;
                    }
                    settlePdfSourceJob(job, { status: 'failed', error });
                    throw error;
                }),
            'Failed to load PDF source',
        );
        return job;
    }

    function replaceCurrentJob(job: IPdfSourceJob) {
        if (currentJob !== job && currentJob) {
            settlePdfSourceJob(currentJob, { status: job.source ? 'superseded' : 'released' });
        }
        return (currentJob = job);
    }

    /** Loads the published source no job presents: its waiting job, or a new open once that ended. */
    function loadPublishedSource() {
        if (presentingLoad || !options.src?.value) {
            return presentingLoad?.job ?? null;
        }
        sourceLoader.cancelPendingOpen();
        return runJob(
            currentJob?.source && !currentJob.abort.signal.aborted ? currentJob : replaceCurrentJob(createPdfSourceJob('open', options)),
            false,
        );
    }

    /**
     * Retires the outgoing document once the views let go of it, outside the
     * lifecycle queue: a load still reading its proxy ends instead of holding
     * the next job. A clear ends even when a view's invalidation fails.
     */
    function invalidateAndCleanup(reason: string, job: IPdfSourceJob, isOutgoing = () => currentJob === job) {
        restorePageMutationGeometryPreview();
        cancelStagedRevisionSwap();
        pendingPreserveVisibleContent = false;
        const invalidation = invalidate(reason);
        runSessionTask(
            () =>
                invalidation.finally(() => {
                    if (isOutgoing()) {
                        cleanup();
                        views.value.forEach((view) => view.clearPresentedDocument());
                    }
                    if (!job.source) {
                        settlePdfSourceJob(job, { status: 'released' });
                    }
                }),
            'Failed to invalidate PDF document session',
        );
        return invalidation;
    }

    function hasLoadedPageGeometryForPath(path: TDocumentRef) {
        return (
            numPages.value > 0 &&
            ((isPathPdfSource(geometrySource.value) && geometrySource.value.path === path) ||
                (inFlightLoad?.plan.preservePageMetrics === true &&
                    isPathPdfSource(inFlightLoad.job.source) &&
                    inFlightLoad.job.source.path === path))
        );
    }

    function isPreservedSamePathAdoption(previous: TPdfSource | null, job: IPdfSourceJob) {
        return (
            job.intent === 'adopt-preserved' &&
            isPathPdfSource(previous) &&
            isPathPdfSource(job.source) &&
            previous.path === job.source.path &&
            hasLoadedPageGeometryForPath(job.source.path)
        );
    }

    /** Takes the source just published; its intent, not the previous source, says whether it opens a new document. */
    function admit(job: IPdfSourceJob) {
        const previousSource = currentJob?.source ?? acceptedSource.value;
        replaceCurrentJob(job);
        sourceLoader.cancelPendingOpen();
        if (!job.source) {
            invalidateAndCleanup('source-cleared', job);
            return job;
        }
        const isReload = job.intent !== 'open';
        const preserveSavedSurface = isPreservedSamePathAdoption(previousSource, job);
        const isSameDocumentRewrite =
            isReload &&
            (pendingPageMutationRevisionSwap !== null || preserveSavedSurface || isRewriteOfSameDocument(previousSource, job.source));
        if (!isReload) {
            cancelStagedRevisionSwap();
        }
        if (!isSameDocumentRewrite) {
            pendingPreserveVisibleContent = false;
        }
        if (!pendingPageMutationRevisionSwap) {
            restorePageMutationGeometryPreview();
        }
        if (views.value.size === 0) {
            // Nothing presents the document: the next view that does loads it,
            // and a new document retires the one it replaces before that view can present it.
            if (!isReload) {
                void invalidate('source-replaced');
                cleanup();
            }
            return job;
        }
        // A new document retires the outgoing proxy as soon as the views let
        // go of it, so a load still reading that proxy ends instead of holding this job.
        const outgoing = pdfDocument.value;
        return runJob(
            job,
            isReload,
            isReload
                ? invalidate('source-replaced', isSameDocumentRewrite)
                : invalidateAndCleanup('source-replaced', job, () => outgoing !== null && pdfDocument.value === outgoing),
            preserveSavedSurface,
        );
    }

    /** No view presents the document any more: release it, as closing its last viewer does. */
    function releaseDocument() {
        if (currentJob) {
            settlePdfSourceJob(currentJob, { status: 'released' });
        }
        documentLoadToken += 1;
        presentingLoad = null;
        pendingPageMutationRevisionSwap = null;
        pendingPreserveVisibleContent = false;
        cleanup();
    }

    // Runs after every view that stopped being active has cancelled its work:
    // release prepared pages only after outstanding renders settle.
    function cleanupInactiveDocumentCaches(document: IPdfDocument | null, transitionGeneration: number) {
        if (
            document === null ||
            document !== pdfDocument.value ||
            transitionGeneration !== residencyTransitionGeneration ||
            isAnyViewActive() ||
            options.isAnySaving?.value === true
        ) {
            return;
        }
        pageCache.cleanupAll();
        if (typeof document.cleanup === 'function') {
            void Promise.resolve(document.cleanup()).catch(() => {});
        }
    }

    // Residency follows the views: a view that stops being active cancels its
    // own work, and the document reclaims its caches once none is active. A
    // view that becomes active again loads a document it lost.
    watch(
        () => [...views.value].map((view) => [view, view.isActive()] as const),
        (entries, previousEntries) => {
            const previous = new Map(previousEntries);
            const deactivated = entries.filter(([view, active]) => !active && previous.get(view) === true).map(([view]) => view);
            const activated = entries.some(([view, active]) => active && previous.get(view) === false);
            if (deactivated.length === 0 && !activated) {
                return;
            }
            const transitionGeneration = ++residencyTransitionGeneration;
            if (deactivated.length > 0) {
                const document = pdfDocument.value;
                runSessionTask(
                    () =>
                        enqueueLifecycleOperation(async () => {
                            await Promise.all(
                                deactivated
                                    .filter((view) => views.value.has(view) && !view.isActive())
                                    .map((view) => view.invalidate('deactivated')),
                            );
                            cleanupInactiveDocumentCaches(document, transitionGeneration);
                        }),
                    'Failed to deactivate PDF document session',
                );
            }
            if (activated && !pdfDocument.value && !isLoading.value) {
                loadPublishedSource();
            }
        },
    );

    async function dispose() {
        if (disposed) {
            return;
        }
        disposed = true;
        for (const view of [...views.value]) {
            await view.dispose();
        }
        releaseDocument();
    }

    onScopeDispose(() => {
        void dispose();
    }, true);

    function normalizePageMutationPreviewPages(pages: readonly number[]) {
        return [
            ...new Set(
                pages
                    .filter((page) => Number.isSafeInteger(page) && page >= 1 && page <= numPages.value)
                    .map((page) => requirePageNumber(page, numPages.value)),
            ),
        ];
    }

    function matchesPageMutationGeometryPreview(pages: readonly number[], rotationDelta: 90 | 180 | 270) {
        const preview = pendingPageMutationGeometryPreview;
        if (!preview || preview.rotationDelta !== rotationDelta || preview.pages.length !== pages.length) {
            return false;
        }
        const previewPages = new Set(preview.pages);
        return pages.every((page) => previewPages.has(page));
    }

    function rotatePageMetric(metric: IPdfPageMetric, rotationDelta: 90 | 180 | 270): IPdfPageMetric | null {
        const currentRotation = metric.rotation ?? 0;
        if (![0, 90, 180, 270].includes(currentRotation)) {
            return null;
        }
        return {
            ...metric,
            ...(rotationDelta === 90 || rotationDelta === 270
                ? {
                      width: metric.height,
                      height: metric.width,
                  }
                : {}),
            rotation: (currentRotation + rotationDelta) % 360,
        };
    }

    // Every view keeps its own reading point through a change of the shared geometry.
    function presentPageRotationGeometry(pages: readonly number[], rotationDelta: 90 | 180 | 270 | null) {
        views.value.forEach((view) => view.presentPageRotationGeometry(pages, rotationDelta));
    }

    function beginPageMutationRotationPreview(pages: readonly number[], rotationDelta: 90 | 180 | 270) {
        if (
            !pdfDocument.value ||
            isLoading.value ||
            numPages.value < 1 ||
            pendingPageMutationRevisionSwap ||
            pendingPageMutationGeometryPreview
        ) {
            return false;
        }
        const normalizedPages = normalizePageMutationPreviewPages(pages);
        if (normalizedPages.length === 0) {
            return false;
        }

        const nextMetrics = cloneSparsePageMetrics(pageMetrics.value);
        const previousMetrics = new Map<number, IPdfPageMetric | undefined>();
        let measuredPageCount = 0;
        for (const pageNumber of normalizedPages) {
            const index = pageNumber - 1;
            const metric = nextMetrics[index];
            previousMetrics.set(pageNumber, metric);
            if (!isValidPageMetric(metric)) {
                continue;
            }
            const rotated = rotatePageMetric(metric, rotationDelta);
            if (!rotated) {
                return false;
            }
            nextMetrics[index] = rotated;
            measuredPageCount += 1;
        }
        if (measuredPageCount === 0) {
            return false;
        }

        pendingPageMutationGeometryPreview = {
            pages: normalizedPages,
            rotationDelta,
            previousMetrics,
            previousBasePageWidth: basePageWidth.value,
            previousBasePageHeight: basePageHeight.value,
        };
        pageMetrics.value = nextMetrics;
        const isAllPagesSelected = normalizedPages.length === numPages.value;
        if (isAllPagesSelected && (rotationDelta === 90 || rotationDelta === 270)) {
            basePageWidth.value = pendingPageMutationGeometryPreview.previousBasePageHeight;
            basePageHeight.value = pendingPageMutationGeometryPreview.previousBasePageWidth;
        } else {
            replaceTrustedBaseMetrics();
        }
        bumpPageMetricsVersion();
        presentPageRotationGeometry(normalizedPages, rotationDelta);
        return true;
    }

    function restorePageMutationGeometryPreview() {
        const preview = pendingPageMutationGeometryPreview;
        if (!preview) {
            return null;
        }
        const restoredMetrics = cloneSparsePageMetrics(pageMetrics.value);
        for (const pageNumber of preview.pages) {
            const previousMetric = preview.previousMetrics.get(pageNumber);
            if (previousMetric) {
                restoredMetrics[pageNumber - 1] = previousMetric;
            } else {
                Reflect.deleteProperty(restoredMetrics, pageNumber - 1);
            }
        }
        pendingPageMutationGeometryPreview = null;
        pageMetrics.value = restoredMetrics;
        basePageWidth.value = preview.previousBasePageWidth;
        basePageHeight.value = preview.previousBasePageHeight;
        bumpPageMetricsVersion();
        return preview.pages;
    }

    function cancelPageMutationRotationPreview() {
        const pages = restorePageMutationGeometryPreview();
        if (!pages) {
            return false;
        }
        presentPageRotationGeometry(pages, null);
        return true;
    }

    /**
     * Stages the revision a page operation wrote, once for all views: the
     * next load of that revision keeps the pages it did not change.
     */
    function stagePageMutationRevisionSwap(
        revision: string,
        pages: readonly number[],
        rotationDelta?: 90 | 180 | 270,
        pageIdentityDelta?: IPageIdentityDelta,
    ) {
        if (pendingPageMutationRevisionSwap?.revision === revision) {
            return true;
        }
        if (revision.length === 0 || pages.length === 0) {
            return false;
        }
        let preservePageMetrics = false;
        if (rotationDelta !== undefined) {
            const normalizedPages = normalizePageMutationPreviewPages(pages);
            const hasOptimisticPreview = matchesPageMutationGeometryPreview(normalizedPages, rotationDelta);
            if (pendingPageMutationGeometryPreview && !hasOptimisticPreview) {
                return false;
            }
            if (hasOptimisticPreview) {
                preservePageMetrics = normalizedPages.every(
                    (page) =>
                        isValidPageMetric(pendingPageMutationGeometryPreview?.previousMetrics.get(page)) &&
                        isValidPageMetric(pageMetrics.value[page - 1]),
                );
                pendingPageMutationGeometryPreview = null;
            } else {
                preservePageMetrics = true;
                const nextMetrics = cloneSparsePageMetrics(pageMetrics.value);
                for (const pageNumberToRotate of pages) {
                    const metric = nextMetrics[pageNumberToRotate - 1];
                    const rotated = isValidPageMetric(metric) ? rotatePageMetric(metric, rotationDelta) : null;
                    if (!rotated) {
                        preservePageMetrics = false;
                        break;
                    }
                    nextMetrics[pageNumberToRotate - 1] = rotated;
                }
                if (preservePageMetrics) {
                    pageMetrics.value = nextMetrics;
                    replaceTrustedBaseMetrics();
                    bumpPageMetricsVersion();
                    presentPageRotationGeometry(pages, rotationDelta);
                }
            }
        }
        pendingPreserveVisibleContent = true;
        pendingPageMutationRevisionSwap = {
            revision,
            invalidatedPages: [...pages],
            ...(rotationDelta === undefined ? {} : { rotationDelta }),
            ...(pageIdentityDelta === undefined ? {} : { pageIdentityDelta }),
            preservePageMetrics,
        };
        return true;
    }

    // What the document and every view of it read alike.
    const sharedDocument = {
        pdfDocument,
        acceptedSource,
        numPages,
        isLoading,
        basePageWidth,
        basePageHeight,
        pageMetrics,
        pageMetricsVersion,
        hasExactPageGeometry,
        getPage: (pageNumber: TPageNumber): Promise<IPdfPage> => pageCache.getPage(pageNumber),
        leasePage: (pageNumber: TPageNumber, retention: TPdfDocumentPageLeaseRetention = 'render-cache') => {
            if (retention === 'transient-background') {
                return pageCache.leaseTransientBackgroundPage(pageNumber);
            }
            if (retention === 'transient-render') {
                return pageCache.leaseTransientRenderPage(pageNumber);
            }
            return pageCache.leasePage(pageNumber);
        },
        ensurePageMetricsInRange,
        beginPageMutationRotationPreview,
        cancelPageMutationRotationPreview,
    };

    /**
     * One viewer's presentation of the document. The viewer's viewport,
     * rendering and annotation sessions receive it as their document: it reads
     * through to the shared proxy and geometry, and owns the view's open
     * surface generation, its transitions and fence, and what it has shown.
     */
    function attachView(viewOptions: IAttachPdfDocumentViewOptions = {}) {
        const surface = viewOptions.chassisAuthority?.openSurface;
        let viewToken = 0;
        let activeOpenSurfaceGeneration = surface?.snapshot.value.generation ?? 0;
        let activeDocumentRevision =
            surface?.snapshot.value.identity?.documentRevision ??
            (options.documentRevisionToken?.value == null ? null : String(options.documentRevisionToken.value));
        let viewPlan: IPdfDocumentLoadPlan = IDLE_PLAN;
        let presentedDocument: IPdfDocument | null = null;
        // The view is loading from the moment it begins presenting a load
        // until the document it presents is in, also when it presents a
        // document that is already open.
        const presenting = shallowRef(false);
        // The page this view read when a page operation staged its revision.
        let stagedRevisionSwapPage: number | null = null;
        const disposables: Array<() => void | Promise<void>> = [];
        let viewDisposed = false;

        function captureFence(): IPdfDocumentFence {
            return {
                loadToken: viewToken,
                documentVersion: getRenderVersion(),
                documentRevision: activeDocumentRevision,
                openSurfaceGeneration: activeOpenSurfaceGeneration,
            };
        }

        function isFenceCurrent(fence: IPdfDocumentFence) {
            const surfaceSnapshot = surface?.snapshot.value;
            return (
                fence.loadToken === viewToken &&
                fence.documentVersion === getRenderVersion() &&
                fence.documentRevision === activeDocumentRevision &&
                fence.openSurfaceGeneration === activeOpenSurfaceGeneration &&
                (surfaceSnapshot === undefined ||
                    (fence.openSurfaceGeneration === surfaceSnapshot.generation &&
                        fence.documentRevision === (surfaceSnapshot.identity?.documentRevision ?? null)))
            );
        }

        function isCurrent(fence: IPdfDocumentFence) {
            return isFenceCurrent(fence) && pdfDocument.value !== null;
        }

        const transitions = createDocumentTransitionChannel<IPdfDocumentFence, IPdfDocumentTransition>(isFenceCurrent);

        function publish(phase: TPdfDocumentPhase, reason: string, fence = captureFence(), isSameDocumentRewrite = false) {
            return transitions.publish({
                phase,
                fence,
                plan: viewPlan,
                reason,
                isSameDocumentRewrite,
            });
        }

        function presentDocument(document: IPdfDocument | null) {
            presentedDocument = document;
            viewOptions.emitDocument?.(document);
        }

        function publishLoadedDocument() {
            if (pdfDocument.value) {
                recordPdfDocumentLoadedRevision(pdfDocument.value, activeDocumentRevision);
            }
            presentDocument(pdfDocument.value);
            viewOptions.emitTotalPages?.(numPages.value);
            commitLoadedOpeningGeometry();
        }

        // The opening surface takes the loaded geometry of the page the open
        // presents, once the page count published has clamped that page; a
        // sparse source measures that page later, in the viewport's ready transition.
        const stopOpeningGeometryWatch = viewOptions.originalDocumentId
            ? watch(
                  () => [
                      viewOptions.chassisAuthority?.openSurface.viewportSession.value.requestedPage,
                      numPages.value,
                      pageMetricsVersion.value,
                      geometrySource.value,
                      surface?.snapshot.value.generation,
                      surface?.snapshot.value.phase,
                      surface?.snapshot.value.identity?.documentId,
                  ],
                  commitLoadedOpeningGeometry,
                  { flush: 'post' },
              )
            : () => {};
        function commitLoadedOpeningGeometry() {
            if (viewDisposed) {
                return;
            }
            const authority = viewOptions.chassisAuthority;
            const identity = surface?.snapshot.value.identity;
            if (!authority || !identity || !viewOptions.originalDocumentId?.value) {
                return;
            }
            const pageNumber = authority.openSurface.viewportSession.value.requestedPage;
            if (pageNumber > numPages.value || !pageMetrics.value[pageNumber - 1]) {
                return;
            }
            commitPdfLoadedOpeningPageGeometry(authority, {
                expectedGeneration: activeOpenSurfaceGeneration,
                documentId: identity.documentId,
                metricSource: geometrySource.value,
                currentSource: options.src?.value ?? null,
                pageNumber: requirePageNumber(pageNumber, numPages.value),
                currentPage: pageNumber,
                pageCount: numPages.value,
                pageMetrics: pageMetrics.value,
            });
        }

        /**
         * The shared open surface belongs to document identity, so the
         * generation that fences every downstream visual commit of this view
         * is claimed here, before any presentation owner reacts to `loading`.
         * Returns false when the view's surface is stale for this load.
         */
        function claimOpenSurfaceGeneration(load: TPdfViewLoad) {
            const stagedPage = stagedRevisionSwapPage;
            stagedRevisionSwapPage = null;
            if (!surface) {
                activeOpenSurfaceGeneration = 0;
                activeDocumentRevision = options.documentRevisionToken?.value == null ? null : String(options.documentRevisionToken.value);
                return true;
            }
            // Join the generation that the host has already opened for this load.
            // The view is created before the host mints its first generation,
            // and a later document can replace the previous generation before the
            // PDF watcher runs. Reusing the view's old generation here would
            // make acquireSource reject the legitimate open and leave the PDF
            // document permanently absent. acquireSource still validates this
            // snapshot synchronously, so an old asynchronous continuation cannot
            // install a competing surface.
            const expectedGeneration = surface.snapshot.value.generation;
            const documentRevision = String(options.documentRevisionToken?.value ?? `load:${String(load.token)}`);
            const documentId =
                surface.snapshot.value.identity?.documentId ?? viewOptions.openSurfaceDocumentId?.() ?? `pdf-open-${String(load.token)}`;
            const stagedRevisionSwap = viewPlan === load.plan ? load.stagedRevisionSwap : null;
            if (stagedRevisionSwap) {
                const didPreserveCommittedSurface =
                    stagedPage !== null &&
                    documentRevision === stagedRevisionSwap.revision &&
                    surface.prepareRevisionSwap(
                        {
                            documentId,
                            documentRevision: stagedRevisionSwap.revision,
                        },
                        stagedPage,
                        stagedRevisionSwap.invalidatedPages,
                    );
                if (!didPreserveCommittedSurface) {
                    // The lifecycle changed between staging and loading (for
                    // example, a close won the race), or this view never
                    // staged the swap. Present a regular reload instead of
                    // carrying a selective plan onto an uncommitted surface.
                    viewPlan = withoutPreservedPresentation(viewPlan);
                }
            } else if (viewPlan === load.plan && load.preserveSavedSurface) {
                const swapPage =
                    viewOptions.currentPage?.value ??
                    (surface.viewportSession ? resolveDocumentViewportCurrentPage(surface.viewportSession.value) : null) ??
                    surface.snapshot.value.committedViewport?.pageNumber ??
                    1;
                const didPreserveCommittedSurface =
                    presentedDocument !== null &&
                    surface.prepareRevisionSwap(
                        {
                            documentId,
                            documentRevision,
                        },
                        swapPage,
                        [],
                    );
                if (!didPreserveCommittedSurface) {
                    viewPlan = withoutPreservedPresentation(viewPlan);
                }
            }
            // The host's provisional identity is the stable logical document
            // id. Paths inside the feature pack may already point at a managed
            // working copy and must only refine the revision, never replace the
            // opening generation.
            activeOpenSurfaceGeneration =
                surface.acquireSource(
                    {
                        documentId,
                        documentRevision,
                    },
                    expectedGeneration,
                ) ?? 0;
            activeDocumentRevision =
                activeOpenSurfaceGeneration === 0 ? null : (surface.snapshot.value.identity?.documentRevision ?? documentRevision);
            // A source that lost its expected surface generation is stale for
            // this view; it keeps the PDF proxy out of its viewport rather than
            // constructing a competing open transaction.
            return activeOpenSurfaceGeneration !== 0;
        }

        async function beginLoad(load: TPdfViewLoad, plan = load.plan) {
            if (viewDisposed) {
                return null;
            }
            const token = ++viewToken;
            viewPlan = plan;
            if (!claimOpenSurfaceGeneration(load)) {
                return null;
            }
            presenting.value = true;
            await publish('loading', viewPlan.isReload ? 'reload' : 'open');
            if (token !== viewToken) {
                return null;
            }
            if (!viewPlan.preserveVisibleContent) {
                presentDocument(null);
            }
            if (!viewPlan.isReload) {
                viewOptions.emitTotalPages?.(0);
            }
            return token;
        }

        function cancelActiveRevisionSwap() {
            if (activeDocumentRevision) {
                surface?.cancelRevisionSwap(activeOpenSurfaceGeneration, activeDocumentRevision);
            }
        }

        async function abortLoad(token: number | null, error: unknown) {
            if (token === null || token !== viewToken) {
                return;
            }
            presenting.value = false;
            if (error) {
                if (presentedDocument !== null) {
                    presentDocument(null);
                    viewOptions.emitTotalPages?.(0);
                }
                viewOptions.emitLoadError?.(error);
            }
            cancelActiveRevisionSwap();
            if (error && viewOptions.chassisAuthority?.source.value?.kind === 'pdf' && pdfDocument.value === null) {
                viewOptions.chassisAuthority.bindSource(null);
            }
            await publish('invalidated', 'load-aborted');
        }

        async function completeLoad(token: number | null, signal?: AbortSignal) {
            if (token === null || token !== viewToken || signal?.aborted) {
                return;
            }
            presenting.value = false;
            const reason = viewPlan.isReload ? 'reload' : 'open';
            const deferPublish = viewPlan.isSelectiveReload && viewPlan.preserveVisibleContent;
            if (!deferPublish) {
                publishLoadedDocument();
            }
            const readyFence = captureFence();
            await publish('ready', reason, readyFence);
            if (token !== viewToken || readyFence.documentVersion !== getRenderVersion() || signal?.aborted) {
                if (signal?.aborted) {
                    cancelActiveRevisionSwap();
                }
                return;
            }
            if (deferPublish) {
                // The viewport's ready transition refreshes invalidated geometry
                // and commits Fit Width before the replacement source can start a
                // raster. Publishing it earlier let the first rotated page paint
                // at the preceding page's scale, followed by a visible jump.
                publishLoadedDocument();
            }
            if (activeDocumentRevision && activeOpenSurfaceGeneration > 0) {
                surface?.completeRevisionSwap(activeOpenSurfaceGeneration, activeDocumentRevision);
            }
            await publish('settled', reason, readyFence);
        }

        async function invalidateView(reason: string, isSameDocumentRewrite = false) {
            const wasPresenting = presenting.value;
            viewToken += 1;
            presenting.value = false;
            if (wasPresenting) {
                cancelActiveRevisionSwap();
            }
            await publish('invalidated', reason, captureFence(), isSameDocumentRewrite);
        }

        /**
         * Presents the document to a viewer that mounted after it was
         * published: the transition channel does not replay readiness, so the
         * view joins the job still loading or presenting, presents an accepted
         * document on its own, or loads the source nothing has opened yet.
         */
        function present() {
            if (viewDisposed || presentingLoad?.views.has(view)) {
                return;
            }
            if (presentingLoad) {
                if (presentingLoad.started && !presentingLoad.job.abort.signal.aborted) {
                    presentingLoad.views.set(view, beginLoad(presentingLoad, IDLE_PLAN));
                }
                return;
            }
            if (isReleased(inFlightLoad?.job.abort.signal)) {
                return;
            }
            const document = pdfDocument.value;
            if (isLoading.value) {
                return;
            }
            if (!document) {
                loadPublishedSource();
            } else if (presentedDocument !== document && !presenting.value) {
                runSessionTask(async () => {
                    await completeLoad(
                        await beginLoad({
                            token: documentLoadToken,
                            plan: IDLE_PLAN,
                            stagedRevisionSwap: null,
                            preserveSavedSurface: false,
                        }),
                    );
                }, 'Failed to present PDF document in a new view');
            }
        }

        async function disposeView() {
            if (viewDisposed) {
                return;
            }
            viewDisposed = true;
            stopOpeningGeometryWatch();
            if (presenting.value) {
                cancelActiveRevisionSwap();
            }
            viewToken += 1;
            const remaining = new Set(views.value);
            remaining.delete(view);
            views.value = remaining;
            presentingLoad?.views.delete(view);
            // Reverse creation order: annotation detaches before rendering, which
            // detaches before viewport, which releases before the document does.
            for (const disposeSession of [...disposables].reverse()) {
                await disposeSession();
            }
            disposables.length = 0;
            transitions.dispose();
            if (disposed) {
                return;
            }
            if (views.value.size === 0) {
                releaseDocument();
            } else if (!isAnyViewActive()) {
                // Behind any deactivation of the remaining views still cancelling its work.
                const document = pdfDocument.value;
                const transitionGeneration = residencyTransitionGeneration;
                runSessionTask(
                    () => enqueueLifecycleOperation(() => cleanupInactiveDocumentCaches(document, transitionGeneration)),
                    'Failed to reclaim PDF document caches',
                );
            }
        }

        const view: IPdfDocumentViewPresenter = {
            isActive: () => viewOptions.isActive?.value ?? true,
            beginLoad(load) {
                // The opening geometry seeds the shared layout before the load
                // reads the source; a rewrite of the same document keeps the
                // geometry measured for it, which the outgoing file would undo.
                const geometry = surface?.snapshot.value.openingPageGeometry;
                if (
                    geometry &&
                    geometry.documentId === viewOptions.originalDocumentId?.value &&
                    geometry.pageNumber === viewOptions.currentPage?.value &&
                    !(load.plan.isReload && pageMetrics.value[geometry.pageNumber - 1])
                ) {
                    seedTrustedPageGeometry({
                        pageNumber: requirePageNumber(geometry.pageNumber, geometry.pageCount),
                        pageCount: geometry.pageCount,
                        pages: geometry.pages ?? undefined,
                    });
                }
                return beginLoad(load);
            },
            abortLoad,
            completeLoad,
            invalidate: invalidateView,
            cancelStagedRevisionSwap(revision) {
                surface?.cancelRevisionSwap(activeOpenSurfaceGeneration, revision);
                stagedRevisionSwapPage = null;
            },
            clearPresentedDocument(document) {
                if (document && presentedDocument !== document) {
                    return;
                }
                presentDocument(null);
                if (document) {
                    viewOptions.emitTotalPages?.(0);
                }
            },
            present,
            presentPageRotationGeometry: (pages, rotationDelta) => viewOptions.onPageRotationGeometry?.(pages, rotationDelta),
            dispose: disposeView,
        };
        views.value = new Set(views.value).add(view);

        if (getCurrentInstance()) {
            onMounted(present);
        }
        onScopeDispose(() => {
            void disposeView();
        }, true);

        return {
            ...sharedDocument,
            get rasterScheduler(): IPdfPageRasterScheduler | null {
                return activeRasterScheduler;
            },
            get openSurfaceGeneration() {
                return activeOpenSurfaceGeneration;
            },
            get openSurfaceRevision() {
                return activeDocumentRevision ?? '';
            },
            /** The document loads or this view is still presenting it. */
            isViewLoading: computed(() => Boolean(options.src?.value) && (isLoading.value || presenting.value)),
            captureFence,
            isCurrent,
            subscribe(subscriber: TPdfDocumentTransitionSubscriber) {
                return transitions.subscribe(subscriber);
            },
            registerDisposable(disposeSession: () => void | Promise<void>) {
                disposables.push(disposeSession);
            },
            present,
            dispose: disposeView,
            /**
             * A page this view no longer shows gives its proxy back, unless
             * another view still shows it.
             */
            evictPage(pageNumber: TPageNumber) {
                const shownElsewhere =
                    activeRasterScheduler?.snapshot().residentPages.some((resident) => resident.pageNumber === pageNumber) ?? false;
                if (!shownElsewhere) {
                    pageCache.evictPage(pageNumber);
                }
            },
            /** Resolves when the current source job has ended; throws its load failure. */
            waitForLoadSettled: async () => {
                const outcome = await currentJob?.finished;
                if (outcome?.status === 'failed') {
                    throw outcome.error instanceof Error ? outcome.error : new Error(getErrorMessage(outcome.error));
                }
            },
            preserveNextReloadVisibleContent(shouldPreserve: boolean) {
                pendingPreserveVisibleContent = shouldPreserve;
            },
            preparePageMutationRevisionSwap(
                revision: string,
                pages: readonly number[],
                pageNumber: number,
                rotationDelta?: 90 | 180 | 270,
                pageIdentityDelta?: IPageIdentityDelta,
            ) {
                if (
                    !surface ||
                    surface.snapshot.value.phase !== 'ready' ||
                    !Number.isSafeInteger(pageNumber) ||
                    pageNumber < 1 ||
                    !stagePageMutationRevisionSwap(revision, pages, rotationDelta, pageIdentityDelta)
                ) {
                    return false;
                }
                stagedRevisionSwapPage = pageNumber;
                return true;
            },
            /**
             * Moves a reading anchor taken before a staged page mutation to that
             * page's number after it. The mutation belongs to the document, so a
             * view that could not stage its own swap is moved too. A removed page
             * reads the page this view staged, or the nearest one that remains.
             */
            carryAnchorThroughPageMutation<TAnchor extends { page: number }>(anchor: TAnchor | null): TAnchor | null {
                const delta = pendingPageMutationRevisionSwap?.pageIdentityDelta;
                if (!anchor || !delta) {
                    return anchor;
                }
                const page = mapPageNumberThroughPageIdentityDelta(delta, requirePageNumber(anchor.page));
                return {
                    ...anchor,
                    page:
                        page ??
                        stagedRevisionSwapPage ??
                        Math.max(1, Math.min(anchor.page, getPageIdentityDeltaNextPageCount(delta) ?? anchor.page)),
                };
            },
            get activeLoadPlan() {
                return viewPlan;
            },
            get pendingPageMutationRevisionSwap() {
                return pendingPageMutationRevisionSwap;
            },
        };
    }

    function matchesPreviewBorrowSource(sourcePath: string, documentRevision: string): boolean {
        const accepted = acceptedSource.value;
        if (isPathPdfSource(accepted)) {
            if (accepted.path !== sourcePath) {
                return false;
            }
            if (accepted.revision && accepted.revision !== documentRevision) {
                return false;
            }
        } else if (options.workingCopyPath?.value !== sourcePath) {
            return false;
        }
        const sessionRevision = options.documentRevisionToken?.value;
        if (sessionRevision && sessionRevision !== documentRevision) {
            return false;
        }
        return true;
    }

    async function waitForPreviewBorrowDocument(signal: AbortSignal): Promise<void> {
        if (disposed) {
            throw createStalePdfDocumentError('PDF document session is disposed');
        }
        if (pdfDocument.value !== null && (loadState.value.status === 'loading' || loadState.value.status === 'ready')) {
            return;
        }
        if (loadState.value.status === 'failed' || (loadState.value.status === 'idle' && currentJob === null)) {
            throw createStalePdfDocumentError('PDF document is not loaded for preview borrow');
        }
        await new Promise<void>((resolve, reject) => {
            if (signal.aborted) {
                reject(signal.reason instanceof Error ? signal.reason : new DOMException('Preview page borrow aborted', 'AbortError'));
                return;
            }
            let done = false;
            let stopWatch: (() => void) | null = null;
            let trackedJob: IPdfSourceJob | null = null;
            const cleanupWait = () => {
                done = true;
                signal.removeEventListener('abort', onAbort);
                stopWatch?.();
                stopWatch = null;
            };
            const failStale = () => {
                if (done) {
                    return;
                }
                cleanupWait();
                reject(createStalePdfDocumentError('PDF document load did not become ready for preview borrow'));
            };
            const succeed = () => {
                if (done) {
                    return;
                }
                cleanupWait();
                resolve();
            };
            const observeJob = (job: IPdfSourceJob | null) => {
                if (done || job === null || job === trackedJob) {
                    return;
                }
                trackedJob = job;
                void job.finished.then(() => {
                    if (done) {
                        return;
                    }
                    const state = loadState.value;
                    if ((state.status === 'loading' || state.status === 'ready') && state.document !== null) {
                        succeed();
                        return;
                    }
                    const nextJob = currentJob;
                    if (
                        !disposed &&
                        state.status !== 'failed' &&
                        nextJob !== null &&
                        nextJob !== job &&
                        nextJob.source &&
                        !nextJob.abort.signal.aborted
                    ) {
                        observeJob(nextJob);
                        return;
                    }
                    failStale();
                });
            };
            const onAbort = () => {
                if (done) {
                    return;
                }
                cleanupWait();
                reject(signal.reason instanceof Error ? signal.reason : new DOMException('Preview page borrow aborted', 'AbortError'));
            };
            signal.addEventListener('abort', onAbort, { once: true });
            stopWatch = watch(
                loadState,
                (state) => {
                    if (done) {
                        return;
                    }
                    if (disposed || state.status === 'failed' || (state.status === 'idle' && currentJob === null)) {
                        failStale();
                        return;
                    }
                    if ((state.status === 'loading' || state.status === 'ready') && state.document !== null) {
                        succeed();
                        return;
                    }
                    observeJob(currentJob);
                },
                { immediate: true },
            );
            if (done) {
                stopWatch();
                stopWatch = null;
                return;
            }
            observeJob(currentJob);
        });
    }

    async function borrowActivePageForPreview(
        sourcePath: string,
        documentRevision: string,
        pageNumber: number,
        signal: AbortSignal,
    ): Promise<{
        readonly pdfDocument: IPdfDocument;
        readonly page: IPdfPage;
        readonly isCurrent: () => boolean;
        release(): void;
    }> {
        signal.throwIfAborted();
        await waitForPreviewBorrowDocument(signal);
        signal.throwIfAborted();
        const document = pdfDocument.value;
        const version = getRenderVersion();
        if (disposed || document === null || !matchesPreviewBorrowSource(sourcePath, documentRevision)) {
            throw createStalePdfDocumentError('PDF document session does not match requested preview revision');
        }
        const validatedPage = requirePageNumber(pageNumber, document.numPages);
        const lease = await pageCache.leaseTransientBackgroundPage(validatedPage, signal);
        if (
            disposed ||
            signal.aborted ||
            version !== getRenderVersion() ||
            pdfDocument.value !== document ||
            !matchesPreviewBorrowSource(sourcePath, documentRevision)
        ) {
            lease.release();
            throw createStalePdfDocumentError('Borrowed PDF page became stale before use');
        }
        return {
            pdfDocument: document,
            page: lease.page,
            isCurrent: () =>
                !disposed &&
                version === getRenderVersion() &&
                pdfDocument.value === document &&
                matchesPreviewBorrowSource(sourcePath, documentRevision),
            release: () => {
                lease.release();
            },
        };
    }

    return {
        ...sharedDocument,
        loadState,
        document: pdfDocument,
        loadError,
        get rasterScheduler(): IPdfPageRasterScheduler | null {
            return activeRasterScheduler;
        },
        seedTrustedPageGeometry,
        loadPdf,
        admit,
        loadPublishedSource,
        invalidate,
        dispose,
        cleanup,
        borrowActivePageForPreview,
        get activeLoadPlan() {
            return activePlan;
        },
        get pendingPageMutationRevisionSwap() {
            return pendingPageMutationRevisionSwap;
        },
        get currentJob() {
            return currentJob;
        },
        attachView,
    };
};

export type TPdfDocumentSession = ReturnType<typeof createPdfDocumentSession>;
/** What a viewer's sessions receive as their document: one view of the shared session. */
export type TPdfDocumentView = ReturnType<TPdfDocumentSession['attachView']>;
