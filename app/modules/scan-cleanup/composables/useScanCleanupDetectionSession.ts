import * as v from 'valibot';
import type {
    IScanCleanupDetectionResult,
    IScanCleanupDocumentPrior,
    IScanCleanupPagePlanEvidence,
    IScanCleanupSourcePageMetadata,
    IScanCleanupOptions,
    IScanCleanupPageOverride,
    IScanCleanupPlacementAnchorCalibration,
    IScanCleanupPlacementAnchorSummary,
    IScanCleanupPreviewResult,
    TScanCleanupErrorCode,
    TScanCleanupDetectionJobState,
    IScanCleanupJobClosure,
    TScanCleanupOutputMode,
} from '@contracts/scan-cleanup/electronApiScanCleanup';
import { isScanCleanupJobClosure } from '@contracts/scan-cleanup/ipc';
import {
    attachScanCleanupPageOverrideDefaults,
    createScanCleanupPageOverride,
    getScanCleanupPageOverride,
} from '@contracts/scan-cleanup/scanCleanupPageOverrides';
import {
    estimateScanCleanupOutputPages,
    resolveScanCleanupPageLayout,
    shouldShowScanCleanupOutputEstimate,
    toScanCleanupLayoutByPage,
    usesScanCleanupInkAlignment,
    type IScanCleanupInkSheet,
} from '@evb/scan-cleanup/core/policy/scanCleanupPagePolicy';
import { createScanCleanupPlacementAnchorCalibrationSignature } from '@contracts/scan-cleanup/createScanCleanupDetectionSignature';
import { isScanCleanupSourceSha256, toPlainScanCleanupOptions } from '@contracts/scan-cleanup/scanCleanupSettings';
import type { TDocumentRef } from '@contracts/documentRef';
import { createEpochMs } from '@contracts/timestamps';
import { createDisposalFlag } from '@app/utils/createDisposalFlag';
import type { TJobId } from '@contracts/shared';
import { requirePageNumber } from '@contracts/pageNumbers';
import type { ComputedRef } from 'vue';
import { until } from '@vueuse/core';
import {
    scanCleanupAutoDetectionCanceledDocuments as autoDetectionCanceledDocuments,
    scanCleanupDetectionSessionCache as detectionSessionCache,
    discardScanCleanupDetectionStateForAliases,
    isScanCleanupLifecycleIdentityPromotion,
    promoteScanCleanupDetectionState,
    retireScanCleanupDetectionCacheForStartedJob,
    retireSupersededScanCleanupDetectionState,
    type IScanCleanupDetectionSessionCacheEntry as IDetectionSessionCacheEntry,
} from '@app/modules/scan-cleanup/runtime/scanCleanupDetectionSessionCache';
import { getScanCleanupCapability } from '@app/utils/getScanCleanupCapability';
import type { IScanCleanupPageLayoutReview } from '@app/modules/scan-cleanup/runtime/describeScanCleanupPage';
import { resolveScanCleanupSupport } from '@contracts/scan-cleanup/scanCleanupPlatformFeature';
import { toBridgeSafeScanCleanupPayload } from '@app/modules/scan-cleanup/runtime/toBridgeSafeScanCleanupPayload';
import {
    formatScanCleanupErrorByCode,
    formatScanCleanupErrorMessage,
    formatScanCleanupScratchMessage,
} from '@app/modules/scan-cleanup/runtime/formatScanCleanupErrorMessage';
import { SCAN_CLEANUP_INPUT_MAX_PAGE_ENTRIES, SCAN_CLEANUP_STREAMING_BATCH_PAGES } from '@contracts/scan-cleanup/inputLimits';
import {
    type IScanCleanupPageReviewEvidence,
    selectScanCleanupPageReviewEvidence,
} from '@contracts/scan-cleanup/scanCleanupPageReviewEvidence';

type TScanCleanupLayoutClassification = IScanCleanupPreviewResult['pageMetadata']['layoutClassification'];

export { formatScanCleanupScratchMessage };

const DETECTION_CANCELLATION_TIMEOUT_MS = 10_000;
// Native emits full result arrays only below this document-size boundary.
// Larger jobs stream one bounded batch at a time, so the renderer keeps only
// the recent pages needed for an active preview and explicit edits.
const DETECTION_RESULT_ARRAY_COMPATIBILITY_LIMIT = SCAN_CLEANUP_STREAMING_BATCH_PAGES;
const DETECTION_PAGE_CACHE_LIMIT = 256;

/**
 * What detection knows about one page for the options the session holds now.
 * Records are replaced, never edited: every per-page view (layouts,
 * recommendations, evidence, settled pages) is selected from them.
 */
interface IScanCleanupDetectionPageRecord {
    /** The job has read or analyzed this page. */
    readonly settled: boolean;
    /** The analysis, present only when it was measured under the current options. */
    readonly result?: IScanCleanupDetectionResult | undefined;
    /** A layout measured before a margins-only change, shown until `result` replaces it. */
    readonly keptLayout?: TScanCleanupLayoutClassification | undefined;
    readonly sourcePageMetadata?: IScanCleanupSourcePageMetadata | undefined;
}

type TScanCleanupDetectionRecords = ReadonlyMap<number, IScanCleanupDetectionPageRecord>;

/** Review evidence as indexed: a suggested half keeps the page turn its cut was measured at. */
interface IScanCleanupIndexedReviewEvidence extends IScanCleanupPageReviewEvidence {
    readonly suggestionRotation?: number;
}

type TScanCleanupReviewPages = ReadonlyMap<number, IScanCleanupIndexedReviewEvidence>;

/** The review evidence of every page detection left a question about, and the settings it was measured under. */
interface IScanCleanupReviewIndex {
    /** The document signature without margins or the document-wide turn, see `reviewIndexSignature`. */
    readonly signature: string;
    /** The pages measured under each document-wide turn, so undoing one reads the pages as measured before it. */
    readonly pagesByRotation: ReadonlyMap<number, TScanCleanupReviewPages>;
}

const EMPTY_REVIEW_PAGES: TScanCleanupReviewPages = new Map();

const EMPTY_REVIEW_INDEX: IScanCleanupReviewIndex = {
    signature: '',
    pagesByRotation: new Map(),
};

/** Per-page detection evidence read by the preview session. */
export interface IScanCleanupPreviewPageEvidence {
    readonly documentPrior?: IScanCleanupDocumentPrior | undefined;
    readonly pagePlanEvidence?: IScanCleanupPagePlanEvidence | undefined;
    readonly recommendedOutputMode?: TScanCleanupOutputMode | undefined;
    readonly softAlphaForegroundRecommendation?: boolean | undefined;
}

/** Legacy small-document detection fields attached to a conversion request. */
export interface IScanCleanupConversionLegacyRequestFields {
    readonly outputModeRecommendations?: Record<string, TScanCleanupOutputMode>;
    readonly softAlphaForegroundRecommendations?: Record<string, boolean>;
    readonly layoutByPage: ReturnType<typeof toScanCleanupLayoutByPage>;
    readonly sourcePageMetadataByPage?: Record<string, IScanCleanupSourcePageMetadata>;
    readonly documentPriorByPage?: Record<string, IScanCleanupDocumentPrior>;
    readonly pagePlanEvidenceByPage?: Record<string, IScanCleanupPagePlanEvidence>;
}

/** Detection evidence evaluated on demand when building or validating a cleanup run. */
export interface IScanCleanupConversionEvidence {
    readonly pagePlanEvidenceByPage: ReadonlyMap<number, IScanCleanupPagePlanEvidence>;
    readonly pagePlanEvidenceCount: number;
    readonly recommendedOutputModeByPage: ReadonlyMap<number, TScanCleanupOutputMode>;
    readonly recommendedOutputModeCount: number;
    readonly legacyRequestFields?: IScanCleanupConversionLegacyRequestFields;
}

function selectScanCleanupDetectionByPage<T>(
    records: TScanCleanupDetectionRecords,
    select: (record: IScanCleanupDetectionPageRecord) => T | null | undefined,
) {
    const selected = new Map<number, T>();
    for (const [pageNumber, record] of records) {
        const value = select(record);
        if (value !== null && value !== undefined) {
            selected.set(pageNumber, value);
        }
    }
    return selected;
}

interface IUseScanCleanupDetectionSessionOptions {
    active: () => boolean;
    documentRevision: ComputedRef<string>;
    documentSettingsReady: ComputedRef<boolean>;
    isRunning: ComputedRef<boolean>;
    lifecycleDocumentKey: ComputedRef<string | null>;
    ownerId: string;
    settings: IScanCleanupOptions;
    sourceSha256: ComputedRef<string | null>;
    sourcePath: ComputedRef<TDocumentRef | null>;
    totalPages: ComputedRef<number>;
}

function resolveManualLayoutClassification(
    options: Pick<IScanCleanupOptions, 'layoutMode'>,
    pageOverride: IScanCleanupPageOverride,
): TScanCleanupLayoutClassification | undefined {
    const layout = resolveScanCleanupPageLayout(options.layoutMode, pageOverride.layoutOverride);
    if (layout === 'force-two-page') {
        return 'two-page-spread';
    }
    if (layout === 'force-single') {
        return 'single-uncut-page';
    }
    if (layout === 'keep-left' || layout === 'keep-right') {
        return 'page-with-offcut';
    }
    return pageOverride.manualSplit === null ? undefined : 'two-page-spread';
}

function detectionPhaseRank(stage: TScanCleanupDetectionJobState['progress']['stage']) {
    if (stage === 'queued') {
        return 0;
    }
    if (stage === 'rasterizing') {
        return 1;
    }
    return 2;
}

