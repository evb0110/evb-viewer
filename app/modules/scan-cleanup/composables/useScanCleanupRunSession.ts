import type {
    IScanCleanupOptions,
    IScanCleanupPlacementAnchorSummary,
    TScanCleanupErrorCode,
    TScanCleanupDetectionJobState,
    TScanCleanupOutputHalf,
} from '@contracts/scan-cleanup/electronApiScanCleanup';
import type { TDocumentRef } from '@contracts/documentRef';
import { parsePageNumber, requirePageNumber } from '@contracts/pageNumbers';
import type { IScanCleanupConversionEvidence } from '@app/modules/scan-cleanup/composables/useScanCleanupDetectionSession';
import type { ComputedRef, Ref } from 'vue';
import type { TScanCleanupPlacementAnchorsByPage } from '@evb/scan-cleanup/core/policy/scanCleanupPagePolicy';
import { attachScanCleanupPageOverrideDefaults, getScanCleanupPageOverride } from '@contracts/scan-cleanup/scanCleanupPageOverrides';
import { collectScanCleanupSheetInkTops, usesScanCleanupInkAlignment } from '@evb/scan-cleanup/core/policy/scanCleanupPagePolicy';
import {
    beginScanCleanupAttempt,
    cancelScanCleanup,
    canShowScanCleanupRunOwner,
    describeScanCleanupRunOwnerDocument,
    getScanCleanupRunError,
    getScanCleanupRunErrorCode,
    getScanCleanupRunFailure,
    isScanCleanupRunning,
    registerScanCleanupWorkspaceOwner,
    reportScanCleanupRunError,
    resolveScanCleanupActivePages,
    resolveScanCleanupProcessedPages,
    ScanCleanupRunReconciliationError,
    scanCleanupRun,
    setScanCleanupRunError,
    showScanCleanupRunOwner,
    startScanCleanup,
    type TScanCleanupRendererStartResult,
} from '@app/modules/scan-cleanup/runtime/scanCleanupRunCoordinator';
import {
    formatScanCleanupErrorByCode,
    formatScanCleanupErrorMessage,
} from '@app/modules/scan-cleanup/runtime/formatScanCleanupErrorMessage';
import { toPlainScanCleanupOptions } from '@contracts/scan-cleanup/scanCleanupSettings';
import { getScanCleanupCapability } from '@app/utils/getScanCleanupCapability';
import { resolveScanCleanupSupport } from '@contracts/scan-cleanup/scanCleanupPlatformFeature';
import { SCAN_CLEANUP_INPUT_MAX_PAGE_ENTRIES, SCAN_CLEANUP_STREAMING_BATCH_PAGES } from '@contracts/scan-cleanup/inputLimits';
import { formatFailurePresentationDescription } from '@app/composables/useFailureToast';

// Large detection jobs hand their complete result store to main through an
// opaque id. Keep legacy object maps only for the explicit small-document
// compatibility path, even if a misconfigured or expired handoff leaves the
// id absent.
const DETECTION_RESULT_ARRAY_COMPATIBILITY_LIMIT = SCAN_CLEANUP_STREAMING_BATCH_PAGES;
// A run covers the whole document (`null`, never allocated as 1..N) or the
// pages the rail's Pages tab names.
type TRunTarget = readonly number[] | null;
interface IUseScanCleanupRunSessionOptions {
    active: () => boolean;
    beforeRun: (stopWait: Promise<void>) => Promise<void> | void;
    detectionError: Readonly<Ref<string>>;
    detectionErrorCode: Readonly<Ref<TScanCleanupErrorCode | null>>;
    /** Opaque main-process handle for xlarge detection results. */
    detectionResultStoreId?: Readonly<Ref<string | null>>;
    /** Bounded document-wide calibration for xlarge `ink` placement. */
    placementAnchorSummary?: Readonly<Ref<IScanCleanupPlacementAnchorSummary | null>>;
    placementAnchorCalibrationPending?: Readonly<Ref<boolean>>;
    placementAnchorCalibrationError?: Readonly<Ref<string>>;
    detectionPending: ComputedRef<boolean>;
    documentSettingsReady: ComputedRef<boolean>;
    detectionStatus: ComputedRef<Extract<TScanCleanupDetectionJobState['status'], 'completed' | 'failed' | 'canceled'> | null>;
    /**
     * Large detection jobs keep their page records in a file-backed store, so
     * completion cannot be inferred from the renderer's bounded page map.
     */
    detectionEvidenceComplete?: ComputedRef<boolean>;
    documentRevision: ComputedRef<string>;
    ownerId: string;
    placementAnchorsByPage: ComputedRef<TScanCleanupPlacementAnchorsByPage>;
    previewTotalPages: () => number;
    skippedBlankPage?: ComputedRef<number | null>;
    resolvedOptions?: ComputedRef<IScanCleanupOptions>;
    resolveConversionEvidence: (
        pageNumbers: readonly number[] | null,
        options?: { includeLegacyRequestFields?: boolean },
    ) => IScanCleanupConversionEvidence;
    /** The Pages tab's pages, which its footer button cleans up on their own. */
    selectionPageNumbers: ComputedRef<readonly number[]>;
    settings: IScanCleanupOptions;
    sourcePath: ComputedRef<TDocumentRef | null>;
    totalPages: ComputedRef<number>;
    refreshDetection: () => Promise<void>;
    waitForDetectionBeforeRun: () => Promise<void>;
}

