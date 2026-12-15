import * as v from 'valibot';
import { isAbortError } from '@contracts/isAbortError';
import { narrowScanCleanupPreviewRequestToPage } from '@contracts/scan-cleanup/narrowScanCleanupPreviewRequestToPage';
import { getErrorMessage } from '@app/utils/error';
import {
    SCAN_CLEANUP_ERROR_ENVELOPE_SCHEMA,
    resolveScanCleanupEffectiveOutputMode,
    type IScanCleanupOptions,
    type IScanCleanupPagePlanEvidence,
    type IScanCleanupPlacementAnchorCalibration,
    type IScanCleanupPlacementAnchorSummary,
    type IScanCleanupRawPreviewEvent,
    type IScanCleanupRawPreviewResult,
    type IScanCleanupPreviewRequest,
    type IScanCleanupPreviewResult,
    type TScanCleanupErrorCode,
    type TScanCleanupPreviewWireResult,
} from '@contracts/scan-cleanup/electronApiScanCleanup';
import { findSerializableErrorEnvelope, SERIALIZABLE_ERROR_PREFIX } from '@contracts/serializableError';
import type { TDocumentRef } from '@contracts/documentRef';
import { createRequestId, type TRequestId } from '@contracts/shared';
import { requirePageNumber } from '@contracts/pageNumbers';
import { useTimeoutFn } from '@vueuse/core';
import { scanCleanupDocumentCanvasSignature } from '@evb/scan-cleanup/core/policy/documentCanvas';
import type { TScanCleanupPlacementAnchorsByPage } from '@evb/scan-cleanup/core/policy/scanCleanupPagePolicy';
import { attachScanCleanupPageOverrideDefaults, getScanCleanupPageOverride } from '@contracts/scan-cleanup/scanCleanupPageOverrides';
import {
    scanCleanupMatchedCanvasOverridesSignature,
    toScanCleanupLayoutByPage,
    usesScanCleanupInkAlignment,
} from '@evb/scan-cleanup/core/policy/scanCleanupPagePolicy';
import type { ComputedRef, Ref } from 'vue';
import { isScanCleanupLifecycleIdentityPromotion } from '@app/modules/scan-cleanup/runtime/scanCleanupDetectionSessionCache';
import type { IScanCleanupPreviewPageEvidence } from '@app/modules/scan-cleanup/composables/useScanCleanupDetectionSession';
import {
    createScanCleanupDetailTileCacheKey,
    createScanCleanupPreviewCache,
    createScanCleanupPreviewCacheKey,
    SCAN_CLEANUP_PREVIEW_CACHE_KEY_SEPARATOR,
} from '@app/modules/scan-cleanup/runtime/createScanCleanupPreviewCache';
import { toPlainScanCleanupOptions } from '@contracts/scan-cleanup/scanCleanupSettings';
import { registerDesktopScanCleanupPdfPageBorrow, type IScanCleanupPdfPageBorrow } from '@app/utils/desktopScanCleanupPdfPageBorrow';
import { getScanCleanupCapability } from '@app/utils/getScanCleanupCapability';
import { toBridgeSafeScanCleanupPayload } from '@app/modules/scan-cleanup/runtime/toBridgeSafeScanCleanupPayload';
import { formatScanCleanupErrorByCode } from '@app/modules/scan-cleanup/runtime/formatScanCleanupErrorMessage';
import {
    createScanCleanupNaturalPageOrder,
    type TScanCleanupOrderedPages,
    type TScanCleanupSelectionIntent,
} from '@app/modules/scan-cleanup/runtime/resolveScanCleanupSelection';

type TScanCleanupLayoutClassification = IScanCleanupPreviewResult['pageMetadata']['layoutClassification'];

interface ICancelPreviewTarget {
    readonly sourcePdfPath: TDocumentRef;
    readonly documentRevision: string;
}

/**
 * Longer than the ~400-500 ms cadence of a rail flick measured in the user's
 * recording, so a burst of navigations coalesces into the page it ends on,
 * and only ever applied while a preview is already rendering.
 */
const SCAN_CLEANUP_PREVIEW_BURST_DEBOUNCE_MS = 600;
const PREVIEW_METADATA_PAGE_CACHE_LIMIT = 256;

/** What a failed preview tells the user, and the code it failed with. */
export interface IScanCleanupPreviewFailure {
    message: string;
    code: TScanCleanupErrorCode;
}

interface IUseScanCleanupPreviewSessionOptions {
    active: () => boolean;
    holdSameKeyRebuild?: (() => boolean) | undefined;
    authoritativeLayoutByPage: ComputedRef<ReadonlyMap<number, TScanCleanupLayoutClassification>>;
    detectionPending?: Readonly<Ref<boolean>>;
    documentCanvasSignature: Readonly<Ref<string>>;
    /** Per-page detection evidence read lazily for cache keys and preview requests. */
    getPreviewPageEvidence: (pageNumber: number) => IScanCleanupPreviewPageEvidence | undefined;
    documentRevision: ComputedRef<string>;
    initialViewMode?: 'original' | 'cleaned' | undefined;
    layoutDetectionComplete: ComputedRef<boolean>;
    lifecycleDocumentKey: ComputedRef<string | null>;
    ownerId: string;
    /** A retained result store makes the main-process calibration the authority. */
    detectionResultStoreId?: Readonly<Ref<string | null>>;
    /** Per-page crop/plan evidence for small documents without a retained store. */
    pagePlanEvidenceByPage?: Readonly<Ref<Record<string, IScanCleanupPagePlanEvidence> | undefined>>;
    placementAnchorSummary?: Readonly<Ref<IScanCleanupPlacementAnchorSummary | null>>;
    placementAnchorCalibrationPending?: Readonly<Ref<boolean>>;
    placementAnchorsByPage: ComputedRef<TScanCleanupPlacementAnchorsByPage>;
    resolvePlacementAnchorsForPage?: (pageNumber: number) => Promise<IScanCleanupPlacementAnchorCalibration | undefined>;
    pdfPageBorrow?: (() => IScanCleanupPdfPageBorrow | null | undefined) | undefined;
    previewPage: Ref<number>;
    resolvedOptions?: ComputedRef<IScanCleanupOptions>;
    sourceSha256?: ComputedRef<string | null>;
    selectPage: (page: number, intent: TScanCleanupSelectionIntent, orderedPages: TScanCleanupOrderedPages) => void;
    settings: IScanCleanupOptions;
    sourcePath: ComputedRef<TDocumentRef | null>;
    totalPages: ComputedRef<number>;
}

