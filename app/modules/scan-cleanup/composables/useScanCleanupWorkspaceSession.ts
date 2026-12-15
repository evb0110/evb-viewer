import type { TDocumentRef } from '@contracts/documentRef';
import type { TScanCleanupPageOutputMapping } from '@contracts/scan-cleanup/domain';
import type { TScanCleanupPlacementAnchorsByPage } from '@evb/scan-cleanup/core/policy/scanCleanupPagePolicy';
import { resolveScanCleanupDocumentPlacementAnchors } from '@evb/scan-cleanup/core/placementAnchors';
import { isScanCleanupSourceSha256, toPlainScanCleanupOptions } from '@contracts/scan-cleanup/scanCleanupSettings';
import { createScanCleanupMatchedSizeSignature } from '@contracts/scan-cleanup/createScanCleanupDetectionSignature';
import type {
    IScanCleanupMatchedSizeReview,
    IScanCleanupMatchedSizeReviewEntry,
} from '@contracts/scan-cleanup/scanCleanupMatchedSizeReview';
import { getScanCleanupPageOverride } from '@contracts/scan-cleanup/scanCleanupPageOverrides';
import { requirePageNumber } from '@contracts/pageNumbers';
import { selectScanCleanupPrincipalSizeEntry } from '@app/modules/scan-cleanup/runtime/describeScanCleanupPage';
import { isScanCleanupRunningForDocument } from '@app/modules/scan-cleanup/runtime/scanCleanupRunCoordinator';
import { isScanCleanupLifecycleIdentityPromotion } from '@app/modules/scan-cleanup/runtime/scanCleanupDetectionSessionCache';
import { useScanCleanupSelection } from '@app/modules/scan-cleanup/composables/useScanCleanupSelection';
import { useScanCleanupDocumentSettings } from '@app/modules/scan-cleanup/composables/useScanCleanupDocumentSettings';
import { useScanCleanupDetectionSession } from '@app/modules/scan-cleanup/composables/useScanCleanupDetectionSession';
import { useScanCleanupPreviewSession } from '@app/modules/scan-cleanup/composables/useScanCleanupPreviewSession';
import { useScanCleanupRunSession } from '@app/modules/scan-cleanup/composables/useScanCleanupRunSession';
import { useScanCleanupActivityTimeline } from '@app/modules/scan-cleanup/composables/useScanCleanupActivityTimeline';
import { resolveScanCleanupActivity } from '@app/modules/scan-cleanup/runtime/resolveScanCleanupActivity';
import type { IScanCleanupPdfPageBorrow } from '@app/utils/desktopScanCleanupPdfPageBorrow';
import type { IScanCleanupTabSessionState } from '@app/modules/workspace-shell/public';

interface IUseScanCleanupWorkspaceSessionOptions {
    active: () => boolean;
    holdSameKeyRebuild?: () => boolean;
    sourcePath: () => TDocumentRef | null;
    documentKey: () => string | null;
    /** The logical document: a restore keeps it, an open of another document does not. */
    documentSessionKey?: () => string | null;
    sourceSha256?: () => string | null;
    documentRevision?: () => string | null;
    ownerId?: () => string | undefined;
    currentPage: () => number;
    totalPages: () => number;
    initialPreviewPage?: () => number | undefined;
    initialPreviewViewMode?: () => 'original' | 'cleaned' | undefined;
    pageMapping?: () => TScanCleanupPageOutputMapping | null | undefined;
    pdfPageBorrow?: () => IScanCleanupPdfPageBorrow | null | undefined;
    /** The tab's view-state command: it owns the preview page and mode across activations. */
    saveViewState?: (state: IScanCleanupTabSessionState) => void;
}