function detectionIsTerminal(state: { status: string } | null) {
    return state !== null && ['completed', 'failed', 'canceled'].includes(state.status);
}

// The page edits detection depends on, read as the contract's detection
// signature reads them: a default override that only exists, or only carries
// output inclusion, placement or margins, changes nothing detection computes.
function detectionOverrideSignature(pageOverride: IScanCleanupPageOverride) {
    return JSON.stringify({
        layoutOverride: pageOverride.layoutOverride,
        rotationDegrees: pageOverride.rotationDegrees,
        manualSplit: pageOverride.manualSplit,
        manualSkewDegrees: pageOverride.manualSkewDegrees,
        manualZones: pageOverride.manualZones ?? {
            picture: [],
            fill: [],
        },
    });
}

const JSON_OBJECT_SCHEMA = v.record(v.string(), v.unknown());
const PAGE_SIGNATURE_ROTATION_SCHEMA = v.object({
    rotationDegrees: v.picklist([0, 90, 180, 270] as const),
});
const DOCUMENT_SIGNATURE_SCHEMA = v.looseObject({
    pageOverrideDefaults: v.string(),
});

function signatureRotation(pageSignature: string): IScanCleanupPageOverride['rotationDegrees'] {
    return v.parse(PAGE_SIGNATURE_ROTATION_SCHEMA, JSON.parse(pageSignature)).rotationDegrees;
}

function withoutMargins(documentSignature: string) {
    return JSON.stringify({
        ...v.parse(JSON_OBJECT_SCHEMA, JSON.parse(documentSignature)),
        marginsMm: null,
    });
}

// The settings a review index is measured under. Margins never move a layout
// verdict or a text axis. A document-wide turn does, but undoing it returns
// to pages already measured, so the index keeps the pages of each turn apart
// under one signature, as a page's own turn keeps its unturned text axis.
function reviewIndexSignature(documentSignature: string) {
    const parsed = v.parse(DOCUMENT_SIGNATURE_SCHEMA, JSON.parse(withoutMargins(documentSignature)));
    return JSON.stringify({
        ...parsed,
        pageOverrideDefaults: JSON.stringify({
            ...v.parse(JSON_OBJECT_SCHEMA, JSON.parse(parsed.pageOverrideDefaults)),
            rotationDegrees: null,
        }),
    });
}

function documentRotation(documentSignature: string) {
    return signatureRotation(v.parse(DOCUMENT_SIGNATURE_SCHEMA, JSON.parse(documentSignature)).pageOverrideDefaults);
}