export { createScanCleanupDetailTileCacheKey, createScanCleanupPreviewCacheKey };

/**
 * The cleaned preview the session publishes: a result together with the key it
 * was rendered for. Replaced whole, so a reader never pairs a result with
 * another request's key.
 */
export interface IScanCleanupPreviewFrame {
    readonly key: string;
    /** Changes only for a user, page or lifecycle transition, not a detection replan. */
    readonly presentationKey: string;
    readonly result: IScanCleanupPreviewResult;
}

function isCanceledPreview(value: TScanCleanupPreviewWireResult): value is Extract<TScanCleanupPreviewWireResult, { canceled: true }> {
    return value.canceled === true;
}

function carriesRaster(value: TScanCleanupPreviewWireResult): value is IScanCleanupPreviewResult {
    return !isCanceledPreview(value) && value.rawImageData !== undefined;
}

export const useScanCleanupPreviewSession = (options: IUseScanCleanupPreviewSessionOptions) => {
    attachScanCleanupPageOverrideDefaults(
        options.settings.pageOverrides,
        options.settings.pageOverrideDefaults,
        options.settings.marginsMm,
    );
    const detected = (pageNumber: number) => options.getPreviewPageEvidence(pageNumber);
    const i18n = useTypedI18n();
    const { t } = i18n;
    const frame = shallowRef<IScanCleanupPreviewFrame | null>(null);
    const result = computed(() => frame.value?.result ?? null);
    const rawResult = shallowRef<IScanCleanupRawPreviewResult | null>(null);
    // A detail tile and the base preview it refines are one value: the tile is
    // dropped whenever its source key stops being the displayed one.
    const detail = shallowRef<{
        result: IScanCleanupPreviewResult;
        sourceKey: string;
    } | null>(null);
    const detailResult = computed(() => detail.value?.result ?? null);
    const detailLoading = ref(false);
    // The failed detail demand for the viewport on screen; the base stays
    // usable. Any newer demand, viewport or base clears it.
    const detailError = shallowRef<IScanCleanupPreviewFailure | null>(null);
    const loading = ref(false);
    const error = ref('');
    const errorCode = ref<TScanCleanupErrorCode | null>(null);
    const viewMode = ref<'original' | 'cleaned'>(options.initialViewMode ?? 'cleaned');
    const cache = createScanCleanupPreviewCache();
    const detailSourceCache = createScanCleanupPreviewCache({
        maxEntries: 4,
        maxBytes: 48 * 1024 * 1024,
    });
    const resolvedPlacementAnchorsByPage = new Map<
        number,
        {
            calibrationIdentity: string;
            anchors: IScanCleanupPreviewRequest['placementAnchors'] | undefined;
        }
    >();
    // Map order is retention order.
    const metadataByPage = shallowReactive(new Map<number, IScanCleanupPreviewResult['pageMetadata']>());
    let sequence = 0;
    let detailSequence = 0;
    // The base key a `staleBase` answer already rebuilt once. It outlives the
    // rebuild on purpose: a second stale answer for the same key keeps the base
    // without a detail instead of rebuilding forever.
    let staleBaseRebuiltFor: string | null = null;
    // A detail request can rediscover a cached page whose engine base was
    // evicted. Keep its valid pixels and edit controls together until the
    // gesture finishes; changing even the session key would unmount them.
    const detailRebuild = shallowRef<{
        previous: IScanCleanupPreviewFrame;
        replacement: IScanCleanupPreviewResult;
        requestSequence: number;
    } | null>(null);
    // The base preview admission: each schedule passes its request and delay.
    let previewRequestDelayMs = 0;
    const previewRequest = useTimeoutFn(
        (sendRequest: () => void) => sendRequest(),
        () => previewRequestDelayMs,
        { immediate: false },
    );
    let scheduledPage: number | null = null;
    let scheduledKey: string | null = null;
    // A real source/revision lifecycle change retires this generation. A
    // guarded path-to-SHA identity promotion leaves it untouched so retained
    // rasters and in-flight preview work remain valid.
    const lifecycleGeneration = ref(0);
    let userPresentationGeneration = 0;
    let activeVisibleRequestId: TRequestId | null = null;
    // Keep the bounded in-flight window keyed by request. A page can have two
    // requests in flight when a navigation returns to it, so an array of page
    // numbers would remove the wrong entry when the older one settles last.
    const inFlightPreviewPages = new Map<TRequestId, number>();
    const inFlightPreviewRequestIds = new Set<TRequestId>();
    let lastCancelTarget: ICancelPreviewTarget | null = options.sourcePath.value
        ? {
              sourcePdfPath: options.sourcePath.value,
              documentRevision: options.documentRevision.value,
          }
        : null;
    let pendingCancelPromise: Promise<void> = Promise.resolve();
    // A base preview pushes its page's raster the moment it exists and leaves
    // it out of the result it resolves with, so the bytes cross once.
    const streamedRawByRequest = new Map<TRequestId, IScanCleanupRawPreviewEvent>();
    const STREAMED_RAW_PAGES_MAX = 4;

    function retainedRawForPage(pageNumber: number) {
        return [...streamedRawByRequest.values()].reverse().find((raw) => raw.pageNumber === pageNumber);
    }

    function trimStreamedRaw() {
        while (streamedRawByRequest.size > STREAMED_RAW_PAGES_MAX) {
            const evictable = [...streamedRawByRequest.keys()].find(
                (requestId) => !inFlightPreviewRequestIds.has(requestId) && requestId !== activeVisibleRequestId,
            );
            if (evictable === undefined) {
                break;
            }
            streamedRawByRequest.delete(evictable);
        }
    }

    function retainPageMetadata(pageNumber: number, metadata: IScanCleanupPreviewResult['pageMetadata']) {
        metadataByPage.delete(pageNumber);
        metadataByPage.set(pageNumber, metadata);
        for (const oldest of metadataByPage.keys()) {
            if (metadataByPage.size <= PREVIEW_METADATA_PAGE_CACHE_LIMIT) {
                break;
            }
            metadataByPage.delete(oldest);
        }
    }

    const totalPages = computed(() => rawResult.value?.totalPages ?? result.value?.totalPages ?? Math.max(1, options.totalPages.value));
    const resolvedOptions = options.resolvedOptions ?? computed(() => toPlainScanCleanupOptions(options.settings));
    const resultCurrent = computed(() => frame.value !== null && frame.value.key === cacheKey());
    const resultPresentationKey = computed(() => frame.value?.presentationKey ?? '');

    function showFrame(key: string, previewResult: IScanCleanupPreviewResult) {
        frame.value = {
            key,
            presentationKey: presentationKey(key),
            result: previewResult,
        };
        if (rawResult.value?.pageNumber !== previewResult.pageNumber) {
            rawResult.value = previewResult;
        }
    }
    const classificationDiffersByPage = computed<ReadonlyMap<number, boolean>>(() => {
        const differences = new Map<number, boolean>();
        for (const [pageNumber, metadata] of metadataByPage) {
            const authoritative = options.authoritativeLayoutByPage.value.get(pageNumber);
            if (authoritative !== undefined && authoritative !== metadata.layoutClassification) {
                differences.set(pageNumber, true);
            }
        }
        return differences;
    });

    function enqueueCancelPreview(target: ICancelPreviewTarget, invalidateRawCache: boolean): Promise<void> {
        const capability = getScanCleanupCapability();
        if (!capability) {
            return Promise.resolve();
        }
        const cancellation = capability
            .cancelPreview({
                sourcePdfPath: target.sourcePdfPath,
                ownerId: options.ownerId,
                documentRevision: target.documentRevision,
                invalidateRawCache,
            })
            .then(
                () => undefined,
                () => undefined,
            );
        pendingCancelPromise = pendingCancelPromise.then(
            () => cancellation,
            () => cancellation,
        );
        return pendingCancelPromise;
    }

    function acceptStreamedRaw(raw: IScanCleanupRawPreviewEvent) {
        if (raw.ownerId !== options.ownerId || raw.documentRevision !== options.documentRevision.value) {
            return;
        }
        // Owner and revision survive a cancel; only a request still in flight
        // may stream a raster, so an event already queued when cancel() retired
        // the request IDs cannot resurrect the cleared preview.
        if (!inFlightPreviewRequestIds.has(raw.requestId)) {
            return;
        }
        streamedRawByRequest.delete(raw.requestId);
        streamedRawByRequest.set(raw.requestId, raw);
        trimStreamedRaw();
        // The raw page is shown while its cleanup runs, so it becomes the
        // displayed raster as soon as it lands — but only for the page the user
        // is actually on. A prefetched neighbour just waits for its result.
        if (raw.pageNumber === options.previewPage.value) {
            rawResult.value = raw;
        }
    }

    /**
     * Puts the streamed raster back on the result it was rendered from. A
     * detail tile reuses the already-held base raster locally. A cancelled
     * request has no result at all and answers with null.
     */
    function withStreamedRaw(previewResult: TScanCleanupPreviewWireResult, requestId: TRequestId): IScanCleanupPreviewResult | null {
        if (isCanceledPreview(previewResult)) {
            return null;
        }
        if (carriesRaster(previewResult)) {
            return previewResult;
        }
        // Detail tiles no longer echo the raw PNG. The page number is the
        // inexpensive identity tying them to the base raster already held by
        // this session; revision ownership was checked when that raster event
        // was accepted.
        const heldBase =
            rawResult.value?.pageNumber === previewResult.pageNumber
                ? rawResult.value
                : result.value?.pageNumber === previewResult.pageNumber
                  ? result.value
                  : undefined;
        const streamed =
            streamedRawByRequest.get(previewResult.requestId ?? requestId) ?? retainedRawForPage(previewResult.pageNumber) ?? heldBase;
        if (!streamed) {
            throw new Error('Scan cleanup preview arrived without its page raster');
        }
        return {
            ...previewResult,
            rawImageData: streamed.rawImageData,
        };
    }

    function cacheKey(
        pageNumber = options.previewPage.value,
        previewOptions = resolvedOptions.value,
        previewSourcePath = options.sourcePath.value,
        resolvedPlacementAnchors: IScanCleanupPreviewRequest['placementAnchors'] | null = null,
        coalesceDocumentGeometry = false,
    ) {
        const authoritativeLayout = options.authoritativeLayoutByPage.value.get(pageNumber) ?? null;
        return (
            createScanCleanupPreviewCacheKey(
                pageNumber,
                previewOptions,
                previewSourcePath,
                options.documentRevision.value,
                detected(pageNumber)?.documentPrior ?? null,
                coalesceDocumentGeometry ? 'provisional' : options.documentCanvasSignature.value,
                matchedCanvasOverridesSignature.value,
                resolveOutputModeRecommendation(pageNumber) ?? null,
                resolveSoftAlphaForegroundRecommendation(pageNumber) ?? null,
                authoritativeLayout,
                detected(pageNumber)?.pagePlanEvidence ?? null,
                options.layoutDetectionComplete.value,
                coalesceDocumentGeometry ? null : (resolvedPlacementAnchors ?? placementAnchorsFor(pageNumber) ?? null),
                options.detectionResultStoreId?.value ?? null,
            ) + `${SCAN_CLEANUP_PREVIEW_CACHE_KEY_SEPARATOR}lifecycle:${String(lifecycleGeneration.value)}`
        );
    }

    function placementAnchorCalibrationIdentity(summary: IScanCleanupPlacementAnchorSummary) {
        return JSON.stringify(summary.identity);
    }

    function retainResolvedPlacementAnchors(
        pageNumber: number,
        summary: IScanCleanupPlacementAnchorSummary,
        anchors: IScanCleanupPreviewRequest['placementAnchors'] | undefined,
    ) {
        resolvedPlacementAnchorsByPage.delete(pageNumber);
        resolvedPlacementAnchorsByPage.set(pageNumber, {
            calibrationIdentity: placementAnchorCalibrationIdentity(summary),
            anchors: anchors !== undefined && Object.keys(anchors).length > 0 ? anchors : undefined,
        });
        while (resolvedPlacementAnchorsByPage.size > PREVIEW_METADATA_PAGE_CACHE_LIMIT) {
            const oldest = resolvedPlacementAnchorsByPage.keys().next().value;
            if (oldest === undefined) {
                break;
            }
            resolvedPlacementAnchorsByPage.delete(oldest);
        }
    }

    function placementAnchorsFor(pageNumber: number) {
        const summary = options.placementAnchorSummary?.value ?? null;
        const resolved = summary === null ? undefined : resolvedPlacementAnchorsByPage.get(pageNumber);
        if (resolved !== undefined && summary !== null && resolved.calibrationIdentity === placementAnchorCalibrationIdentity(summary)) {
            return resolved.anchors;
        }
        // A retained result store places pages from the main-process
        // calibration; while that is missing (pending or failed) the renderer's
        // map covers only its retained window and must not stand in for it.
        // Without a store, the run sends the renderer's map, so the preview
        // shows that map too, whether or not a summary was built.
        if (summary === null && (options.detectionResultStoreId?.value ?? null) !== null && usesScanCleanupInkAlignment(options.settings)) {
            return undefined;
        }
        const anchors = options.placementAnchorsByPage.value.get(pageNumber);
        return anchors !== undefined && Object.keys(anchors).length > 0 ? anchors : undefined;
    }

    function presentationKey(key: string) {
        const [identity = key, validity = '{}'] = key.split(SCAN_CLEANUP_PREVIEW_CACHE_KEY_SEPARATOR);
        // Another page's override is the user's edit too: the frame redrawn for
        // it is a new presentation, not a replan the pane may keep pinned.
        const { canvasOverrides } = v.parse(
            v.object({
                canvasOverrides: v.optional(v.string(), ''),
            }),
            JSON.parse(validity),
        );
        return (
            `${identity}${SCAN_CLEANUP_PREVIEW_CACHE_KEY_SEPARATOR}canvas:${canvasOverrides}` +
            SCAN_CLEANUP_PREVIEW_CACHE_KEY_SEPARATOR +
            `lifecycle:${String(lifecycleGeneration.value)}` +
            `${SCAN_CLEANUP_PREVIEW_CACHE_KEY_SEPARATOR}user:${String(userPresentationGeneration)}`
        );
    }

    // The layouts the main process measures the matched canvas from. They are
    // the renderer's own view of the document — the detection the user watched
    // run, plus their manual layout choices — so the preview it draws and the
    // run it starts are measured against the same document.
    //
    // Derived once per change of that view rather than once per request: every
    // preview and prefetch candidate in a burst reads the same record.
    const layoutByPage = computed(() => toScanCleanupLayoutByPage(options.authoritativeLayoutByPage.value));
    // The other half of what the canvas is measured from: the page overrides of
    // the whole document, which a single page's cache key cannot see. Derived
    // once per settings change for the same reason — a burst reads it, it does
    // not recompute it.
    const matchedCanvasOverridesSignature = computed(() =>
        scanCleanupMatchedCanvasOverridesSignature(
            options.settings.pageOverrides,
            options.settings.pageOverrideDefaults,
            options.settings.marginsMm,
        ),
    );

    function resolveOutputModeRecommendation(pageNumber: number) {
        const pageOverride = getScanCleanupPageOverride(
            options.settings.pageOverrides,
            requirePageNumber(pageNumber),
            options.settings.pageOverrideDefaults,
            options.settings.marginsMm,
        );
        if (
            options.settings.preserveOriginalQuality ||
            options.settings.outputMode !== 'auto' ||
            pageOverride.outputModeOverride !== undefined
        ) {
            return undefined;
        }
        return resolveScanCleanupEffectiveOutputMode({
            options: options.settings,
            pageOverride,
            detectedOutputMode: detected(pageNumber)?.recommendedOutputMode,
        });
    }

    function resolveSoftAlphaForegroundRecommendation(pageNumber: number) {
        return resolveOutputModeRecommendation(pageNumber) === 'mixed'
            ? detected(pageNumber)?.softAlphaForegroundRecommendation
            : undefined;
    }

    function requiresAuthoritativePlacement(previewOptions: IScanCleanupOptions, key: string) {
        return (
            options.resolvePlacementAnchorsForPage !== undefined &&
            usesScanCleanupInkAlignment(previewOptions) &&
            (options.placementAnchorCalibrationPending?.value === true ||
                (options.placementAnchorSummary?.value !== null && options.placementAnchorSummary?.value !== undefined && !cache.has(key)))
        );
    }

    function placementCalibrationIsPending(previewOptions: IScanCleanupOptions) {
        return (
            options.resolvePlacementAnchorsForPage !== undefined &&
            options.placementAnchorSummary?.value === null &&
            options.placementAnchorCalibrationPending?.value === true &&
            usesScanCleanupInkAlignment(previewOptions)
        );
    }

    function nextRequestId() {
        // The request ID only correlates streamed/raw responses. Keep it opaque
        // and fixed-size instead of embedding the potentially large cache key.
        return createRequestId('scan-cleanup-preview');
    }

    /**
     * One page's preview request: the settings, plus what detection and the
     * document plan know about the page now. Read when the request is sent, as
     * the cache key it is stored under is, so the two never disagree.
     */
    function pageRequest(
        requestId: TRequestId,
        pageNumber: number,
        previewOptions: IScanCleanupOptions,
        previewSourcePath: TDocumentRef,
        placementAnchors: IScanCleanupPreviewRequest['placementAnchors'] | undefined,
    ): IScanCleanupPreviewRequest {
        const documentPrior = detected(pageNumber)?.documentPrior ?? undefined;
        const outputModeRecommendation = resolveOutputModeRecommendation(pageNumber);
        const softAlphaForegroundRecommendation = resolveSoftAlphaForegroundRecommendation(pageNumber);
        const pagePlanEvidence = detected(pageNumber)?.pagePlanEvidence;
        // The store owns every leaf's page view and layout for the matched
        // canvas, as it does for export; plan evidence only matters cropped.
        const detectionResultStoreId = previewOptions.matchPageSize ? (options.detectionResultStoreId?.value ?? undefined) : undefined;
        const pagePlanEvidenceByPage =
            previewOptions.matchPageSize && previewOptions.crop && detectionResultStoreId === undefined
                ? options.pagePlanEvidenceByPage?.value
                : undefined;
        return {
            requestId,
            sourcePdfPath: previewSourcePath,
            ownerId: options.ownerId,
            documentRevision: options.documentRevision.value,
            pageNumber: requirePageNumber(pageNumber),
            options: previewOptions,
            ...(documentPrior === undefined ? {} : { documentPrior }),
            ...(outputModeRecommendation === undefined ? {} : { outputModeRecommendation }),
            ...(softAlphaForegroundRecommendation === undefined ? {} : { softAlphaForegroundRecommendation }),
            ...(pagePlanEvidence === undefined ? {} : { pagePlanEvidence }),
            ...(placementAnchors === undefined ? {} : { placementAnchors }),
            ...(detectionResultStoreId === undefined ? {} : { detectionResultStoreId }),
            ...(pagePlanEvidenceByPage === undefined ? {} : { pagePlanEvidenceByPage }),
            layoutDetectionComplete: options.layoutDetectionComplete.value,
            layoutByPage: layoutByPage.value,
        };
    }

    /**
     * Fetches one page's anchors from the main-process calibration. False when
     * the calibration moved while they were being resolved.
     */
    async function retainStorePlacementAnchors(pageNumber: number) {
        const resolved = await options.resolvePlacementAnchorsForPage?.(pageNumber);
        if (resolved === undefined) {
            return true;
        }
        const currentSummary = options.placementAnchorSummary?.value;
        if (
            currentSummary === null ||
            currentSummary === undefined ||
            placementAnchorCalibrationIdentity(resolved.summary) !== placementAnchorCalibrationIdentity(currentSummary)
        ) {
            return false;
        }
        retainResolvedPlacementAnchors(pageNumber, resolved.summary, resolved.placementAnchors);
        return true;
    }

    function cachePreview(key: string, previewResult: IScanCleanupPreviewResult) {
        if (!key.endsWith(`${SCAN_CLEANUP_PREVIEW_CACHE_KEY_SEPARATOR}lifecycle:${String(lifecycleGeneration.value)}`)) {
            return;
        }
        cache.set(key, previewResult);
    }

    watch(
        [detailRebuild, () => options.holdSameKeyRebuild?.()],
        ([pending, held]) => {
            if (!pending || held) {
                return;
            }
            detailRebuild.value = null;
            const { previous, replacement, requestSequence } = pending;
            if (requestSequence !== sequence || !options.active() || frame.value !== previous || cacheKey() !== previous.key) {
                return;
            }
            // A refreshed engine ID needs one new presentation, just like
            // explicit Retry. Publish it and update its cache atomically.
            userPresentationGeneration += 1;
            cachePreview(previous.key, replacement);
            retainPageMetadata(replacement.pageNumber, replacement.pageMetadata);
            showFrame(previous.key, replacement);
        },
        // Pointer-up clears the drag before emitting its edit. Let the edit's
        // key invalidate the old rebuild before considering publication.
        { flush: 'post' },
    );

    function invalidateDetailRequest() {
        detailSequence += 1;
        detailLoading.value = false;
        detailError.value = null;
    }

    function clearDetail() {
        invalidateDetailRequest();
        detail.value = null;
    }

    function cancel(invalidateRawCache = true) {
        sequence += 1;
        detailRebuild.value = null;
        previewRequest.stop();
        invalidateDetailRequest();
        staleBaseRebuiltFor = null;
        // Cancellation retires work, not pixels. A completed frame remains the
        // displayed stale value until its replacement lands; lifecycle changes
        // clear it explicitly in their watcher below.
        // Every request a streamed raster could still belong to is superseded.
        streamedRawByRequest.clear();
        inFlightPreviewPages.clear();
        inFlightPreviewRequestIds.clear();
        activeVisibleRequestId = null;
        loading.value = false;
        const target =
            lastCancelTarget ??
            (options.sourcePath.value
                ? {
                      sourcePdfPath: options.sourcePath.value,
                      documentRevision: options.documentRevision.value,
                  }
                : null);
        if (invalidateRawCache) {
            lastCancelTarget = null;
        }
        if (target === null) {
            return;
        }
        void enqueueCancelPreview(target, invalidateRawCache);
    }

    function pauseForRun() {
        cancel(false);
    }

    function schedule(immediate = false, rebuild?: IScanCleanupPreviewFrame) {
        detailRebuild.value = null;
        // Base-preview identity owns detail identity. Invalidate detail work
        // before the availability guard so source removal/deactivation cannot
        // leave an older viewport render or its failure alive.
        invalidateDetailRequest();
        if (!options.active() || !options.sourcePath.value) {
            return;
        }
        const capability = getScanCleanupCapability();
        if (!capability) {
            error.value = t('scanCleanup.preview.unavailable');
            errorCode.value = 'tools-unavailable';
            return;
        }
        const requestSequence = ++sequence;
        previewRequest.stop();
        const requestPage = options.previewPage.value;
        const requestOptions = resolvedOptions.value;
        const requestSourcePath = options.sourcePath.value;
        const requestDocumentRevision = options.documentRevision.value;
        const previousTarget = lastCancelTarget;
        lastCancelTarget = {
            sourcePdfPath: requestSourcePath,
            documentRevision: requestDocumentRevision,
        };
        const key = cacheKey(requestPage, requestOptions, requestSourcePath);
        if (staleBaseRebuiltFor !== key) {
            staleBaseRebuiltFor = null;
        }
        const requestId = nextRequestId();
        activeVisibleRequestId = requestId;
        const initialRequest = scheduledPage === null;
        // A navigation reaches the previous page's key unchanged; anything else
        // — a settings change, a new document prior, another source — makes
        // every page's work stale.
        const navigated = scheduledPage !== null && scheduledKey === cacheKey(scheduledPage, requestOptions, requestSourcePath);
        scheduledPage = requestPage;
        scheduledKey = key;
        const activeDetailOutputMode = resolveDetailOutputMode(requestPage);
        const activeBasePreviewId = cache.get(key)?.basePreviewId;
        if (
            activeDetailOutputMode === undefined ||
            activeBasePreviewId === undefined ||
            detail.value?.sourceKey !== detailSourceKey(activeBasePreviewId, activeDetailOutputMode)
        ) {
            detail.value = null;
        }
        const cached = rebuild || requiresAuthoritativePlacement(requestOptions, key) ? undefined : cache.get(key);
        if (cached) {
            if (inFlightPreviewPages.size > 0) {
                void enqueueCancelPreview(previousTarget ?? lastCancelTarget, false);
            }
            showFrame(key, cached);
            loading.value = false;
            error.value = '';
            errorCode.value = null;
            return;
        }
        if (rawResult.value?.pageNumber !== requestPage) {
            // Never keep painting the raw bytes from the page that was just
            // left while this page has no raster of its own.
            rawResult.value = retainedRawForPage(requestPage) ?? null;
        }
        void enqueueCancelPreview(previousTarget ?? lastCancelTarget, false);
        if (placementCalibrationIsPending(requestOptions)) {
            loading.value = true;
            error.value = '';
            errorCode.value = null;
            return;
        }
        loading.value = true;
        error.value = '';
        errorCode.value = null;
        const runPreview = async () => {
            try {
                // Join retirement of any previously aborted page or lifecycle
                // preview before starting the next page's heavy work.
                await pendingCancelPromise;
                if (requestSequence !== sequence) {
                    return;
                }
                if (options.resolvePlacementAnchorsForPage !== undefined && !(await retainStorePlacementAnchors(requestPage))) {
                    return;
                }
                const resolvedPlacementAnchors = placementAnchorsFor(requestPage);
                if (requestSequence !== sequence) {
                    return;
                }
                const resolvedKey = cacheKey(requestPage, requestOptions, requestSourcePath, resolvedPlacementAnchors);
                const resolvedCached = rebuild ? undefined : cache.get(resolvedKey);
                if (resolvedCached) {
                    showFrame(resolvedKey, resolvedCached);
                    loading.value = false;
                    return;
                }
                // One request per page switch. Its raw raster arrives over
                // `onPreviewRaw` ahead of the cleaned outputs and is displayed
                // there; this promise settles with the cleaned result that
                // supersedes it.
                const previewResult = withStreamedRaw(
                    await capability.preview(
                        toBridgeSafeScanCleanupPayload(
                            narrowScanCleanupPreviewRequestToPage({
                                ...pageRequest(requestId, requestPage, requestOptions, requestSourcePath, resolvedPlacementAnchors),
                                visible: true,
                            }),
                        ),
                    ),
                    requestId,
                );
                if (previewResult === null) {
                    return;
                }
                if (rebuild) {
                    if (requestSequence === sequence && rebuild.key === resolvedKey) {
                        detailRebuild.value = { previous: rebuild, replacement: previewResult, requestSequence };
                    }
                    return;
                }
                cachePreview(resolvedKey, previewResult);
                if (requestSequence !== sequence) {
                    return;
                }
                retainPageMetadata(previewResult.pageNumber, previewResult.pageMetadata);
                showFrame(resolvedKey, previewResult);
            } catch (caught) {
                if (requestSequence !== sequence || isAbortError(caught)) {
                    return;
                }
                const failure = describePreviewFailure(caught);
                error.value = failure.message;
                errorCode.value = failure.code;
            } finally {
                if (requestSequence === sequence) {
                    loading.value = false;
                }
            }
        };
        // A deliberate page turn goes straight through: nothing is rendering, so
        // waiting would only delay the page. A turn made while a page is still
        // rendering is a burst — every navigation restarts this timer, so a
        // flick issues one request for the page it stops on instead of one per
        // page it passes. Everything else is an options change and keeps the
        // settled debounce it has always had.
        previewRequestDelayMs = immediate
            ? 0
            : initialRequest
              ? 0
              : navigated
                ? inFlightPreviewPages.size === 0
                    ? 0
                    : SCAN_CLEANUP_PREVIEW_BURST_DEBOUNCE_MS
                : 250;
        previewRequest.start(() => {
            inFlightPreviewPages.set(requestId, requestPage);
            inFlightPreviewRequestIds.add(requestId);
            void runPreview().finally(() => {
                inFlightPreviewPages.delete(requestId);
                inFlightPreviewRequestIds.delete(requestId);
                trimStreamedRaw();
            });
        });
    }

    function resolveDetailOutputMode(pageNumber = options.previewPage.value) {
        const pageOverride = getScanCleanupPageOverride(
            options.settings.pageOverrides,
            requirePageNumber(pageNumber),
            options.settings.pageOverrideDefaults,
            options.settings.marginsMm,
        );
        const renderedOutputMode =
            result.value?.pageNumber === pageNumber
                ? (result.value.outputs[0]?.metadata.outputMode ?? result.value.pageMetadata.recommendedOutputMode)
                : undefined;
        return resolveScanCleanupEffectiveOutputMode({
            options: options.settings,
            pageOverride,
            detectedOutputMode: detected(pageNumber)?.recommendedOutputMode,
            renderedOutputMode,
        });
    }

    // A rebuilt base has a new id, so a tile of the base it replaced cannot match.
    function detailSourceKey(basePreviewId: string, outputMode: ReturnType<typeof resolveDetailOutputMode>) {
        return JSON.stringify({
            basePreviewId,
            outputMode,
        });
    }

    function describePreviewFailure(caught: unknown): IScanCleanupPreviewFailure {
        const envelope = findSerializableErrorEnvelope(caught, SCAN_CLEANUP_ERROR_ENVELOPE_SCHEMA);
        if (envelope) {
            return {
                message: formatScanCleanupErrorByCode(i18n, envelope.code, envelope.message, envelope.details?.scratchShortfall),
                code: envelope.code,
            };
        }
        return {
            message:
                caught instanceof Error && !getErrorMessage(caught).includes(SERIALIZABLE_ERROR_PREFIX)
                    ? formatScanCleanupErrorByCode(i18n, 'internal', caught)
                    : t('scanCleanup.preview.unavailable'),
            code: 'internal',
        };
    }

    async function requestDetail(viewports: NonNullable<IScanCleanupPreviewRequest['detail']>['viewports']) {
        // A new demand replaces whatever the last one ended with.
        detailError.value = null;
        const capability = getScanCleanupCapability();
        if (
            !options.active() ||
            !options.sourcePath.value ||
            options.settings.preserveOriginalQuality ||
            !resultCurrent.value ||
            !capability
        ) {
            return;
        }
        const requestPage = options.previewPage.value;
        const requestOptions = resolvedOptions.value;
        const requestSourcePath = options.sourcePath.value;
        const outputMode = resolveDetailOutputMode(requestPage);
        // A detail names the displayed base; a base the host keeps no analysis for has none.
        const basePreviewId = result.value?.basePreviewId;
        if (outputMode === undefined || basePreviewId === undefined) {
            detailLoading.value = false;
            return;
        }
        const baseKey = cacheKey(requestPage, requestOptions, requestSourcePath);
        const sourceKey = detailSourceKey(basePreviewId, outputMode);
        const tileKey = createScanCleanupDetailTileCacheKey(sourceKey, viewports);
        const requestSequence = ++detailSequence;
        const cached = detailSourceCache.get(tileKey);
        detail.value = cached
            ? {
                  result: cached,
                  sourceKey,
              }
            : null;
        detailLoading.value = !cached;
        if (cached) {
            return;
        }
        try {
            const requestId = nextRequestId();
            const wireResult = await capability.preview(
                toBridgeSafeScanCleanupPayload(
                    narrowScanCleanupPreviewRequestToPage({
                        ...pageRequest(requestId, requestPage, requestOptions, requestSourcePath, placementAnchorsFor(requestPage)),
                        detail: {
                            basePreviewId,
                            viewports,
                            outputMode,
                        },
                    }),
                ),
            );
            if (requestSequence !== detailSequence || baseKey !== cacheKey() || result.value?.basePreviewId !== basePreviewId) {
                return;
            }
            if (isCanceledPreview(wireResult)) {
                // The host no longer holds the named base: rebuild it once per
                // base key. Any other canceled tile was retired for newer work,
                // which asks for its own tile.
                if (wireResult.staleBase === true && staleBaseRebuiltFor !== baseKey && frame.value?.key === baseKey) {
                    staleBaseRebuiltFor = baseKey;
                    schedule(false, frame.value);
                }
                return;
            }
            const next = withStreamedRaw(wireResult, requestId);
            if (next === null) {
                return;
            }
            if (staleBaseRebuiltFor === baseKey) {
                staleBaseRebuiltFor = null;
            }
            detailSourceCache.set(tileKey, next);
            detail.value = {
                result: next,
                sourceKey,
            };
        } catch (caught) {
            // A real failure leaves the loaded base usable; the workspace tells
            // it once, and its Retry asks for the viewport again.
            if (requestSequence === detailSequence && baseKey === cacheKey() && !isAbortError(caught)) {
                const failure = describePreviewFailure(caught);
                if (failure.code !== 'canceled') {
                    detailError.value = failure;
                }
            }
        } finally {
            if (requestSequence === detailSequence) {
                detailLoading.value = false;
            }
        }
    }

    function retry() {
        userPresentationGeneration += 1;
        cache.delete(cacheKey(options.previewPage.value));
        schedule();
    }

    function navigate(delta: number) {
        const page = Math.min(totalPages.value, Math.max(1, options.previewPage.value + delta));
        options.selectPage(page, 'single', createScanCleanupNaturalPageOrder(totalPages.value));
    }

    const stopRawStream = getScanCleanupCapability()?.onPreviewRaw(acceptStreamedRaw) ?? null;
    let unregisterPdfPageBorrow: (() => void) | null = null;
    watch(
        () => options.pdfPageBorrow?.() ?? null,
        (borrow) => {
            unregisterPdfPageBorrow?.();
            unregisterPdfPageBorrow = borrow ? registerDesktopScanCleanupPdfPageBorrow(options.ownerId, borrow) : null;
        },
        { immediate: true },
    );

    watch(
        options.active,
        (active) => {
            if (active) {
                schedule();
            }
            // An inactive tab still owns its document. Stop only renderer-visible
            // preview work here: detection and a Run waiting on it share the raw
            // raster document in the main process, so invalidating that document
            // would abort the run with “Scan cleanup document was closed”. A real
            // document lifecycle change and unmount still call cancel() below and
            // invalidate the retained document.
            else {
                cancel(false);
            }
        },
        { immediate: true },
    );
    watch(options.lifecycleDocumentKey, (key, previousKey) => {
        if (
            previousKey !== null &&
            isScanCleanupLifecycleIdentityPromotion(
                previousKey,
                key,
                options.sourcePath.value,
                options.sourceSha256?.value ?? null,
                options.documentRevision.value,
            )
        ) {
            // The source path, revision, raster bytes, and native request are
            // unchanged. Promotion only changes detection's restore alias;
            // retaining this session avoids canceling an in-flight preview or
            // discarding the already streamed raster.
            return;
        }
        // cancel() retires every request and its streamed rasters; what is
        // left is what the retired document had published.
        cancel();
        lastCancelTarget = options.sourcePath.value
            ? {
                  sourcePdfPath: options.sourcePath.value,
                  documentRevision: options.documentRevision.value,
              }
            : null;
        lifecycleGeneration.value += 1;
        error.value = '';
        errorCode.value = null;
        cache.clear();
        detailSourceCache.clear();
        metadataByPage.clear();
        resolvedPlacementAnchorsByPage.clear();
        frame.value = null;
        rawResult.value = null;
        detail.value = null;
        staleBaseRebuiltFor = null;
    });
    watch(
        () => {
            const summary = options.placementAnchorSummary?.value;
            return summary === null || summary === undefined ? null : placementAnchorCalibrationIdentity(summary);
        },
        (identity) => {
            for (const [pageNumber, resolved] of resolvedPlacementAnchorsByPage) {
                if (resolved.calibrationIdentity !== identity) {
                    resolvedPlacementAnchorsByPage.delete(pageNumber);
                }
            }
        },
    );
    // The pane pins its first matched preview until detection settles. Don't
    // keep canceling and rebuilding it as other pages move the provisional
    // canvas or ink anchors. Only coalesce the trigger: the request, cache and
    // edit gate still use the full geometry. A new page, new evidence for it,
    // user edits and every terminal detection state use their own triggers.
    const requestTrigger = computed(() => {
        const canvas = options.documentCanvasSignature.value;
        if (
            !options.detectionPending?.value ||
            options.layoutDetectionComplete.value ||
            !canvas ||
            canvas === scanCleanupDocumentCanvasSignature(null)
        ) {
            return cacheKey();
        }
        return cacheKey(options.previewPage.value, resolvedOptions.value, options.sourcePath.value, null, true);
    });
    watch([requestTrigger, () => options.placementAnchorCalibrationPending?.value], () => schedule());
    onBeforeUnmount(() => {
        unregisterPdfPageBorrow?.();
        unregisterPdfPageBorrow = null;
        stopRawStream?.();
        cancel();
    });

    return {
        cancel,
        classificationDiffersByPage,
        clearDetail,
        error,
        errorCode,
        frame,
        detailError,
        detailLoading,
        detailResult,
        loading,
        metadataByPage,
        navigate,
        pauseForRun,
        result,
        resultPresentationKey,
        rawResult,
        resultCurrent,
        retry,
        requestDetail,
        schedule,
        totalPages,
        viewMode,
    };
};