export const useScanCleanupWorkspaceSession = (options: IUseScanCleanupWorkspaceSessionOptions) => {
    const initialPreviewPage = Math.max(1, Math.trunc(options.initialPreviewPage?.() ?? options.currentPage()));
    const initialPreviewViewMode = options.initialPreviewViewMode?.() ?? 'cleaned';
    const ownerId = options.ownerId?.() ?? globalThis.crypto.randomUUID();
    const sourcePath = computed(options.sourcePath);
    const totalPages = computed(options.totalPages);
    const legacyDocumentKey = computed(() => options.documentKey() ?? sourcePath.value);
    const sourceSha256 = computed(() => {
        const supplied = options.sourceSha256?.() ?? options.documentKey();
        return isScanCleanupSourceSha256(supplied) ? supplied.toLowerCase() : null;
    });
    const documentRevision = computed(() => options.documentRevision?.() ?? legacyDocumentKey.value ?? sourcePath.value ?? 'unavailable');
    const lifecycleDocumentKey = computed(() =>
        legacyDocumentKey.value === null ? null : `${sourceSha256.value ?? legacyDocumentKey.value}\u0000${documentRevision.value}`,
    );

    const settings = useScanCleanupDocumentSettings({
        active: options.active,
        documentRevision,
        documentLifecycleKey: lifecycleDocumentKey,
        sourceSha256,
        legacyDocumentKey,
    });
    const resolvedOptions = computed(() => toPlainScanCleanupOptions(settings.values));
    let previewResult = null as ReturnType<typeof useScanCleanupPreviewSession> | null;
    const selection = useScanCleanupSelection({
        initialPage: initialPreviewPage,
        previewTotalPages: () => previewResult?.totalPages.value ?? Math.max(1, totalPages.value),
        marginsLinked: settings.marginsLinked,
        editDocumentSettings: settings.editDocumentSettings,
        updateDocumentMargin: settings.updateMargin,
        setDocumentMarginsLinked: settings.setMarginsLinked,
        settings: settings.values,
        saveLeader: () => saveViewState(),
    });
    // Writes this view to the tab. A replacement's page mapping stays until
    // the one replacement it was written for consumes it.
    function saveViewState(pageMapping = options.pageMapping?.()) {
        options.saveViewState?.({
            ownerId,
            previewPage: selection.leader.value,
            previewViewMode: previewResult?.viewMode.value ?? initialPreviewViewMode,
            ...(pageMapping ? { pageMapping } : {}),
        });
    }
    const documentIdentity = computed(() => `${options.documentSessionKey?.() ?? sourcePath.value ?? ''}\u0000${documentRevision.value}`);
    // One transition for the selection: coming on screen restarts it at its
    // leader, a replaced document maps it through the replacement's page
    // mapping, and a changed page count keeps it in range.
    watch(
        [options.active, documentIdentity, totalPages],
        ([active, identity, pageCount], previous) => {
            // No count yet (a document still loading) is not a count of no pages: the last one stands.
            const countedPages = pageCount > 0 ? pageCount : (previous?.[2] ?? 0);
            const normalizedPageCount = Math.max(1, Math.trunc(countedPages));
            // A retained page stands until the viewer or a preview has counted the pages.
            const knownPageCount =
                previewResult?.rawResult.value?.totalPages ??
                previewResult?.result.value?.totalPages ??
                (countedPages > 0 ? normalizedPageCount : null);
            if (active && !previous?.[0] && knownPageCount !== null) {
                selection.resetToLeader(knownPageCount);
            }
            if (!previous?.length) {
                return;
            }
            if (identity !== previous[1]) {
                const pageMapping = options.pageMapping?.();
                selection.reconcileDocumentReplacement({
                    defaultPage: options.currentPage(),
                    pageCount: normalizedPageCount,
                    ...(pageMapping === undefined ? {} : { pageMapping }),
                });
                saveViewState(null);
            } else if (pageCount > 0 && pageCount !== previous[2]) {
                selection.reconcilePageCount(normalizedPageCount, options.currentPage());
            }
        },
        { immediate: true },
    );
    const documentSettingsReady = computed(() => settings.documentSettingsReady.value);
    const isDocumentRunRunning = computed(() => isScanCleanupRunningForDocument(sourcePath.value));
    const detection = useScanCleanupDetectionSession({
        active: options.active,
        documentRevision,
        documentSettingsReady,
        isRunning: isDocumentRunRunning,
        lifecycleDocumentKey,
        ownerId,
        settings: settings.values,
        sourceSha256,
        sourcePath,
        totalPages,
    });
    // `ink` keeps every output at the height its source ink sat relative to
    // the rest of the document, and pages whose ink agrees share one position.
    // That comparison is document-wide, so it is resolved once here rather
    // than per request: the preview the user judges and the run they start
    // must place a page identically.
    const placementAnchorsByPage = computed<TScanCleanupPlacementAnchorsByPage>(() =>
        resolveScanCleanupDocumentPlacementAnchors(resolvedOptions.value, detection.inkSheets.value),
    );
    previewResult = useScanCleanupPreviewSession({
        active: options.active,
        holdSameKeyRebuild: options.holdSameKeyRebuild,
        authoritativeLayoutByPage: detection.authoritativeLayoutByPage,
        detectionPending: detection.pending,
        documentCanvasSignature: detection.documentCanvasSignature,
        getPreviewPageEvidence: detection.getPreviewPageEvidence,
        documentRevision,
        initialViewMode: initialPreviewViewMode,
        layoutDetectionComplete: detection.layoutDetectionComplete,
        lifecycleDocumentKey,
        ownerId,
        detectionResultStoreId: detection.detectionResultStoreId,
        pagePlanEvidenceByPage: detection.pagePlanEvidenceByPage,
        placementAnchorSummary: detection.placementAnchorSummary,
        placementAnchorCalibrationPending: detection.placementAnchorCalibrationPending,
        placementAnchorsByPage,
        resolvePlacementAnchorsForPage: detection.resolvePlacementAnchorsForPage,
        pdfPageBorrow: options.pdfPageBorrow,
        previewPage: selection.leader,
        resolvedOptions,
        selectPage: selection.selectPage,
        settings: settings.values,
        sourceSha256,
        sourcePath,
        totalPages,
    });
    const run = useScanCleanupRunSession({
        active: options.active,
        beforeRun: () => {
            previewResult.pauseForRun();
        },
        detectionError: detection.error,
        detectionErrorCode: detection.errorCode,
        detectionEvidenceComplete: detection.detectionEvidenceComplete,
        detectionResultStoreId: detection.detectionResultStoreId,
        placementAnchorSummary: detection.placementAnchorSummary,
        placementAnchorCalibrationPending: detection.placementAnchorCalibrationPending,
        placementAnchorCalibrationError: detection.placementAnchorCalibrationError,
        detectionPending: detection.pending,
        detectionStatus: detection.terminalStatus,
        documentSettingsReady,
        documentRevision,
        ownerId,
        placementAnchorsByPage,
        previewTotalPages: () => previewResult.totalPages.value,
        // Detection only estimates blankness. A current preview with no
        // surviving half is the only page we can rule out before rendering.
        skippedBlankPage: computed(() => {
            const preview = previewResult.result.value;
            return resolvedOptions.value.skipBlankPages &&
                !resolvedOptions.value.preserveOriginalQuality &&
                detection.layoutDetectionComplete.value &&
                previewResult.resultCurrent.value &&
                preview?.outputs.length === 0 &&
                !preview.pageMetadata.excluded &&
                preview.pageMetadata.blankOutputsSkipped > 0
                ? preview.pageNumber
                : null;
        }),
        resolveConversionEvidence: detection.resolveConversionEvidence,
        selectionPageNumbers: selection.pageTabPageNumbers,
        resolvedOptions,
        settings: settings.values,
        sourcePath,
        totalPages,
        refreshDetection: detection.refreshDetection,
        waitForDetectionBeforeRun: detection.waitForTerminal,
    });
    // The final renderer reports a source page only after every output leaf
    // for that page has been published. Use that same durable boundary to
    // refresh a preview whose provisional document plan changed during
    // detection. The previous completed frame remains visible while this one
    // is built, and the retained raw-raster cache makes the refresh a single
    // preview sidecar pass rather than another PDF rasterization.
    const runPreviewRefreshPages = new Set<number>();
    watch(
        [run.isRunning, selection.leader, () => run.processedPages.value.has(selection.leader.value)],
        ([running, pageNumber, pageCompleted], [wasRunning]) => {
            if (!running) {
                runPreviewRefreshPages.clear();
                if (wasRunning) {
                    previewResult.schedule();
                }
                return;
            }
            if (!pageCompleted || runPreviewRefreshPages.has(pageNumber)) {
                return;
            }
            runPreviewRefreshPages.add(pageNumber);
            if (!previewResult.resultCurrent.value) {
                previewResult.schedule();
            }
        },
    );
    // Preview has its own immediate activity watcher (cancel(false) on hide).
    // Detection stays alive in the background across tab switches so progress
    // is never lost; explicit unmount (Back/Done or close) and source changes
    // still cancel it in `useScanCleanupDetectionSession`.

    // What causes the matched page size. The completed detection job and the
    // current base preview each report it for the inputs they planned; a
    // report is kept only for this owner and revision and once the layouts it
    // was planned on are settled, and it is shown only while the current
    // settings still name its signature. Earlier settings keep theirs, so an
    // undo brings its explanation straight back, while an edit hides a driver
    // the new plan has not confirmed yet.
    const MATCHED_SIZE_REVIEWS_KEPT = 8;
    const matchedSizeReviews = shallowRef<ReadonlyMap<string, IScanCleanupMatchedSizeReview>>(new Map());
    const matchedSizeSignature = computed(() => createScanCleanupMatchedSizeSignature(resolvedOptions.value));
    function acceptMatchedSizeReview(review: IScanCleanupMatchedSizeReview | null | undefined) {
        if (!review?.settled || review.identity.ownerId !== ownerId || review.identity.documentRevision !== documentRevision.value) {
            return;
        }
        const next = new Map(matchedSizeReviews.value);
        next.delete(review.identity.matchedSizeSignature);
        next.set(review.identity.matchedSizeSignature, review);
        for (const signature of next.keys()) {
            if (next.size <= MATCHED_SIZE_REVIEWS_KEPT) {
                break;
            }
            next.delete(signature);
        }
        matchedSizeReviews.value = next;
    }
    watch(detection.matchedSizeReview, acceptMatchedSizeReview, { immediate: true });
    // Only the base preview on screen for the current request: a detail tile
    // is a separate result and never carries one.
    watch(() => (previewResult.resultCurrent.value ? previewResult.result.value?.matchedSizeReview : undefined), acceptMatchedSizeReview, {
        immediate: true,
    });
    const matchedSizeReview = computed(() =>
        settings.values.matchPageSize ? (matchedSizeReviews.value.get(matchedSizeSignature.value) ?? null) : null,
    );
    // "Keep this size" holds for the page's measured effect it was given for:
    // a different crop, role or matched size asks again, as does another
    // source, revision or matching policy.
    const acknowledgedSizeOutliers = shallowRef<ReadonlySet<string>>(new Set());
    function sizeOutlierKey(entry: IScanCleanupMatchedSizeReviewEntry, review: IScanCleanupMatchedSizeReview) {
        return [
            entry.pageNumber,
            entry.half,
            entry.role,
            entry.axes,
            entry.widthPoints.toFixed(1),
            entry.heightPoints.toFixed(1),
            review.targetWidthPoints.toFixed(1),
            review.targetHeightPoints.toFixed(1),
        ].join(':');
    }
    // A promotion from path to content identity is the same document and
    // revision, so its reviews still hold.
    watch(lifecycleDocumentKey, (key, previousKey) => {
        if (isScanCleanupLifecycleIdentityPromotion(previousKey, key, sourcePath.value, sourceSha256.value, documentRevision.value)) {
            return;
        }
        matchedSizeReviews.value = new Map();
    });
    watch([lifecycleDocumentKey, () => settings.values.matchPageSize, () => settings.values.crop], () => {
        acknowledgedSizeOutliers.value = new Set();
    });
    // Each source page's principal effect on the matched size, for pages in the
    // output whose effect is still an open question.
    const sizeReviewByPage = computed<ReadonlyMap<number, IScanCleanupMatchedSizeReviewEntry>>(() => {
        const review = matchedSizeReview.value;
        const byPage = new Map<number, IScanCleanupMatchedSizeReviewEntry[]>();
        for (const entry of review?.entries ?? []) {
            if (review === null || acknowledgedSizeOutliers.value.has(sizeOutlierKey(entry, review))) {
                continue;
            }
            const override = getScanCleanupPageOverride(
                settings.values.pageOverrides,
                requirePageNumber(entry.pageNumber),
                settings.values.pageOverrideDefaults,
                settings.values.marginsMm,
            );
            if (!override.excluded) {
                byPage.set(entry.pageNumber, [...(byPage.get(entry.pageNumber) ?? []), entry]);
            }
        }
        const principal = new Map<number, IScanCleanupMatchedSizeReviewEntry>();
        for (const [page, entries] of byPage) {
            const entry = selectScanCleanupPrincipalSizeEntry(entries);
            if (entry !== undefined) {
                principal.set(page, entry);
            }
        }
        return principal;
    });
    function acknowledgeSizeOutlier(page: number) {
        const review = matchedSizeReview.value;
        const entries = review?.entries.filter((entry) => entry.pageNumber === page) ?? [];
        if (review === null || entries.length === 0) {
            return;
        }
        acknowledgedSizeOutliers.value = new Set([
            ...acknowledgedSizeOutliers.value,
            ...entries.map((entry) => sizeOutlierKey(entry, review)),
        ]);
    }

    const activity = computed(() =>
        resolveScanCleanupActivity({
            detection: {
                pending: detection.pending.value,
                progress: detection.jobProgress.value,
                analyzedPages: detection.analyzedPages.value,
                totalPages: totalPages.value,
                calibrating: detection.placementAnchorCalibrationPending.value,
            },
            run: run.isRunning.value
                ? {
                      waitingForDetection: run.waitingForDetection.value,
                      starting: run.starting.value,
                      progress: run.jobProgress.value,
                      committing: run.finishing.value,
                  }
                : null,
        }),
    );
    const activityTimeline = useScanCleanupActivityTimeline(activity);
    const preview = {
        ...previewResult,
        viewMode: computed({
            get: () => previewResult.viewMode.value,
            set: (viewMode: 'original' | 'cleaned') => {
                previewResult.viewMode.value = viewMode;
                saveViewState();
            },
        }),
    };
    saveViewState();

    return {
        selection,
        settings,
        detection,
        preview,
        review: {
            matchedSizeReview,
            sizeReviewByPage,
            acknowledgeSizeOutlier,
        },
        run: {
            ...run,
            ownerId,
        },
        activity,
        activityTimeline,
    };
};