export const useScanCleanupDetectionSession = (options: IUseScanCleanupDetectionSessionOptions) => {
    attachScanCleanupPageOverrideDefaults(
        options.settings.pageOverrides,
        options.settings.pageOverrideDefaults,
        options.settings.marginsMm,
    );
    const i18n = useTypedI18n();
    const { t } = i18n;
    const starting = ref(false);
    // Once a document's cleanup workspace has been shown (or a detection has
    // started for it), automatic detection may start or restart even while the
    // tab is hidden in the background. Unvisited warm/restored tabs still wait
    // until shown so they do not all analyze on launch.
    let engaged = Boolean(options.active() && options.sourcePath.value);
    const autoPending = ref(Boolean(engaged && options.documentSettingsReady.value));
    const scheduledAutoDetectionPending = ref(false);
    // The job this session follows. Its id, canvas plan and completeness are
    // read from it; nothing else holds a copy. It belongs to the current
    // source, revision and lifecycle key: an identity change detaches it.
    const jobState = shallowRef<TScanCleanupDetectionJobState | null>(null);
    const currentJobId = () => jobState.value?.jobId ?? null;
    const documentCanvasSignature = computed(() => jobState.value?.documentCanvasSignature ?? '');
    const error = ref('');
    const errorCode = ref<TScanCleanupErrorCode | null>(null);
    // Map order is retention order: documents above the streaming limit keep
    // only the most recently touched pages.
    const records = shallowRef<TScanCleanupDetectionRecords>(new Map());
    const select = <T>(selector: (record: IScanCleanupDetectionPageRecord) => T | null | undefined) =>
        computed(() => selectScanCleanupDetectionByPage(records.value, selector));
    const detectedLayoutByPage = select((record) => record.result?.classification ?? record.keptLayout);
    const confidenceByPage = select((record) => record.result?.confidence);
    const textAxisByPage = select((record) => record.result?.textAxis);
    // Only pages whose current result leaves a layout question carry an entry,
    // so the map stays as sparse as the questions are.
    const layoutReviewByPage = select<IScanCleanupPageLayoutReview>((record) => {
        const result = record.result;
        if (
            result === undefined ||
            (result.layoutDecisionBasis !== 'abstention-fallback' &&
                result.cohortConflict === undefined &&
                result.suggestedKeepHalf === undefined)
        ) {
            return undefined;
        }
        return {
            ...(result.layoutDecisionBasis === undefined ? {} : { decisionBasis: result.layoutDecisionBasis }),
            ...(result.cohortConflict === undefined ? {} : { cohortConflict: result.cohortConflict }),
            ...(result.suggestedKeepHalf === undefined ? {} : { suggestedKeepHalf: result.suggestedKeepHalf }),
        };
    });
    const recommendedOutputModeByPage = select((record) => record.result?.recommendedOutputMode);
    const recommendedOutputModeConfidenceByPage = select((record) => record.result?.recommendedOutputModeConfidence);
    const recommendedOutputModeReasonByPage = select((record) => record.result?.recommendedOutputModeReason);
    // Pages the running job has finished a stage for, accumulated across the
    // job: the rasterizing stage reports read pages and the detecting stage
    // reports analyzed ones, and neither set is a superset of the other. A page
    // leaves its loading state as soon as its own work lands, instead of
    // waiting for the whole batch.
    const settledPages = computed<ReadonlySet<number>>(
        () => new Set(selectScanCleanupDetectionByPage(records.value, (record) => record.settled || null).keys()),
    );
    const currentPageCount = computed(() => [...records.value.values()].filter((record) => record.result).length);
    const detectionResultCount = ref(0);
    // Native detection knows the document size before the PDF viewer may have
    // published its own metadata. Keep that count with the detection evidence
    // so completion checks do not treat an uninitialized viewer count as zero.
    const detectionDocumentPageCount = ref(0);
    // A completed job that reported every page of the document it measured.
    const detectionEvidenceComplete = computed(
        () =>
            jobState.value?.status === 'completed' &&
            detectionDocumentPageCount.value > 0 &&
            detectionResultCount.value >= detectionDocumentPageCount.value,
    );
    const detectionResultStoreId = shallowRef<string | null>(null);
    const placementAnchorSummary = shallowRef<IScanCleanupPlacementAnchorSummary | null>(null);
    const placementAnchorCalibrationInFlight = ref(false);
    const placementAnchorCalibrationError = ref('');
    let placementAnchorCalibrationGeneration = 0;

    function currentPlacementAnchorCalibrationSignature() {
        return createScanCleanupPlacementAnchorCalibrationSignature(toPlainScanCleanupOptions(options.settings));
    }

    const placementAnchorCalibrationPending = computed(() => {
        const capability = getScanCleanupCapability();
        return (
            placementAnchorCalibrationInFlight.value ||
            Boolean(
                capability?.resolvePlacementAnchorCalibration &&
                resolveScanCleanupSupport(getScanCleanupCapability()).calibration &&
                jobState.value?.status === 'completed' &&
                detectionResultStoreId.value !== null &&
                usesScanCleanupInkAlignment(options.settings) &&
                placementAnchorCalibrationError.value === '' &&
                (placementAnchorSummary.value === null ||
                    placementAnchorSummary.value.identity.calibrationSignature !== currentPlacementAnchorCalibrationSignature()),
            )
        );
    });
    // Bumped whenever the document lifecycle replaces the session. A pending
    // detect-all continuation from before the bump must never cache results,
    // subscribe, or mutate session maps for the replacement document.
    let requestGeneration = 0;
    let stopSubscription: (() => void) | null = null;
    const lifecycle = createDisposalFlag();
    let scheduledAutoDetection: ReturnType<typeof setTimeout> | null = null;
    let detectionRetirementTail = Promise.resolve();
    const terminalWaiters = new Map<TJobId, Set<() => void>>();
    const detectionRetirementTimeouts = new Set<ReturnType<typeof setTimeout>>();
    const detectionRetirementFinishes = new Set<() => void>();
    const detectionWaitResolvers = new Set<() => void>();
    // The native detection cache owns both aliases while a source hash is
    // being published. Keep only the current document's aliases so closing a
    // workspace cannot erase an unrelated document's restore entry.
    const documentAliases = new Set<string>();
    let rememberedSourcePath = options.sourcePath.value;

    function rememberDocumentAliases(lifecycleKey: string | null | undefined) {
        if (lifecycleKey) {
            documentAliases.add(lifecycleKey);
        }
        if (options.sourcePath.value) {
            documentAliases.add(options.sourcePath.value);
        }
    }

    function enqueueDetectionRetirement(detectionJobId: TJobId, documentRevision: string) {
        if (lifecycle.isDisposed()) {
            return Promise.resolve();
        }
        const capability = getScanCleanupCapability();
        detectionRetirementTail = detectionRetirementTail.then(async () => {
            if (!capability || lifecycle.isDisposed()) {
                return;
            }
            await new Promise<void>((resolve) => {
                let settled = false;
                let timeout: ReturnType<typeof setTimeout> | null = null;
                const finish = () => {
                    if (settled) {
                        return;
                    }
                    settled = true;
                    detectionRetirementFinishes.delete(finish);
                    if (timeout !== null) {
                        clearTimeout(timeout);
                        detectionRetirementTimeouts.delete(timeout);
                    }
                    const waiters = terminalWaiters.get(detectionJobId);
                    waiters?.delete(finish);
                    if (waiters?.size === 0) {
                        terminalWaiters.delete(detectionJobId);
                    }
                    resolve();
                };
                detectionRetirementFinishes.add(finish);
                const waiters = terminalWaiters.get(detectionJobId) ?? new Set<() => void>();
                waiters.add(finish);
                terminalWaiters.set(detectionJobId, waiters);
                timeout = setTimeout(finish, DETECTION_CANCELLATION_TIMEOUT_MS);
                detectionRetirementTimeouts.add(timeout);
                void capability
                    .cancelDetection(detectionJobId, {
                        ownerId: options.ownerId,
                        documentRevision,
                    })
                    .then(async () => {
                        if (lifecycle.isDisposed()) {
                            finish();
                            return;
                        }
                        // IPC acknowledges the transition to `canceling`, not the
                        // terminal cancellation. Reusing the stable broker owner
                        // before that terminal event can rejoin the retiring job.
                        const state = await capability
                            .getDetectionJobState(detectionJobId, {
                                ownerId: options.ownerId,
                                documentRevision,
                            })
                            .catch(() => null);
                        if (!state || detectionIsTerminal(state)) {
                            finish();
                        }
                    })
                    .catch(finish);
            });
        });
        return detectionRetirementTail;
    }

    async function waitForDetectionRetirements() {
        // A second lifecycle transition can enqueue while the first cancel is
        // crossing IPC. Follow the moving tail until the exact serialized
        // queue observed after the last await has drained.
        let awaitedTail: Promise<void>;
        do {
            awaitedTail = detectionRetirementTail;
            await awaitedTail;
        } while (awaitedTail !== detectionRetirementTail);
    }

    const manualLayoutOverrideByPage = computed<ReadonlyMap<number, TScanCleanupLayoutClassification>>(() => {
        const layouts = new Map<number, TScanCleanupLayoutClassification>();
        for (const pageKey of Object.keys(options.settings.pageOverrides)) {
            const pageNumber = Number(pageKey);
            if (!Number.isSafeInteger(pageNumber) || pageNumber < 1 || pageNumber > options.totalPages.value) {
                continue;
            }
            const classification = resolveManualLayoutClassification(
                options.settings,
                getScanCleanupPageOverride(
                    options.settings.pageOverrides,
                    requirePageNumber(pageNumber, options.totalPages.value),
                    options.settings.pageOverrideDefaults,
                    options.settings.marginsMm,
                ),
            );
            if (classification !== undefined) {
                layouts.set(pageNumber, classification);
            }
        }
        return layouts;
    });
    // Every retained sheet as `ink` calibration reads it, the population the
    // core summary and the CLI read from their results: a measured sheet votes
    // for the reference height whether or not it carries page-plan evidence.
    const inkSheets = computed<IScanCleanupInkSheet[]>(() => {
        const sheets = [...records.value].map(([pageNumber, record]) => ({
            pageNumber,
            layoutClassification:
                record.result?.pagePlanEvidence?.layoutClassification ?? record.result?.classification ?? record.keptLayout,
            evidence: record.result?.pagePlanEvidence,
            metadata: record.sourcePageMetadata,
        }));
        return [...sheets.filter((sheet) => sheet.evidence), ...sheets.filter((sheet) => !sheet.evidence && sheet.metadata)];
    });
    const authoritativeLayoutByPage = computed<ReadonlyMap<number, TScanCleanupLayoutClassification>>(() => {
        const layouts = new Map(detectedLayoutByPage.value);
        for (const [pageNumber, classification] of manualLayoutOverrideByPage.value) {
            layouts.set(pageNumber, classification);
        }
        return layouts;
    });
    const isDetecting = computed(
        () => jobState.value?.status === 'queued' || jobState.value?.status === 'running' || jobState.value?.status === 'canceling',
    );
    const terminalStatus = computed<'completed' | 'failed' | 'canceled' | null>(() => {
        const status = jobState.value?.status;
        if (status === 'completed' && !evidenceIsCurrent()) {
            return null;
        }
        return status === 'completed' || status === 'failed' || status === 'canceled' ? status : null;
    });
    const layoutDetectionComplete = computed(() => terminalStatus.value === 'completed');
    const cancelRequested = computed(() => jobState.value?.status === 'canceling');
    // `autoPending` owns the outer async startup/subscription call and can
    // remain true for a turn after a terminal event has already supplied the
    // final document plan. Terminal detection is authoritative for the UI:
    // cleanup starting in that turn must not keep the provisional caption or
    // page frames alive.
    const pending = computed(
        () =>
            starting.value ||
            isDetecting.value ||
            placementAnchorCalibrationPending.value ||
            (autoPending.value && terminalStatus.value === null),
    );
    const scheduledPending = computed(() => scheduledAutoDetectionPending.value && terminalStatus.value === null);
    const canStartDetection = computed(
        () =>
            Boolean(options.sourcePath.value) &&
            options.documentSettingsReady.value &&
            !isDetecting.value &&
            !starting.value &&
            // Automatic detection starts through this gate too, so a platform
            // that cannot detect never starts it.
            resolveScanCleanupSupport(getScanCleanupCapability()).detection,
    );
    const canStart = computed(() => canStartDetection.value && !options.isRunning.value);
    const canDetectAll = computed(() => canStart.value && !autoPending.value);
    // The job's own progress, or null before a job has reported. Pages are
    // counted by their layout verdicts: raster production and native analysis
    // report separately, and the activity model shows both without letting
    // the verdict counter change meaning or move backward.
    const jobProgress = computed(() => jobState.value?.progress ?? null);
    // Clamped to the native page count, which can arrive before the viewer
    // publishes its own.
    const analyzedPages = computed(() => Math.min(resolveDetectionDocumentPageCount(), detectionResultCount.value));
    const blankPageCount = computed(() =>
        jobState.value?.status === 'completed'
            ? (jobState.value.blankPageCount ??
              jobState.value.results.filter((result) => result.recommendedOutputModeReason === 'blank').length)
            : 0,
    );
    const outputEstimate = computed(() => {
        const estimate = estimateScanCleanupOutputPages(options.totalPages.value, options.settings, authoritativeLayoutByPage.value);
        if (!shouldShowScanCleanupOutputEstimate(options.totalPages.value, options.settings, authoritativeLayoutByPage.value)) {
            return '';
        }
        return t(estimate.exact ? 'scanCleanup.estimateExact' : 'scanCleanup.estimateAbout', {
            input: options.totalPages.value,
            output: estimate.outputPages,
        });
    });

    // Page evidence signatures contain document-wide inputs plus the override
    // inputs that change what one page's detection computes. The configured
    // output mode is deliberately absent — the recommendation is a page
    // diagnostic and survives mode changes while the evidence is unchanged. So
    // is matchPageSize: the canvas is measured from the document's own page
    // geometry, so toggling it no longer changes anything detection reports and
    // must not throw a whole document's evidence away. So is excluded: it only
    // decides whether the analyzed page reaches the output, so toggling it must
    // not drop the page back to a pending spinner. Manual content boxes are
    // render overrides over the retained automatic page-plan evidence; editing
    // one must redraw that page, not restart document reconciliation.
    const documentSignature = computed(() => {
        const lossless = options.settings.preserveOriginalQuality === true;
        return JSON.stringify({
            layoutMode: options.settings.layoutMode,
            preserveOriginalQuality: lossless,
            crop: options.settings.crop,
            marginsMm: options.settings.marginsMm,
            normalizeIllumination: !lossless && (options.settings.normalizeIllumination ?? true),
            autoDewarp: !lossless && (options.settings.autoDewarp ?? false),
            autoDewarpDepth: options.settings.autoDewarpDepth,
            pageOverrideDefaults: detectionOverrideSignature(options.settings.pageOverrideDefaults ?? createScanCleanupPageOverride()),
        });
    });
    function pageOverrideSignature(pageNumber: number) {
        return detectionOverrideSignature(
            pageNumber === 0
                ? createScanCleanupPageOverride(options.settings.pageOverrideDefaults, options.settings.marginsMm)
                : getScanCleanupPageOverride(
                      options.settings.pageOverrides,
                      requirePageNumber(pageNumber),
                      options.settings.pageOverrideDefaults,
                      options.settings.marginsMm,
                  ),
        );
    }

    // The default page portion is the same for every untouched page: only
    // explicitly edited pages carry their own signature.
    const defaultPageOverrideSignature = computed(() => pageOverrideSignature(0));
    const pageOverrideSignatureToken = computed(() =>
        Object.keys(options.settings.pageOverrides)
            .map((pageKey) => {
                const pageSignature = pageOverrideSignature(Number(pageKey));
                return pageSignature === defaultPageOverrideSignature.value ? '' : `${pageKey}:${pageSignature}`;
            })
            .filter(Boolean)
            .sort()
            .join(','),
    );
    let detectionDocumentSignature = documentSignature.value;
    let detectionPageOverrideSignatureToken = pageOverrideSignatureToken.value;
    // Pages edited since the current job started. Its results for them were
    // measured under the previous edits and are never recorded as current.
    const pagesEditedDuringDetection = new Set<number>();

    function captureDetectionSignatures() {
        detectionDocumentSignature = documentSignature.value;
        detectionPageOverrideSignatureToken = pageOverrideSignatureToken.value;
        pagesEditedDuringDetection.clear();
    }

    // Pages whose detection left an open question, for the whole document.
    // Records above the streaming limit keep only recent pages, and a page
    // edit or a new job clears them until detection reports again; the index
    // keeps each question meanwhile, apart from the current results, so the
    // review list neither loses a page that left the record window nor drops
    // a page's other question while its replacement is measured. It is read
    // only under the settings it was measured under.
    const reviewIndex = shallowRef<IScanCleanupReviewIndex>(EMPTY_REVIEW_INDEX);
    function readReviewIndex(measuredSignature: string) {
        return reviewIndex.value.signature === reviewIndexSignature(measuredSignature)
            ? (reviewIndex.value.pagesByRotation.get(documentRotation(measuredSignature)) ?? EMPTY_REVIEW_PAGES)
            : EMPTY_REVIEW_PAGES;
    }
    function pageRotation(pageNumber: number) {
        return signatureRotation(pageOverrideSignature(pageNumber));
    }
    // A suggested half and its cut were measured on the page as it was turned
    // then. Any turn, the page's own or the document's, which a Document edit
    // also writes into turned pages, hides it until the page is back at that
    // turn or detection measures it again.
    const reviewEvidenceByPage = computed<ReadonlyMap<number, IScanCleanupPageReviewEvidence>>(() => {
        const pages = new Map<number, IScanCleanupPageReviewEvidence>();
        for (const [pageNumber, { suggestionRotation, ...entry }] of readReviewIndex(documentSignature.value)) {
            const { suggestedKeepHalf: _otherTurn, ...unsuggested } = entry;
            pages.set(pageNumber, suggestionRotation === pageRotation(pageNumber) ? entry : unsuggested);
        }
        return pages;
    });

    // Any other settings change starts the index over.
    function writeReviewIndex(measuredSignature: string, pages: TScanCleanupReviewPages) {
        const signature = reviewIndexSignature(measuredSignature);
        const pagesByRotation = new Map(reviewIndex.value.signature === signature ? reviewIndex.value.pagesByRotation : []);
        pagesByRotation.set(documentRotation(measuredSignature), pages);
        reviewIndex.value = {
            signature,
            pagesByRotation,
        };
    }

    // Text reads sideways only on an unturned page, so a turned page's entry
    // keeps the text axis last read with the page unturned: the rotation
    // answers its question, and undoing the rotation asks it again before
    // detection reads the page anew.
    // Only the text axis is swapped: the layout verdict, what it rests on, a
    // cohort conflict and a suggested half were all measured on the page as
    // it is turned now, so they stay exactly as detection reported them.
    function reviewEntry(
        measured: Parameters<typeof selectScanCleanupPageReviewEvidence>[0],
        kept: IScanCleanupPageReviewEvidence | undefined,
    ): IScanCleanupIndexedReviewEvidence | null {
        const rotation = pageRotation(measured.pageNumber);
        const { textAxis: _turnedTextAxis, ...layoutEvidence } = measured;
        const entry = selectScanCleanupPageReviewEvidence(
            rotation === 0
                ? measured
                : {
                      ...layoutEvidence,
                      ...(kept?.textAxis === undefined ? {} : { textAxis: kept.textAxis }),
                  },
        );
        return entry?.suggestedKeepHalf === undefined
            ? entry
            : {
                  ...entry,
                  suggestionRotation: rotation,
              };
    }

    // A completed job's list covers every page it measured; a page edited
    // while it ran keeps the question it had before, and a turned page its
    // unturned text axis.
    function adoptReviewEvidence(evidence: readonly IScanCleanupPageReviewEvidence[]) {
        const kept = readReviewIndex(detectionDocumentSignature);
        const measured = new Map<number, IScanCleanupPageReviewEvidence>(evidence.map((entry) => [entry.pageNumber, entry]));
        const adopt = (pageNumber: number) => {
            const keptEntry = kept.get(pageNumber);
            const measuredEntry = measured.get(pageNumber);
            if (pagesEditedDuringDetection.has(pageNumber)) {
                return keptEntry;
            }
            if (measuredEntry) {
                return reviewEntry(measuredEntry, keptEntry);
            }
            // Absent from the list, the page was measured without a question.
            return pageRotation(pageNumber) !== 0 && keptEntry?.textAxis ? keptEntry : null;
        };
        const pages = new Map<number, IScanCleanupIndexedReviewEvidence>();
        for (const pageNumber of new Set([...measured.keys(), ...kept.keys()])) {
            const entry = adopt(pageNumber);
            if (entry) {
                pages.set(pageNumber, entry);
            }
        }
        writeReviewIndex(detectionDocumentSignature, pages);
    }

    function readPageOverrideSignatures() {
        const current = new Map<number, string>();
        for (const pageKey of Object.keys(options.settings.pageOverrides)) {
            const pageNumber = Number(pageKey);
            if (Number.isSafeInteger(pageNumber) && pageNumber >= 1 && pageNumber <= options.totalPages.value) {
                const pageSignature = pageOverrideSignature(pageNumber);
                if (pageSignature !== defaultPageOverrideSignature.value) {
                    current.set(pageNumber, pageSignature);
                }
            }
        }
        return current;
    }

    let observedDocumentSignature = documentSignature.value;
    let observedPageOverrideSignatures = readPageOverrideSignatures();
    let observedTotalPages = options.totalPages.value;

    function resolveDetectionDocumentPageCount(fallback = options.totalPages.value) {
        return detectionDocumentPageCount.value > 0 ? detectionDocumentPageCount.value : fallback;
    }

    function evidenceIsCurrent(documentPageCount = resolveDetectionDocumentPageCount()) {
        // A page record holds a result only while it matches the current
        // options. Page edits remove just that record, while document-wide
        // edits replace the map. The count therefore proves coverage and the
        // scalar document token avoids walking a million-page document.
        return (
            documentPageCount > 0 &&
            (currentPageCount.value === documentPageCount ||
                (detectionEvidenceComplete.value && detectionResultCount.value === documentPageCount)) &&
            detectionDocumentSignature === documentSignature.value &&
            detectionPageOverrideSignatureToken === pageOverrideSignatureToken.value
        );
    }

    function settleTerminalWaiters(jobId: TJobId) {
        for (const settle of terminalWaiters.get(jobId) ?? []) {
            settle();
        }
        terminalWaiters.delete(jobId);
    }

    // Nothing more will arrive for the job: settle its waiters and, unless its
    // terminal state was already accepted, release the guard it holds.
    function abandonUnobservedDetection(jobId: TJobId, cause?: unknown) {
        settleTerminalWaiters(jobId);
        if (lifecycle.isDisposed() || jobId !== currentJobId() || detectionIsTerminal(jobState.value)) {
            return;
        }
        jobState.value = null;
        error.value = formatScanCleanupErrorMessage(t('scanCleanup.errors.detectionSubscriptionFailed'), cause);
        errorCode.value = 'internal';
    }

    function clearDetectionEvidence(keepLayouts = false) {
        placementAnchorCalibrationGeneration += 1;
        detectionResultCount.value = 0;
        detectionDocumentPageCount.value = 0;
        detectionResultStoreId.value = null;
        placementAnchorSummary.value = null;
        placementAnchorCalibrationInFlight.value = false;
        placementAnchorCalibrationError.value = '';
        records.value = new Map(
            keepLayouts
                ? [...detectedLayoutByPage.value].map(([pageNumber, keptLayout]) => [
                      pageNumber,
                      {
                          settled: false,
                          keptLayout,
                      },
                  ])
                : [],
        );
    }

    // No earlier start reply or event can publish into the session afterwards.
    // Waits on the job end now; a job still working is retired, with its own
    // cancellation wait, under the revision it started with.
    function detachDetectionJob(jobRevision: string) {
        const detached = jobState.value;
        requestGeneration += 1;
        if (detached) {
            settleTerminalWaiters(detached.jobId);
        }
        if (detached && !detectionIsTerminal(detached)) {
            void enqueueDetectionRetirement(detached.jobId, jobRevision);
        }
        jobState.value = null;
        error.value = '';
        errorCode.value = null;
        clearDetectionEvidence();
        reviewIndex.value = EMPTY_REVIEW_INDEX;
    }

    function invalidateDetectionEvidence() {
        detachDetectionJob(options.documentRevision.value);
        if (scheduledAutoDetection !== null) {
            clearTimeout(scheduledAutoDetection);
            scheduledAutoDetection = null;
        }
        scheduledAutoDetectionPending.value = false;
        autoPending.value = false;
        const key = options.lifecycleDocumentKey.value;
        if (key !== null) {
            detectionSessionCache.delete(key);
        }
    }

    function clearDetectionEvidenceForPages(pageNumbers: ReadonlySet<number>) {
        // A page edit can change the document top edge. Do not reuse the
        // previous xlarge calibration while replacement detection is pending.
        placementAnchorCalibrationGeneration += 1;
        placementAnchorSummary.value = null;
        placementAnchorCalibrationInFlight.value = false;
        placementAnchorCalibrationError.value = '';
        replaceRecords((next) => {
            for (const pageNumber of pageNumbers) {
                next.delete(pageNumber);
                pagesEditedDuringDetection.add(pageNumber);
            }
        });
    }

    // Records are replaced, never edited, and a document above the streaming
    // limit keeps only the most recently touched pages.
    function replaceRecords(
        update: (next: Map<number, IScanCleanupDetectionPageRecord>) => void,
        documentPageCount = resolveDetectionDocumentPageCount(),
    ) {
        const next = new Map(records.value);
        update(next);
        if (documentPageCount > DETECTION_RESULT_ARRAY_COMPATIBILITY_LIMIT) {
            for (const pageNumber of next.keys()) {
                if (next.size <= DETECTION_PAGE_CACHE_LIMIT) {
                    break;
                }
                next.delete(pageNumber);
            }
        }
        records.value = next;
    }

    function recordResults(
        results: readonly IScanCleanupDetectionResult[],
        settledPageNumbers: readonly number[],
        documentPageCount: number,
    ) {
        const indexed = readReviewIndex(detectionDocumentSignature);
        const reviewUpdates = new Map<number, IScanCleanupIndexedReviewEvidence | null>();
        replaceRecords((next) => {
            const touch = (pageNumber: number, record: IScanCleanupDetectionPageRecord) => {
                next.delete(pageNumber);
                next.set(pageNumber, record);
            };
            for (const result of results) {
                const previous = next.get(result.pageNumber);
                const current =
                    detectionDocumentSignature === documentSignature.value && !pagesEditedDuringDetection.has(result.pageNumber);
                if (current) {
                    reviewUpdates.set(result.pageNumber, reviewEntry(result, indexed.get(result.pageNumber)));
                }
                // A job a settings change outlived still reports pages, but
                // they were measured under the old settings: only the source
                // geometry and the page's settled state carry over.
                touch(
                    result.pageNumber,
                    current
                        ? {
                              settled: true,
                              result,
                              sourcePageMetadata: result.sourcePageMetadata,
                          }
                        : {
                              settled: true,
                              keptLayout: previous?.result?.classification ?? previous?.keptLayout,
                              sourcePageMetadata: result.sourcePageMetadata,
                          },
                );
            }
            for (const pageNumber of settledPageNumbers) {
                touch(pageNumber, {
                    ...next.get(pageNumber),
                    settled: true,
                });
            }
        }, documentPageCount);
        if ([...reviewUpdates].some(([pageNumber, evidence]) => evidence !== null || indexed.has(pageNumber))) {
            const pages = new Map(indexed);
            for (const [pageNumber, evidence] of reviewUpdates) {
                if (evidence === null) {
                    pages.delete(pageNumber);
                } else {
                    pages.set(pageNumber, evidence);
                }
            }
            writeReviewIndex(detectionDocumentSignature, pages);
        }
    }

    function applyResolvedDetectionState(
        state: TScanCleanupDetectionJobState,
        documentPageCount: number,
        completedPageNumbers: readonly number[],
    ) {
        // The state payload carries the latest bounded window of results.
        // Large renderer projections omit completedPageNumbers, but every
        // result is still a settled page.
        recordResults(state.results, completedPageNumbers, documentPageCount);
        if (state.reviewEvidence !== undefined && detectionDocumentSignature === documentSignature.value) {
            adoptReviewEvidence(state.reviewEvidence);
        }
        jobState.value = state;
        if (state.detectionResultStoreId !== undefined) {
            detectionResultStoreId.value = state.detectionResultStoreId;
        } else if (state.status === 'completed') {
            detectionResultStoreId.value = null;
        }
        placementAnchorSummary.value = state.placementAnchorSummary ?? null;
        placementAnchorCalibrationError.value = '';
        if (state.status === 'completed') {
            error.value = '';
            errorCode.value = null;
        }
    }

    function applyState(state: TScanCleanupDetectionJobState | IScanCleanupJobClosure) {
        if (isScanCleanupJobClosure(state)) {
            abandonUnobservedDetection(state.jobId);
            return;
        }
        if (detectionIsTerminal(state)) {
            settleTerminalWaiters(state.jobId);
        }
        if (lifecycle.isDisposed() || state.jobId !== currentJobId()) {
            return;
        }
        const current = jobState.value;
        if (current?.jobId === state.jobId) {
            const currentPhase = detectionPhaseRank(current.progress.stage);
            const nextPhase = detectionPhaseRank(state.progress.stage);
            if (
                state.updatedAtMs < current.updatedAtMs ||
                nextPhase < currentPhase ||
                (nextPhase === currentPhase && state.progress.completedUnits < current.progress.completedUnits)
            ) {
                return;
            }
        }
        const reportedResultCount =
            state.resultCount ?? (state.progress.stage === 'detecting' ? state.progress.completedUnits : detectionResultCount.value);
        // On a hard reopen, detection can publish its first running state
        // before the PDF viewer has finished loading its own page count. The
        // native state already carries the authoritative document size, so it
        // must control renderer retention as soon as it arrives. Otherwise a
        // large document is treated as a small compatibility job and every
        // streamed result remains in renderer maps.
        // A positive native total is the only count that belongs to this
        // detection job. Viewer metadata can still describe the document that
        // was open before a hard reopen, so it must not keep a replacement job
        // in the large-document retention mode.
        const nativePageCount = state.progress.totalUnits > 0 ? state.progress.totalUnits : null;
        const documentPageCount =
            nativePageCount ??
            Math.max(
                options.totalPages.value,
                detectionDocumentPageCount.value,
                state.progress.completedUnits,
                reportedResultCount,
                state.results.length,
            );
        if (nativePageCount !== null) {
            detectionDocumentPageCount.value = nativePageCount;
        } else if (documentPageCount > detectionDocumentPageCount.value) {
            detectionDocumentPageCount.value = documentPageCount;
        }
        detectionResultCount.value = Math.max(detectionResultCount.value, reportedResultCount);
        applyResolvedDetectionState(state, documentPageCount, state.progress.completedPageNumbers ?? []);
        const completedWithCurrentEvidence = state.status === 'completed' && evidenceIsCurrent(documentPageCount);
        if (state.status === 'failed') {
            // A scratch refusal is the one detection failure the user can act
            // on, so it is stated in full instead of a generic headline with
            // the English exception appended to it.
            error.value =
                state.errorCode === 'insufficient-scratch'
                    ? formatScanCleanupScratchMessage(i18n, state.scratchShortfall)
                    : formatScanCleanupErrorByCode(i18n, state.errorCode, state.error);
            errorCode.value = state.errorCode;
        } else if (state.status === 'canceled') {
            error.value = '';
            errorCode.value = null;
        }
        const key = options.lifecycleDocumentKey.value;
        const canCacheCompleted = documentPageCount <= DETECTION_RESULT_ARRAY_COMPATIBILITY_LIMIT || Boolean(state.detectionResultStoreId);
        if (!lifecycle.isDisposed() && key && completedWithCurrentEvidence && canCacheCompleted) {
            detectionSessionCache.set(key, {
                ownerId: options.ownerId,
                documentSignature: detectionDocumentSignature,
                signatureToken: detectionPageOverrideSignatureToken,
                sourcePath: options.sourcePath.value,
                state,
                totalPages: state.progress.totalUnits,
            });
        }
        if (!lifecycle.isDisposed() && state.status === 'completed' && !completedWithCurrentEvidence) {
            jobState.value = null;
            scheduleAutoDetect();
        }
    }

    async function detectAllPages(automatic = false) {
        if (!options.sourcePath.value || !canStartDetection.value) {
            return;
        }
        engaged = true;
        const capability = getScanCleanupCapability();
        if (!capability) {
            return;
        }
        error.value = '';
        errorCode.value = null;
        if (!automatic && options.lifecycleDocumentKey.value) {
            autoDetectionCanceledDocuments.delete(options.lifecycleDocumentKey.value);
        }
        // Layouts measured under the same settings but margins stay until the
        // new job replaces them, as the settings watcher kept them.
        const keepLayouts =
            detectionPageOverrideSignatureToken === pageOverrideSignatureToken.value &&
            withoutMargins(detectionDocumentSignature) === withoutMargins(documentSignature.value);
        captureDetectionSignatures();
        const requestLifecycleKey = options.lifecycleDocumentKey.value;
        const requestSourcePath = options.sourcePath.value;
        const requestDocumentRevision = options.documentRevision.value;
        const generation = ++requestGeneration;
        const isStale = () =>
            lifecycle.isDisposed() ||
            generation !== requestGeneration ||
            requestSourcePath !== options.sourcePath.value ||
            requestDocumentRevision !== options.documentRevision.value;
        jobState.value = null;
        detectionResultStoreId.value = null;
        starting.value = true;
        let result;
        try {
            result = await capability.detectAll(
                toBridgeSafeScanCleanupPayload({
                    sourcePdfPath: requestSourcePath,
                    ownerId: options.ownerId,
                    documentRevision: requestDocumentRevision,
                    options: toPlainScanCleanupOptions(options.settings),
                }),
            );
        } catch (caught) {
            if (isStale()) {
                scheduleAutoDetect();
            } else {
                error.value = formatScanCleanupErrorByCode(i18n, 'internal', caught);
                errorCode.value = 'internal';
            }
            return;
        } finally {
            if (!lifecycle.isDisposed()) {
                starting.value = false;
            }
        }
        if (result.started) {
            // Starting a replacement job retires any prior result store held for
            // this owner in the main process, and the live session has already
            // dropped its previous evidence. Drop retired cache entries here so
            // canceling or remounting cannot restore a dead store or stale state.
            retireScanCleanupDetectionCacheForStartedJob({
                ownerId: options.ownerId,
                lifecycleKeys: [
                    requestLifecycleKey,
                    ...(options.sourcePath.value === requestSourcePath && options.documentRevision.value === requestDocumentRevision
                        ? [options.lifecycleDocumentKey.value]
                        : []),
                ],
            });
        }
        if (isStale()) {
            if (result.started) {
                void enqueueDetectionRetirement(result.jobId, requestDocumentRevision);
            }
            // The identity transition may have tried to schedule the replacement
            // while `starting` still belonged to this request. Make the retry
            // explicit after the stale request releases that gate.
            scheduleAutoDetect();
            return;
        }
        if (!result.started) {
            error.value = formatScanCleanupErrorByCode(i18n, result.errorCode, result.error, result.scratchShortfall);
            errorCode.value = result.errorCode;
            return;
        }
        clearDetectionEvidence(keepLayouts);
        jobState.value = {
            jobId: result.jobId,
            status: 'queued',
            progress: {
                stage: 'queued',
                completedUnits: 0,
                totalUnits: options.totalPages.value,
                percent: 0,
                completedPageNumbers: [],
            },
            results: [],
            updatedAtMs: createEpochMs(0),
        };
        const owner = {
            ownerId: options.ownerId,
            documentRevision: requestDocumentRevision,
        };
        // The reply is the job's snapshot. Null means the job is retired and a
        // rejection means the channel is disconnected.
        let state: TScanCleanupDetectionJobState | null = null;
        let failure: unknown;
        try {
            state = await capability.subscribeDetectionJob(result.jobId, owner);
        } catch (caught) {
            failure = caught;
        }
        if (isStale() || result.jobId !== currentJobId()) {
            return;
        }
        if (state) {
            applyState(state);
            return;
        }
        // A terminal state that arrived as an event during the handshake stays.
        if (detectionIsTerminal(jobState.value)) {
            return;
        }
        // An unobservable job is abandoned at the renderer boundary. The
        // main-process cancel is best effort, but the UI must release its
        // queued/running guard even when the bridge is already gone.
        await Promise.resolve()
            .then(() => capability.cancelDetection(result.jobId, owner))
            .catch(() => false);
        if (!isStale()) {
            abandonUnobservedDetection(result.jobId, failure);
        }
    }

    async function refreshDetection() {
        invalidateDetectionEvidence();
        await waitForDetectionRetirements();
        await detectAllPages(false);
        await waitForTerminal();
    }

    async function refreshPlacementAnchorCalibration() {
        const capability = getScanCleanupCapability();
        const storeId = detectionResultStoreId.value;
        const sourcePdfPath = options.sourcePath.value;
        if (
            !capability?.resolvePlacementAnchorCalibration ||
            storeId === null ||
            sourcePdfPath === null ||
            jobState.value?.status !== 'completed' ||
            !usesScanCleanupInkAlignment(options.settings)
        ) {
            return;
        }
        const generation = ++placementAnchorCalibrationGeneration;
        const signature = currentPlacementAnchorCalibrationSignature();
        placementAnchorCalibrationInFlight.value = true;
        placementAnchorCalibrationError.value = '';
        error.value = '';
        errorCode.value = null;
        placementAnchorSummary.value = null;
        try {
            const calibration = await capability.resolvePlacementAnchorCalibration(
                toBridgeSafeScanCleanupPayload({
                    sourcePdfPath,
                    ownerId: options.ownerId,
                    documentRevision: options.documentRevision.value,
                    detectionResultStoreId: storeId,
                    options: toPlainScanCleanupOptions(options.settings),
                }),
            );
            if (
                lifecycle.isDisposed() ||
                generation !== placementAnchorCalibrationGeneration ||
                storeId !== detectionResultStoreId.value ||
                signature !== currentPlacementAnchorCalibrationSignature()
            ) {
                return;
            }
            if (calibration.summary.identity.calibrationSignature !== signature) {
                throw new Error('Scan cleanup placement calibration returned a stale identity');
            }
            placementAnchorSummary.value = calibration.summary;
        } catch (caught) {
            if (lifecycle.isDisposed() || generation !== placementAnchorCalibrationGeneration || storeId !== detectionResultStoreId.value) {
                return;
            }
            placementAnchorCalibrationError.value = formatScanCleanupErrorByCode(i18n, 'internal', caught);
            error.value = placementAnchorCalibrationError.value;
            errorCode.value = 'internal';
            placementAnchorSummary.value = null;
        } finally {
            if (!lifecycle.isDisposed() && generation === placementAnchorCalibrationGeneration) {
                placementAnchorCalibrationInFlight.value = false;
            }
        }
    }

    async function resolvePlacementAnchorsForPage(pageNumber: number): Promise<IScanCleanupPlacementAnchorCalibration | undefined> {
        const capability = getScanCleanupCapability();
        const storeId = detectionResultStoreId.value;
        const sourcePdfPath = options.sourcePath.value;
        const signature = currentPlacementAnchorCalibrationSignature();
        if (
            !capability?.resolvePlacementAnchorCalibration ||
            storeId === null ||
            sourcePdfPath === null ||
            placementAnchorSummary.value === null ||
            placementAnchorSummary.value.identity.calibrationSignature !== signature ||
            !usesScanCleanupInkAlignment(options.settings)
        ) {
            return undefined;
        }
        const calibration = await capability.resolvePlacementAnchorCalibration(
            toBridgeSafeScanCleanupPayload({
                sourcePdfPath,
                ownerId: options.ownerId,
                documentRevision: options.documentRevision.value,
                detectionResultStoreId: storeId,
                options: toPlainScanCleanupOptions(options.settings),
                pageNumber: requirePageNumber(pageNumber),
            }),
        );
        if (
            lifecycle.isDisposed() ||
            storeId !== detectionResultStoreId.value ||
            signature !== currentPlacementAnchorCalibrationSignature() ||
            calibration.summary.identity.calibrationSignature !== signature
        ) {
            return undefined;
        }
        return calibration;
    }

    async function cancel() {
        const jobId = currentJobId();
        if (!jobId || cancelRequested.value) {
            return;
        }
        const capability = getScanCleanupCapability();
        if (!capability) {
            return;
        }
        const acknowledged = await capability.cancelDetection(jobId, {
            ownerId: options.ownerId,
            documentRevision: options.documentRevision.value,
        });
        // The acknowledgement applies only to the job that is still current.
        const key = options.lifecycleDocumentKey.value;
        if (acknowledged && !lifecycle.isDisposed() && jobId === currentJobId() && key) {
            autoDetectionCanceledDocuments.add(key);
        }
    }

    async function settleCurrentDetection() {
        // Reactive so the wait for `starting` also ends when this wait is
        // finished from outside (unmount).
        const settled = ref(false);
        let targetJobId: TJobId | null = null;
        let terminalWaiter: (() => void) | null = null;
        await new Promise<void>((resolve, reject) => {
            function finish(caught?: unknown) {
                if (settled.value) {
                    return;
                }
                settled.value = true;
                detectionWaitResolvers.delete(finish);
                if (targetJobId && terminalWaiter) {
                    const waiters = terminalWaiters.get(targetJobId);
                    waiters?.delete(terminalWaiter);
                    if (waiters?.size === 0) {
                        terminalWaiters.delete(targetJobId);
                    }
                }
                if (caught === undefined) {
                    resolve();
                } else {
                    reject(caught);
                }
            }

            detectionWaitResolvers.add(finish);
            void (async () => {
                // A start publishes its job in the turn it releases `starting`.
                if (starting.value) {
                    await until(() => settled.value || !starting.value).toBe(true);
                    if (settled.value) {
                        return;
                    }
                }
                targetJobId = currentJobId();
                const targetJobRevision = options.documentRevision.value;
                if (!targetJobId || detectionIsTerminal(jobState.value)) {
                    finish();
                    return;
                }
                const capability = getScanCleanupCapability();
                if (!capability) {
                    finish();
                    return;
                }
                terminalWaiter = () => finish();
                const waiters = terminalWaiters.get(targetJobId) ?? new Set<() => void>();
                waiters.add(terminalWaiter);
                terminalWaiters.set(targetJobId, waiters);
                const latest = await capability.getDetectionJobState(targetJobId, {
                    ownerId: options.ownerId,
                    documentRevision: targetJobRevision,
                });
                if (settled.value) {
                    return;
                }
                if (!latest) {
                    // A subscribed job can briefly be absent from a direct
                    // reconciliation read while its start is publishing; keep
                    // the event waiter in place.
                    return;
                }
                applyState(latest);
            })().catch(finish);
        });
    }

    async function waitForTerminal() {
        // Evidence invalidation clears the completed snapshot before its
        // zero-delay replacement is started. A cleanup click can land in that
        // turn: make the click own the replacement rather than returning from
        // an empty session and misclassifying the transient gap as missing
        // evidence. Acquiring an authoritative source hash can retire that
        // run-owned start in flight, so follow only the replacement explicitly
        // scheduled by the current lifecycle. Terminal failed/canceled states
        // and real start failures remain authoritative and are not retried.
        const waitSourcePath = options.sourcePath.value;
        const waitDocumentRevision = options.documentRevision.value;
        let mayStartMissingDetection = jobState.value === null;
        const belongsToWaitedDocument = () =>
            waitSourcePath === options.sourcePath.value && waitDocumentRevision === options.documentRevision.value;
        // A run owns this wait even when its workspace is hidden. Disposal and
        // document identity still end the wait.
        while (!lifecycle.isDisposed() && belongsToWaitedDocument()) {
            if (terminalStatus.value !== null) {
                return;
            }
            if (detectionIsTerminal(jobState.value)) {
                // Completed evidence an edit in this turn made stale: the
                // batched watcher has not run yet, so invalidate it here and
                // let this wait own the replacement.
                reconcileDetectionSignatures();
                mayStartMissingDetection = true;
            }
            if (jobState.value === null && !starting.value) {
                if (!mayStartMissingDetection || error.value || getScanCleanupCapability() === null) {
                    return;
                }
                if (scheduledAutoDetection !== null) {
                    clearTimeout(scheduledAutoDetection);
                    scheduledAutoDetection = null;
                    scheduledAutoDetectionPending.value = false;
                    autoPending.value = false;
                }
                await waitForDetectionRetirements();
                if (!belongsToWaitedDocument() || Boolean(lifecycle.isDisposed())) {
                    return;
                }
                const generation = requestGeneration;
                mayStartMissingDetection = false;
                await detectAllPages(false);
                if (!belongsToWaitedDocument() || Boolean(terminalStatus.value)) {
                    return;
                }
                if (jobState.value === null) {
                    const replacementScheduled = Boolean(scheduledAutoDetection) || generation !== requestGeneration;
                    if (!replacementScheduled || error.value) {
                        return;
                    }
                    mayStartMissingDetection = true;
                    continue;
                }
            }
            await settleCurrentDetection();
            if (!belongsToWaitedDocument() || Boolean(terminalStatus.value)) {
                return;
            }
            if (jobState.value === null && scheduledAutoDetection !== null && !error.value) {
                mayStartMissingDetection = true;
                continue;
            }
            return;
        }
    }

    function cacheIsFresh(entry: IDetectionSessionCacheEntry, lifecycleDocumentKey: string) {
        const documentIdentity = lifecycleDocumentKey.split('\u0000', 1)[0] ?? '';
        const authoritativeIdentity =
            isScanCleanupSourceSha256(options.sourceSha256.value) && documentIdentity === options.sourceSha256.value.toLowerCase();
        const documentPageCount = options.totalPages.value > 0 ? options.totalPages.value : entry.totalPages;
        // Vue publishes path, key and hash separately: a key that still names
        // the previous source must not restore its evidence for this path.
        if (
            documentPageCount <= 0 ||
            entry.sourcePath !== options.sourcePath.value ||
            entry.totalPages !== documentPageCount ||
            entry.documentSignature !== documentSignature.value ||
            entry.signatureToken !== pageOverrideSignatureToken.value ||
            entry.state.status !== 'completed'
        ) {
            return false;
        }
        if (entry.state.detectionResultStoreId) {
            // Main leases a detection result store only to the ownerId that
            // produced it, so cross-owner restores cannot reuse it even on a
            // matching source SHA-256.
            return (
                entry.ownerId === options.ownerId &&
                entry.state.progress.totalUnits === documentPageCount &&
                entry.state.resultCount === documentPageCount
            );
        }
        return (
            (authoritativeIdentity || entry.ownerId === options.ownerId) &&
            documentPageCount <= DETECTION_RESULT_ARRAY_COMPATIBILITY_LIMIT &&
            entry.state.results.length === documentPageCount
        );
    }

    function restoreSession(key: string | null) {
        if (key === null) {
            return false;
        }
        captureDetectionSignatures();
        const cached = detectionSessionCache.get(key);
        if (!cached || !cacheIsFresh(cached, key)) {
            return false;
        }
        detectionResultCount.value = cached.state.resultCount ?? cached.state.results.length;
        detectionDocumentPageCount.value = cached.totalPages;
        records.value = new Map();
        reviewIndex.value = EMPTY_REVIEW_INDEX;
        applyResolvedDetectionState(cached.state, cached.totalPages, []);
        return true;
    }

    async function maybeAutoDetect() {
        const key = options.lifecycleDocumentKey.value;
        if (options.active() && options.sourcePath.value) {
            engaged = true;
        }
        if (
            lifecycle.isDisposed() ||
            !(options.active() || engaged) ||
            !options.sourcePath.value ||
            !canStart.value ||
            terminalStatus.value === 'completed' ||
            restoreSession(key) ||
            (key !== null && autoDetectionCanceledDocuments.has(key))
        ) {
            autoPending.value = false;
            return;
        }
        autoPending.value = true;
        try {
            await detectAllPages(true);
        } finally {
            autoPending.value = false;
        }
    }

    function scheduleAutoDetect() {
        if (lifecycle.isDisposed() || scheduledAutoDetection !== null) {
            return;
        }
        const key = options.lifecycleDocumentKey.value;
        scheduledAutoDetectionPending.value =
            (options.active() || engaged) &&
            Boolean(options.sourcePath.value) &&
            canStart.value &&
            terminalStatus.value !== 'completed' &&
            (key === null || !autoDetectionCanceledDocuments.has(key));
        const generation = requestGeneration;
        const scheduled = setTimeout(async () => {
            await waitForDetectionRetirements();
            if (scheduledAutoDetection !== scheduled) {
                return;
            }
            scheduledAutoDetection = null;
            if (generation !== requestGeneration) {
                scheduledAutoDetectionPending.value = false;
                scheduleAutoDetect();
                return;
            }
            void maybeAutoDetect();
            scheduledAutoDetectionPending.value = false;
        }, 0);
        scheduledAutoDetection = scheduled;
    }

    onMounted(() => {
        stopSubscription = getScanCleanupCapability()?.onDetectionJobState(applyState) ?? null;
        void maybeAutoDetect();
    });
    // One synchronous transition over the source identity. Vue assigns the
    // path, revision, legacy key and hash as separate props, so the first
    // change detaches the old job before any read, Run click or event.
    watch(
        [options.sourcePath, options.documentRevision, options.lifecycleDocumentKey, options.sourceSha256],
        ([sourcePath, documentRevision, key, sourceSha256], [previousSourcePath, previousDocumentRevision, previousKey]) => {
            // A hash published for the same path and revision only renames the
            // cache entry: the native job, its waiters and its evidence stay.
            const promoted = promoteScanCleanupDetectionState({
                provisionalLifecycleKey: previousKey,
                authoritativeLifecycleKey: key,
                sourcePath,
                sourceSha256,
                documentRevision,
            });
            if (!promoted) {
                const sameSourceRevision =
                    sourcePath !== null && sourcePath === previousSourcePath && documentRevision === previousDocumentRevision;
                if (!sameSourceRevision) {
                    engaged = Boolean(options.active() && sourcePath);
                }
                detachDetectionJob(previousDocumentRevision);
                // The workspace can stay mounted while its document is closed,
                // and closing can clear the path before the legacy key. A panel
                // unmount alone keeps the entry for a later reopen.
                if (sourcePath === null) {
                    discardScanCleanupDetectionStateForAliases([...documentAliases]);
                }
                // A new source releases the previous document's aliases, so
                // closing the new one keeps that document's restore entry.
                if (sourcePath !== previousSourcePath) {
                    documentAliases.clear();
                }
            }
            if (!promoted || jobState.value === null) {
                autoPending.value = Boolean((options.active() || engaged) && sourcePath && options.documentSettingsReady.value);
                scheduleAutoDetect();
            }
        },
        { flush: 'sync' },
    );
    // Aliases, superseded entries and the settings baseline follow the settled
    // tuple: a half-published path and legacy key name no document, and the
    // document settings for a new key load in this same flush.
    watch(
        options.lifecycleDocumentKey,
        (key, previousKey) => {
            const promoted = isScanCleanupLifecycleIdentityPromotion(
                previousKey,
                key,
                options.sourcePath.value,
                options.sourceSha256.value,
                options.documentRevision.value,
            );
            const sourceChanged = Boolean(options.sourcePath.value && options.sourcePath.value !== rememberedSourcePath && !promoted);
            if (sourceChanged) {
                documentAliases.clear();
            }
            rememberedSourcePath = options.sourcePath.value;
            // A promotion owns both spellings of one document. On a real source
            // switch, retaining the previous document here would let closing the
            // new document evict an unrelated recent restore entry.
            if (!sourceChanged) {
                rememberDocumentAliases(previousKey);
            }
            rememberDocumentAliases(key);
            if (promoted) {
                return;
            }
            if (key === null) {
                discardScanCleanupDetectionStateForAliases([...documentAliases]);
                documentAliases.clear();
            }
            retireSupersededScanCleanupDetectionState(key);
            observedDocumentSignature = documentSignature.value;
            observedPageOverrideSignatures = readPageOverrideSignatures();
            observedTotalPages = options.totalPages.value;
        },
        { immediate: true },
    );
    // Recommendations are page diagnostics and survive output-mode changes.
    // Switching back to automatic mode must have usable recommendations, so a
    // previously canceled or stranded detection is rescheduled here.
    watch(
        [
            options.active,
            options.documentSettingsReady,
            options.isRunning,
            () => options.settings.outputMode === 'auto' && options.settings.preserveOriginalQuality !== true,
        ],
        ([active, settingsReady, running, automaticMode], [wasActive, wasSettingsReady, wasRunning, wasAutomaticMode]) => {
            const becameActive = active && !wasActive;
            const settingsBecameReady = settingsReady && !wasSettingsReady;
            const runEnded = !running && wasRunning;
            const enteredAutomaticMode = automaticMode && !wasAutomaticMode;
            if (active && options.sourcePath.value) {
                engaged = true;
            }
            if (enteredAutomaticMode) {
                const key = options.lifecycleDocumentKey.value;
                if (key !== null) {
                    autoDetectionCanceledDocuments.delete(key);
                }
            }
            if (becameActive || settingsBecameReady || runEnded || enteredAutomaticMode) {
                scheduleAutoDetect();
            }
        },
    );
    // Settings, page edits and page count invalidate evidence. The watcher
    // batches edits; a wait that finds stale completed evidence runs it now.
    function reconcileDetectionSignatures() {
        const currentDocumentSignature = documentSignature.value;
        const currentTotalPages = options.totalPages.value;
        const currentPageSignatures = readPageOverrideSignatures();
        const documentChanged = currentDocumentSignature !== observedDocumentSignature;
        const pageCountChanged =
            currentTotalPages !== observedTotalPages &&
            !(observedTotalPages === 0 && detectionDocumentPageCount.value === currentTotalPages);
        const changedPages = new Set<number>();
        for (const pageNumber of new Set([...observedPageOverrideSignatures.keys(), ...currentPageSignatures.keys()])) {
            if (observedPageOverrideSignatures.get(pageNumber) !== currentPageSignatures.get(pageNumber)) {
                changedPages.add(pageNumber);
            }
        }
        if (pageCountChanged) {
            reviewIndex.value = EMPTY_REVIEW_INDEX;
        }
        if (documentChanged || pageCountChanged) {
            // Margins are applied after a page is split, so a change to
            // them alone keeps every page's layout: the matched page stays
            // measurable while detection measures the content again.
            clearDetectionEvidence(
                !pageCountChanged &&
                    changedPages.size === 0 &&
                    withoutMargins(currentDocumentSignature) === withoutMargins(observedDocumentSignature),
            );
        } else {
            if (changedPages.size > 0) {
                clearDetectionEvidenceForPages(changedPages);
            }
        }
        observedDocumentSignature = currentDocumentSignature;
        observedPageOverrideSignatures = currentPageSignatures;
        observedTotalPages = currentTotalPages;
        if (!documentChanged && !pageCountChanged && changedPages.size === 0) {
            return;
        }
        const key = options.lifecycleDocumentKey.value;
        if (key !== null) {
            const cached = detectionSessionCache.get(key);
            if (cached && !cacheIsFresh(cached, key)) {
                detectionSessionCache.delete(key);
            }
        }
        if (!isDetecting.value) {
            jobState.value = null;
            scheduleAutoDetect();
        }
    }
    watch([documentSignature, pageOverrideSignatureToken, options.totalPages], reconcileDetectionSignatures);
    watch([() => currentPlacementAnchorCalibrationSignature(), detectionResultStoreId, () => jobState.value?.status], () => {
        const currentSignature = currentPlacementAnchorCalibrationSignature();
        if (
            jobState.value?.status === 'completed' &&
            detectionResultStoreId.value !== null &&
            usesScanCleanupInkAlignment(options.settings) &&
            placementAnchorSummary.value?.identity.calibrationSignature !== currentSignature
        ) {
            void refreshPlacementAnchorCalibration();
        }
    });
    onBeforeUnmount(() => {
        lifecycle.dispose();
        for (const finish of [...detectionRetirementFinishes]) {
            finish();
        }
        for (const timeout of detectionRetirementTimeouts) {
            clearTimeout(timeout);
        }
        detectionRetirementTimeouts.clear();
        for (const finish of [...detectionWaitResolvers]) {
            finish();
        }
        if (scheduledAutoDetection !== null) {
            clearTimeout(scheduledAutoDetection);
            scheduledAutoDetection = null;
        }
        scheduledAutoDetectionPending.value = false;
        stopSubscription?.();
        const jobId = currentJobId();
        if (jobId && isDetecting.value) {
            void getScanCleanupCapability()
                ?.cancelDetection(jobId, {
                    ownerId: options.ownerId,
                    documentRevision: options.documentRevision.value,
                })
                .catch(() => undefined);
        }
    });

    function getPreviewPageEvidence(pageNumber: number): IScanCleanupPreviewPageEvidence | undefined {
        const result = records.value.get(pageNumber)?.result;
        if (!result) {
            return undefined;
        }
        return {
            ...(result.documentPrior == null ? {} : { documentPrior: result.documentPrior }),
            ...(result.pagePlanEvidence === undefined ? {} : { pagePlanEvidence: result.pagePlanEvidence }),
            ...(result.recommendedOutputMode === undefined ? {} : { recommendedOutputMode: result.recommendedOutputMode }),
            ...(result.softAlphaForegroundRecommendation === undefined
                ? {}
                : { softAlphaForegroundRecommendation: result.softAlphaForegroundRecommendation }),
        };
    }

    function resolveConversionEvidence(
        pageNumbers: readonly number[] | null,
        resolveOptions?: { includeLegacyRequestFields?: boolean },
    ): IScanCleanupConversionEvidence {
        const currentRecords = records.value;
        const layouts = authoritativeLayoutByPage.value;
        const pagePlanEvidenceByPage = new Map<number, IScanCleanupPagePlanEvidence>();
        const recommendedOutputModeByPage = new Map<number, TScanCleanupOutputMode>();
        const collectPage = (pageNumber: number, record: IScanCleanupDetectionPageRecord | undefined) => {
            const evidence = record?.result?.pagePlanEvidence;
            if (evidence !== undefined && layouts.get(pageNumber) === evidence.layoutClassification) {
                pagePlanEvidenceByPage.set(pageNumber, evidence);
            }
            const recommendedOutputMode = record?.result?.recommendedOutputMode;
            if (recommendedOutputMode !== undefined) {
                recommendedOutputModeByPage.set(pageNumber, recommendedOutputMode);
            }
        };
        if (pageNumbers === null) {
            for (const [pageNumber, record] of currentRecords) {
                collectPage(pageNumber, record);
            }
        } else {
            for (const pageNumber of pageNumbers) {
                collectPage(pageNumber, currentRecords.get(pageNumber));
            }
        }
        if (!resolveOptions?.includeLegacyRequestFields) {
            return {
                pagePlanEvidenceByPage,
                pagePlanEvidenceCount: pagePlanEvidenceByPage.size,
                recommendedOutputModeByPage,
                recommendedOutputModeCount: recommendedOutputModeByPage.size,
            };
        }
        const byPage = <T>(selector: (record: IScanCleanupDetectionPageRecord) => T | null | undefined) => {
            const selected = selectScanCleanupDetectionByPage(currentRecords, selector);
            return selected.size === 0 ? undefined : Object.fromEntries(selected);
        };
        const outputModeRecommendations = byPage((record) => record.result?.recommendedOutputMode);
        const softAlphaForegroundRecommendations = byPage((record) => record.result?.softAlphaForegroundRecommendation);
        const sourcePageMetadataByPage = byPage((record) => record.sourcePageMetadata);
        const documentPriorByPage = byPage((record) => record.result?.documentPrior);
        return {
            pagePlanEvidenceByPage,
            pagePlanEvidenceCount: pagePlanEvidenceByPage.size,
            recommendedOutputModeByPage,
            recommendedOutputModeCount: recommendedOutputModeByPage.size,
            legacyRequestFields: {
                ...(outputModeRecommendations === undefined ? {} : { outputModeRecommendations }),
                ...(softAlphaForegroundRecommendations === undefined ? {} : { softAlphaForegroundRecommendations }),
                layoutByPage: toScanCleanupLayoutByPage(layouts),
                ...(sourcePageMetadataByPage === undefined ? {} : { sourcePageMetadataByPage }),
                ...(documentPriorByPage === undefined ? {} : { documentPriorByPage }),
                ...(pagePlanEvidenceByPage.size === 0 ? {} : { pagePlanEvidenceByPage: Object.fromEntries(pagePlanEvidenceByPage) }),
            },
        };
    }

    const pagePlanEvidenceByPage = computed<Record<string, IScanCleanupPagePlanEvidence> | undefined>(() => {
        if (detectionResultStoreId.value !== null) {
            return undefined;
        }
        const currentRecords = records.value;
        if (currentRecords.size === 0 || currentRecords.size > SCAN_CLEANUP_INPUT_MAX_PAGE_ENTRIES) {
            return undefined;
        }
        const layouts = authoritativeLayoutByPage.value;
        const selected: Record<string, IScanCleanupPagePlanEvidence> = {};
        let count = 0;
        for (const [pageNumber, record] of currentRecords) {
            const evidence = record.result?.pagePlanEvidence;
            if (evidence !== undefined && layouts.get(pageNumber) === evidence.layoutClassification) {
                selected[String(pageNumber)] = evidence;
                count += 1;
            }
        }
        return count === 0 ? undefined : selected;
    });

    return {
        activePages: computed<ReadonlySet<number>>(() => {
            if (!isDetecting.value) {
                return new Set();
            }
            const total = resolveDetectionDocumentPageCount();
            return new Set(
                (jobState.value?.progress.activePageNumbers ?? []).filter((pageNumber) => pageNumber >= 1 && pageNumber <= total),
            );
        }),
        authoritativeLayoutByPage,
        blankPageCount,
        canDetectAll,
        cancel,
        cancelRequested,
        confidenceByPage,
        detectAllPages,
        documentCanvasSignature,
        detectionEvidenceComplete,
        detectionResultStoreId: computed(() => detectionResultStoreId.value),
        getPreviewPageEvidence,
        inkSheets,
        pagePlanEvidenceByPage,
        placementAnchorSummary: computed(() => placementAnchorSummary.value),
        placementAnchorCalibrationError,
        placementAnchorCalibrationPending,
        resolveConversionEvidence,
        resolvePlacementAnchorsForPage,
        error,
        errorCode,
        layoutDetectionComplete,
        maybeAutoDetect,
        outputEstimate,
        pending,
        scheduledPending,
        jobProgress,
        analyzedPages,
        refreshDetection,
        recommendedOutputModeByPage,
        recommendedOutputModeConfidenceByPage,
        recommendedOutputModeReasonByPage,
        reviewEvidenceByPage,
        layoutReviewByPage,
        /** What causes the matched page size, as the completed job that settled it reported it. */
        matchedSizeReview: computed(() => (jobState.value?.status === 'completed' ? (jobState.value.matchedSizeReview ?? null) : null)),
        settledPages,
        textAxisByPage,
        terminalStatus,
        waitForTerminal,
    };
};