export const useScanCleanupRunSession = (options: IUseScanCleanupRunSessionOptions) => {
    attachScanCleanupPageOverrideDefaults(
        options.settings.pageOverrides,
        options.settings.pageOverrideDefaults,
        options.settings.marginsMm,
    );
    const i18n = useTypedI18n();
    const { t } = i18n;

    function formatStartFailure(result: Extract<TScanCleanupRendererStartResult, { started: false }>) {
        if (result.fallback === 'already-running') {
            return t('scanCleanup.errors.alreadyRunning');
        }
        if (result.fallback === 'unavailable') {
            return t('scanCleanup.runDisabled.unavailable');
        }
        return formatScanCleanupErrorByCode(i18n, result.errorCode, result.error, result.scratchShortfall);
    }

    function formatReconciliationFailure(error: ScanCleanupRunReconciliationError) {
        return formatScanCleanupErrorMessage(
            t(error.failure === 'recovery' ? 'scanCleanup.errors.runRecoveryFailed' : 'scanCleanup.errors.runSubscriptionFailed'),
            error.technicalDetail,
        );
    }

    const transition = ref<'idle' | 'waiting-for-detection' | 'starting-cleanup'>('idle');
    // The user asked to stop an attempt that has no job to cancel yet: cleanup
    // is still waiting for detection, or its start is still crossing the
    // bridge. The ask outlives that window, so the attempt either never starts
    // or is canceled the moment it has an id.
    const stopRequested = ref(false);
    const isStopRequested = () => stopRequested.value;
    // A run is under way from the click, not from the job id: everything the
    // click set in motion — waiting for detection and the start request itself
    // — is work the user must be able to stop.
    // This workspace's run, not the window's: another document's job is
    // admission's business, and its Cancel belongs to that document.
    const isRunning = computed(
        () => (isScanCleanupRunning.value && scanCleanupRun.ownerId === options.ownerId) || transition.value !== 'idle',
    );
    const otherDocumentRunning = computed(() => isScanCleanupRunning.value && scanCleanupRun.ownerId !== options.ownerId);
    let interruptPendingTransition: (() => void) | null = null;
    const cancelRefusal = ref('');
    const jobIsFinishing = computed(
        () => scanCleanupRun.jobState?.status === 'committing' || scanCleanupRun.jobState?.status === 'completed',
    );
    const finishing = computed(() => scanCleanupRun.ownerId === options.ownerId && jobIsFinishing.value);
    const cancelStatusText = computed(() => (finishing.value ? t('scanCleanup.cancelFinishing') : cancelRefusal.value));
    const cancelRequested = computed(
        () =>
            (stopRequested.value && isRunning.value) ||
            (scanCleanupRun.ownerId === options.ownerId && scanCleanupRun.jobState?.status === 'canceling'),
    );
    // The run this workspace reads its outcome under.
    const runIdentity = () => [options.ownerId, options.sourcePath.value, options.documentRevision.value] as const;
    const error = computed(() => {
        const description = getScanCleanupRunError(...runIdentity());
        const failure = getScanCleanupRunFailure(...runIdentity());
        return description && failure
            ? formatFailurePresentationDescription(
                  {
                      failure,
                      title: '',
                      description,
                  },
                  t,
              )
            : description;
    });
    const errorCode = computed(() => getScanCleanupRunErrorCode(...runIdentity()));
    // Every eligibility rule below is asked per run target, so an excluded
    // selected page never disables the whole-document run.
    const documentPageCount = () => Math.max(1, Math.trunc(options.totalPages.value));
    const runPageCountFor = (target: TRunTarget) => target?.length ?? documentPageCount();
    // A restored tab carries its selected page before the document reports its
    // length, so a selection is read against the live page count and pages
    // outside it simply do not count yet.
    const documentPageOf = (page: number) => parsePageNumber(page, options.totalPages.value);
    const targetWithinDocument = (target: TRunTarget) => target === null || target.every((page) => documentPageOf(page) !== null);
    function hasIncludedPageFor(target: TRunTarget, skippedBlankPage = options.skippedBlankPage?.value ?? null) {
        if (target !== null) {
            return target.some((page) => {
                const pageNumber = documentPageOf(page);
                return (
                    pageNumber !== null &&
                    pageNumber !== skippedBlankPage &&
                    !getScanCleanupPageOverride(
                        options.settings.pageOverrides,
                        pageNumber,
                        options.settings.pageOverrideDefaults,
                        options.settings.marginsMm,
                    ).excluded
                );
            });
        }
        const totalPages = documentPageCount();
        const defaultExcluded = options.settings.pageOverrideDefaults?.excluded === true;
        let includedPages = defaultExcluded ? 0 : totalPages;
        for (const [key, override] of Object.entries(options.settings.pageOverrides)) {
            const pageNumber = Number(key);
            if (Number.isSafeInteger(pageNumber) && pageNumber >= 1 && pageNumber <= totalPages) {
                includedPages += (override.excluded === true ? 0 : 1) - (defaultExcluded ? 0 : 1);
            }
        }
        const skipped = skippedBlankPage === null ? null : documentPageOf(skippedBlankPage);
        if (
            skipped !== null &&
            !getScanCleanupPageOverride(
                options.settings.pageOverrides,
                skipped,
                options.settings.pageOverrideDefaults,
                options.settings.marginsMm,
            ).excluded
        ) {
            includedPages -= 1;
        }
        return includedPages > 0;
    }
    const marginsAreValid = computed(() =>
        Object.values(options.settings.marginsMm).every((margin) => Number.isFinite(margin) && margin >= 0 && margin <= 25),
    );
    const inkPlacementCapacityExceeded = computed(() => {
        const resolvedOptions = options.resolvedOptions?.value ?? options.settings;
        // Ink placement is document-wide: the top edge and each snapped
        // position depend on every included page. An xlarge detection keeps
        // only a bounded renderer window, so a small selected batch cannot
        // safely reuse the partial map and pretend its anchors are global.
        return (
            options.totalPages.value > SCAN_CLEANUP_INPUT_MAX_PAGE_ENTRIES &&
            usesScanCleanupInkAlignment(resolvedOptions) &&
            options.detectionResultStoreId?.value !== null &&
            options.detectionResultStoreId?.value !== undefined &&
            (options.placementAnchorSummary?.value ?? null) === null
        );
    });
    const placementAnchorCalibrationPending = computed(
        () => options.detectionStatus.value === 'completed' && options.placementAnchorCalibrationPending?.value === true,
    );
    const placementAnchorCalibrationError = computed(() =>
        options.detectionStatus.value === 'completed' ? (options.placementAnchorCalibrationError?.value ?? '') : '',
    );
    function missingInkPlacementAnchorPageFor(requested: TRunTarget) {
        const resolvedOptions = options.resolvedOptions?.value ?? options.settings;
        if (options.detectionStatus.value !== 'completed' || !usesScanCleanupInkAlignment(resolvedOptions)) {
            return null;
        }
        if (options.placementAnchorSummary?.value !== null && options.placementAnchorSummary?.value !== undefined) {
            return null;
        }
        if (requested === null) {
            // Xlarge runs carry their bounded document calibration through the
            // detection state. Small full runs retain every page map, so only
            // selected pages can observe a bounded-map eviction here.
            return null;
        }
        const evidenceByPage = options.resolveConversionEvidence(requested).pagePlanEvidenceByPage;
        for (const pageNumber of requested) {
            const documentPage = documentPageOf(pageNumber);
            if (
                documentPage === null ||
                getScanCleanupPageOverride(
                    resolvedOptions.pageOverrides,
                    documentPage,
                    resolvedOptions.pageOverrideDefaults,
                    resolvedOptions.marginsMm,
                ).excluded
            ) {
                continue;
            }
            const evidence = evidenceByPage.get(pageNumber);
            if (evidence === undefined) {
                // A completed large detection keeps the authoritative records
                // in main. The renderer map is intentionally bounded, so an
                // absent selected record must refuse rather than let native
                // choose its top-center fallback.
                if (options.detectionEvidenceComplete?.value === true) {
                    return pageNumber;
                }
                continue;
            }
            // The outputs the anchor map has to cover are the ones the shared
            // collector places, so a box kept on a discarded half asks for none.
            const anchors = options.placementAnchorsByPage.value.get(pageNumber);
            const inkTops = collectScanCleanupSheetInkTops(
                resolvedOptions,
                {
                    pageNumber,
                    layoutClassification: evidence.layoutClassification,
                    evidence,
                    metadata: undefined,
                },
                0,
            );
            if (Object.keys(inkTops).some((half) => anchors?.[half as TScanCleanupOutputHalf] === undefined)) {
                return pageNumber;
            }
        }
        return null;
    }
    const processedPages = computed(() =>
        resolveScanCleanupProcessedPages(
            scanCleanupRun.jobState,
            scanCleanupRun.ownerDocumentRef,
            options.sourcePath.value,
            options.previewTotalPages(),
        ),
    );
    const activePages = computed(() =>
        resolveScanCleanupActivePages(
            scanCleanupRun.jobState,
            scanCleanupRun.ownerDocumentRef,
            scanCleanupRun.ownerDocumentRevision,
            options.sourcePath.value,
            options.documentRevision.value,
            options.previewTotalPages(),
        ),
    );
    function canRunFor(target: TRunTarget) {
        return (
            Boolean(options.sourcePath.value) &&
            options.documentSettingsReady.value &&
            !isRunning.value &&
            !otherDocumentRunning.value &&
            targetWithinDocument(target) &&
            hasIncludedPageFor(target) &&
            marginsAreValid.value &&
            !placementAnchorCalibrationPending.value &&
            placementAnchorCalibrationError.value === '' &&
            !inkPlacementCapacityExceeded.value &&
            missingInkPlacementAnchorPageFor(target) === null &&
            resolveScanCleanupSupport(getScanCleanupCapability()).conversion
        );
    }
    // Only ever read on a run affordance, which an engaged run replaces with
    // the cancel affordance, so the transition explains itself in the meter
    // rather than here.
    function runDisabledReasonFor(target: TRunTarget) {
        if (!options.sourcePath.value) {
            return t('scanCleanup.runDisabled.noSource');
        }
        if (!options.documentSettingsReady.value) {
            return t('scanCleanup.preview.loading');
        }
        if (!targetWithinDocument(target)) {
            return t('scanCleanup.preview.loading');
        }
        if (!hasIncludedPageFor(target)) {
            return t(hasIncludedPageFor(target, null) ? 'scanCleanup.runDisabled.allBlank' : 'scanCleanup.runDisabled.noIncludedPages');
        }
        if (!marginsAreValid.value) {
            return t('scanCleanup.runDisabled.invalidMargins');
        }
        if (placementAnchorCalibrationPending.value) {
            return t('scanCleanup.preview.loading');
        }
        if (placementAnchorCalibrationError.value !== '') {
            return placementAnchorCalibrationError.value;
        }
        if (inkPlacementCapacityExceeded.value) {
            return t('scanCleanup.errors.inkPlacementTooLarge');
        }
        if (missingInkPlacementAnchorPageFor(target) !== null) {
            return t('scanCleanup.errors.inkPlacementMissing');
        }
        if (!resolveScanCleanupSupport(getScanCleanupCapability()).conversion) {
            return t('scanCleanup.runDisabled.unavailable');
        }
        if (otherDocumentRunning.value) {
            return t('scanCleanup.runDisabled.otherDocumentRunning');
        }
        return '';
    }
    const canRun = computed(() => canRunFor(null));
    const runDisabledReason = computed(() => runDisabledReasonFor(null));
    const canRunSelection = computed(() => canRunFor(options.selectionPageNumbers.value));
    const selectionRunDisabledReason = computed(() => runDisabledReasonFor(options.selectionPageNumbers.value));
    const selectionRunLabel = computed(() => {
        const pages = options.selectionPageNumbers.value;
        return pages.length === 1
            ? t('scanCleanup.cleanUpPage', { page: pages[0] ?? 1 })
            : t('scanCleanup.cleanUpPages', { count: pages.length });
    });

    async function start(target: TRunTarget) {
        if (!options.sourcePath.value) {
            return;
        }
        if (placementAnchorCalibrationPending.value) {
            return;
        }
        if (placementAnchorCalibrationError.value !== '') {
            reportScanCleanupRunError(
                options.ownerId,
                placementAnchorCalibrationError.value,
                options.sourcePath.value,
                'internal',
                options.documentRevision.value,
            );
            return;
        }
        if (inkPlacementCapacityExceeded.value) {
            reportScanCleanupRunError(
                options.ownerId,
                t('scanCleanup.errors.inkPlacementTooLarge'),
                options.sourcePath.value,
                'too-large',
                options.documentRevision.value,
            );
            return;
        }
        if (missingInkPlacementAnchorPageFor(target) !== null) {
            reportScanCleanupRunError(
                options.ownerId,
                t('scanCleanup.errors.inkPlacementMissing'),
                options.sourcePath.value,
                'internal',
                options.documentRevision.value,
            );
            return;
        }
        if (!canRunFor(target)) {
            return;
        }
        // User-authored settings and selection belong to the click that began
        // the run. Detection evidence does not: page verdicts can still arrive
        // while the background job is settling, and snapshotting those maps
        // here silently discarded the newest usable page plans.
        const requestedPageNumbers = target === null ? null : [...target];
        const requestRunPageCount = runPageCountFor(requestedPageNumbers);
        const requestSourcePdfPath = options.sourcePath.value;
        const requestDocumentRevision = options.documentRevision.value;
        const requestOptions = options.resolvedOptions?.value ?? toPlainScanCleanupOptions(options.settings);
        const isInkPlacementAnchorMissing = () => missingInkPlacementAnchorPageFor(requestedPageNumbers) !== null;
        const buildRequest = () => {
            // Detection may finish while the run waits for its terminal state.
            // Read the opaque handoff id at request-build time so a large result
            // store takes the descriptor path instead of falling back to maps.
            const detectionResultStoreId = options.detectionResultStoreId?.value ?? null;
            const placementAnchorSummary = options.placementAnchorSummary?.value ?? null;
            const legacyDetectionFields =
                detectionResultStoreId === null && requestRunPageCount <= DETECTION_RESULT_ARRAY_COMPATIBILITY_LIMIT
                    ? (options.resolveConversionEvidence(requestedPageNumbers, { includeLegacyRequestFields: true }).legacyRequestFields ??
                      {})
                    : {};
            // Clustered over the whole document, then narrowed to the pages
            // this run produces: a partial run has to place its pages where a
            // full run would have. For xlarge ink runs the bounded summary is
            // authoritative, so do not duplicate it with the renderer's
            // retained-page anchor window in the IPC request. The conversion
            // resolves each batch from the summary instead.
            const placementAnchors: Array<readonly [string, NonNullable<ReturnType<typeof options.placementAnchorsByPage.value.get>>]> = [];
            const usesBoundedPlacementAnchorSummary = placementAnchorSummary !== null && detectionResultStoreId !== null;
            if (!usesBoundedPlacementAnchorSummary) {
                if (requestedPageNumbers === null) {
                    for (const [pageNumber, anchors] of options.placementAnchorsByPage.value) {
                        if (Object.keys(anchors).length > 0) {
                            placementAnchors.push([String(pageNumber), anchors]);
                        }
                    }
                } else {
                    for (const pageNumber of requestedPageNumbers) {
                        const anchors = options.placementAnchorsByPage.value.get(pageNumber);
                        if (anchors !== undefined && Object.keys(anchors).length > 0) {
                            placementAnchors.push([String(pageNumber), anchors]);
                        }
                    }
                }
            }
            return {
                sourcePdfPath: requestSourcePdfPath,
                ownerId: options.ownerId,
                documentRevision: requestDocumentRevision,
                options: requestOptions,
                ...(requestedPageNumbers === null ? {} : { sourcePageNumbers: requestedPageNumbers }),
                ...(detectionResultStoreId === null ? {} : { detectionResultStoreId }),
                ...(placementAnchorSummary === null ? {} : { placementAnchorSummary }),
                ...legacyDetectionFields,
                ...(placementAnchors.length === 0 ? {} : { placementAnchorsByPage: Object.fromEntries(placementAnchors) }),
            };
        };
        stopRequested.value = false;
        cancelRefusal.value = '';
        const stopWait = new Promise<void>((resolve) => {
            interruptPendingTransition = resolve;
        });
        // The attempt belongs to the document the click captured. Every wait
        // before admission can outlive that document, so each one ends by
        // asking again; a replaced document retires the attempt.
        let attemptRetired = false;
        const retireIfDocumentChanged = () => {
            if (attemptRetired) {
                return true;
            }
            if (requestSourcePdfPath === options.sourcePath.value && requestDocumentRevision === options.documentRevision.value) {
                return false;
            }
            attemptRetired = true;
            reportScanCleanupRunError(
                options.ownerId,
                t('scanCleanup.documentChangedBeforeRun'),
                requestSourcePdfPath,
                'internal',
                requestDocumentRevision,
            );
            return true;
        };
        let detectionRecoveryAttempted = false;
        const refreshDetectionOnce = async () => {
            if (detectionRecoveryAttempted) {
                return false;
            }
            detectionRecoveryAttempted = true;
            transition.value = 'waiting-for-detection';
            await options.refreshDetection();
            return true;
        };
        const startCleanupWithDetectionRecovery = async () => {
            let result = await startScanCleanup(buildRequest());
            if (
                !result.started &&
                result.errorCode === 'detection-results-unavailable' &&
                (await refreshDetectionOnce()) &&
                !retireIfDocumentChanged()
            ) {
                result = await startScanCleanup(buildRequest());
            }
            return result;
        };
        beginScanCleanupAttempt();
        try {
            // The detection pass is a uniform run input. A click made while it
            // is still running becomes one visible, cancelable cleanup attempt
            // and proceeds only after that pass reaches a terminal state.
            if (options.detectionPending.value || options.detectionStatus.value === null) {
                transition.value = 'waiting-for-detection';
                await Promise.race([options.waitForDetectionBeforeRun(), stopWait]);
            }
            if (isStopRequested() || retireIfDocumentChanged()) {
                return;
            }
            const detectionStatus = options.detectionStatus.value;
            if (detectionStatus !== 'completed') {
                const errorCode =
                    detectionStatus === 'failed'
                        ? (options.detectionErrorCode.value ?? 'internal')
                        : detectionStatus === 'canceled'
                          ? 'canceled'
                          : (options.detectionErrorCode.value ?? 'internal');
                reportScanCleanupRunError(
                    options.ownerId,
                    (detectionStatus === 'failed' || detectionStatus === null) && options.detectionError.value
                        ? options.detectionError.value
                        : t('scanCleanup.detectAll.evidenceMissing'),
                    requestSourcePdfPath,
                    errorCode,
                    requestDocumentRevision,
                );
                return;
            }
            const detectionResultStoreId = () => options.detectionResultStoreId?.value ?? null;
            if (requestRunPageCount > DETECTION_RESULT_ARRAY_COMPATIBILITY_LIMIT && detectionResultStoreId() === null) {
                await refreshDetectionOnce();
                if (detectionResultStoreId() === null) {
                    reportScanCleanupRunError(
                        options.ownerId,
                        t('scanCleanup.detectAll.evidenceMissing'),
                        requestSourcePdfPath,
                        'internal',
                        requestDocumentRevision,
                    );
                    return;
                }
            }
            if (isInkPlacementAnchorMissing()) {
                reportScanCleanupRunError(
                    options.ownerId,
                    t('scanCleanup.errors.inkPlacementMissing'),
                    requestSourcePdfPath,
                    'internal',
                    requestDocumentRevision,
                );
                return;
            }
            const hasAuthoritativeDetectionStore = detectionResultStoreId() !== null;
            if (!hasAuthoritativeDetectionStore) {
                const evidence = options.resolveConversionEvidence(requestedPageNumbers);
                const detectionEvidenceComplete = options.detectionEvidenceComplete?.value;
                const pagePlanEvidenceMissing =
                    requestedPageNumbers === null
                        ? detectionEvidenceComplete === undefined
                            ? evidence.pagePlanEvidenceCount < requestRunPageCount
                            : !detectionEvidenceComplete
                        : requestedPageNumbers.some((pageNumber) => !evidence.pagePlanEvidenceByPage.has(pageNumber));
                if (pagePlanEvidenceMissing) {
                    reportScanCleanupRunError(
                        options.ownerId,
                        t('scanCleanup.detectAll.evidenceMissing'),
                        requestSourcePdfPath,
                        'internal',
                        requestDocumentRevision,
                    );
                    return;
                }
                // The completed detection result store is authoritative for a
                // full-document run. Walking 1..N here would recreate the
                // million-page allocation this session deliberately avoids. Small
                // compatibility callers without that scalar still use their
                // complete page map as the proof of coverage.
                const missingAutomaticModeDecisions =
                    requestedPageNumbers === null
                        ? !(detectionEvidenceComplete ?? evidence.recommendedOutputModeCount >= requestRunPageCount)
                        : requestedPageNumbers.some((pageNumber) => {
                              const pageOverride = getScanCleanupPageOverride(
                                  requestOptions.pageOverrides,
                                  requirePageNumber(pageNumber, Math.max(1, options.totalPages.value)),
                              );
                              return (
                                  !pageOverride.excluded &&
                                  (pageOverride.outputModeOverride ?? requestOptions.outputMode) === 'auto' &&
                                  !evidence.recommendedOutputModeByPage.has(pageNumber)
                              );
                          });
                if (missingAutomaticModeDecisions) {
                    reportScanCleanupRunError(
                        options.ownerId,
                        options.detectionError.value || t('scanCleanup.detectAll.evidenceMissing'),
                        requestSourcePdfPath,
                        options.detectionErrorCode.value ?? 'internal',
                        requestDocumentRevision,
                    );
                    return;
                }
            }
            transition.value = 'starting-cleanup';
            await options.beforeRun(stopWait);
            setScanCleanupRunError(options.ownerId, '');
            if (isStopRequested() || retireIfDocumentChanged()) {
                return;
            }
            const result = await startCleanupWithDetectionRecovery();
            if (isStopRequested()) {
                // The stop arrived while the start was in flight. The job it
                // came back with is the one the user already asked to stop.
                if (result.started) {
                    await requestActiveJobCancellation(result.jobId);
                }
                return;
            }
            if (attemptRetired) {
                return;
            }
            if (!result.started) {
                reportScanCleanupRunError(
                    options.ownerId,
                    formatStartFailure(result),
                    requestSourcePdfPath,
                    result.errorCode,
                    requestDocumentRevision,
                );
            }
        } catch (caught) {
            reportScanCleanupRunError(
                options.ownerId,
                caught instanceof ScanCleanupRunReconciliationError
                    ? formatReconciliationFailure(caught)
                    : formatScanCleanupErrorByCode(i18n, 'internal', caught),
                requestSourcePdfPath,
                caught instanceof ScanCleanupRunReconciliationError ? caught.errorCode : 'internal',
                requestDocumentRevision,
            );
        } finally {
            interruptPendingTransition = null;
            transition.value = 'idle';
        }
    }

    // The toolbar always cleans up the whole document; the Pages tab footer
    // cleans up its own pages. Both share the one lifecycle above.
    const run = () => start(null);
    const runSelection = () => start(options.selectionPageNumbers.value);

    async function requestActiveJobCancellation(jobId: NonNullable<typeof scanCleanupRun.activeJobId>) {
        const outcome = await cancelScanCleanup();
        if (scanCleanupRun.activeJobId !== jobId) {
            return outcome;
        }
        if (outcome === 'refused') {
            stopRequested.value = false;
            cancelRefusal.value = t('scanCleanup.cancelRefused');
        }
        return outcome;
    }

    async function cancel() {
        if (cancelRequested.value || finishing.value || !isRunning.value) {
            return;
        }
        const jobId = scanCleanupRun.activeJobId;
        if (!jobId) {
            stopRequested.value = true;
            interruptPendingTransition?.();
            return;
        }
        // Set local intent before crossing IPC so the button changes even if
        // the registry's canceling event is delayed.
        stopRequested.value = true;
        cancelRefusal.value = '';
        await requestActiveJobCancellation(jobId);
    }

    // The window holds one run. Another document's run is named here with the
    // two things the reader can do about it: go to it, or stop it.
    const otherDocumentRunCancelRequested = ref(false);
    const otherDocumentRun = computed(() => {
        if (!otherDocumentRunning.value) {
            return null;
        }
        const status = scanCleanupRun.jobState?.status;
        const isFinishing = jobIsFinishing.value;
        return {
            documentName: describeScanCleanupRunOwnerDocument() ?? t('scanCleanup.otherDocumentRun.unnamed'),
            canceling: status === 'canceling' || (otherDocumentRunCancelRequested.value && !isFinishing),
            finishing: isFinishing,
            // A run still crossing the bridge has no job to cancel yet, and a
            // committing or completed run is already in its non-cancelable handoff.
            cancelable: scanCleanupRun.activeJobId !== null && !isFinishing,
            showable: canShowScanCleanupRunOwner(),
        };
    });
    watch(otherDocumentRunning, (running) => {
        if (!running) {
            otherDocumentRunCancelRequested.value = false;
        }
    });

    function showOtherDocumentRun() {
        if (otherDocumentRunning.value) {
            showScanCleanupRunOwner();
        }
    }

    async function cancelOtherDocumentRun() {
        const current = otherDocumentRun.value;
        if (!current?.cancelable || current.canceling || current.finishing) {
            return;
        }
        otherDocumentRunCancelRequested.value = true;
        if ((await cancelScanCleanup()) === 'refused') {
            otherDocumentRunCancelRequested.value = false;
        }
    }

    function dismissError() {
        if (error.value) {
            setScanCleanupRunError(options.ownerId, '');
        }
    }

    const unregisterWorkspaceOwner = registerScanCleanupWorkspaceOwner(options.ownerId, options.active);
    onBeforeUnmount(() => {
        // A cleanup still waiting for this workspace's analysis cannot outlive
        // it: leaving retires the attempt the way Cancel does, instead of
        // letting it wake to disposed analysis and report a failure.
        if (transition.value === 'waiting-for-detection') {
            stopRequested.value = true;
            interruptPendingTransition?.();
        }
        unregisterWorkspaceOwner();
    });

    return {
        activePages,
        cancel,
        cancelRequested,
        cancelStatusText,
        canRun,
        canRunSelection,
        dismissError,
        error,
        errorCode,
        finishing,
        isRunning,
        otherDocumentRun,
        cancelOtherDocumentRun,
        showOtherDocumentRun,
        processedPages,
        // The job's progress once it exists; the click that precedes it is
        // described by the transition instead of a placeholder count.
        jobProgress: computed(() => (scanCleanupRun.ownerId === options.ownerId ? (scanCleanupRun.jobState?.progress ?? null) : null)),
        // The toolbar's action, whatever the rail shows: the whole document.
        runLabel: computed(() => t('scanCleanup.cleanUp')),
        runDisabledReason,
        run,
        runSelection,
        selectionRunDisabledReason,
        selectionRunLabel,
        starting: computed(() => transition.value === 'starting-cleanup'),
        waitingForDetection: computed(() => transition.value === 'waiting-for-detection'),
    };
};
