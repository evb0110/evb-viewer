// @vitest-environment happy-dom
import { projectScanCleanupDetectionStateForRenderer } from '@contracts/scan-cleanup/projectScanCleanupDetectionStateForRenderer';

import { FULL_SCAN_CLEANUP_SUPPORT } from '@contracts/scan-cleanup/scanCleanupPlatformFeature';
import type * as TViMockOriginalModule from '@app/composables/useTypedI18n';

import { afterEach, beforeEach, describe, expect, it, onTestFinished, vi } from 'vitest';
import { createApp, defineComponent, h, nextTick, provide, ref, watch } from 'vue';
import {
    scanCleanupSourceIdentityKey,
    type IScanCleanupSourceIdentity,
} from '@app/modules/scan-cleanup/composables/useScanCleanupSourceSha256';
import type { TDocumentRef } from '@contracts/documentRef';
import { requireDocumentRef } from '@contracts/documentRef';
import type { TJobId } from '@contracts/shared';
import { requireJobId } from '@contracts/shared';
import { requireEpochMs } from '@contracts/timestamps';
import * as platform from '@app/utils/platform';
import { createDefaultScanCleanupSettingsFile } from '@contracts/scan-cleanup/scanCleanupSettings';
import { createScanCleanupPageOverride } from '@contracts/scan-cleanup/scanCleanupPageOverrides';
import {
    createScanCleanupDetectionSignature,
    createScanCleanupMatchedSizeSignature,
    createScanCleanupPlacementAnchorCalibrationSignature,
} from '@contracts/scan-cleanup/createScanCleanupDetectionSignature';
import { toPlainScanCleanupOptions } from '@contracts/scan-cleanup/scanCleanupSettings';
import type { IScanCleanupMatchedSizeReview } from '@contracts/scan-cleanup/scanCleanupMatchedSizeReview';
import { requirePageNumber } from '@contracts/pageNumbers';
import type {
    IScanCleanupCapability,
    IScanCleanupOptions,
    IScanCleanupPlacementAnchorCalibration,
    IScanCleanupPlacementAnchorCalibrationRequest,
    IScanCleanupPagePlanEvidence,
    IScanCleanupPlacementAnchorSummary,
    IScanCleanupPreviewResult,
    TScanCleanupDetectionJobState,
    TScanCleanupJobState,
    TScanCleanupPageOutputMapping,
} from '@contracts/scan-cleanup/electronApiScanCleanup';
import { useScanCleanupWorkspaceSession } from '@app/modules/scan-cleanup/composables/useScanCleanupWorkspaceSession';
import { createScanCleanupPreviewCacheKey } from '@app/modules/scan-cleanup/composables/useScanCleanupPreviewSession';
import {
    scanCleanupAutoDetectionCanceledDocuments,
    scanCleanupDetectionSessionCache,
} from '@app/modules/scan-cleanup/runtime/scanCleanupDetectionSessionCache';
import {
    flushScanCleanupDocumentPreferencesStore,
    resetScanCleanupPreferencesStore,
} from '@app/modules/scan-cleanup/runtime/scanCleanupPreferencesStore';
import {
    getScanCleanupRunErrorCode,
    getScanCleanupRunError,
    scanCleanupRun,
    setScanCleanupRunError,
} from '@app/modules/scan-cleanup/runtime/scanCleanupRunCoordinator';
import { encodeSerializableErrorEnvelope } from '@contracts/serializableError';
import type { IScanCleanupJobClosure } from '@contracts/scan-cleanup/ipc';

const capability = vi.hoisted(() => ({ value: null as IScanCleanupCapability | null }));
vi.mock('@app/utils/getScanCleanupCapability', () => ({ getScanCleanupCapability: () => capability.value }));
vi.mock('@app/composables/useTypedI18n', async (importOriginal_1) => ({
    ...(await importOriginal_1<typeof TViMockOriginalModule>()),
    useTypedI18n: () => ({
        locale: { value: 'en' },
        t: (key: string, values?: Record<string, unknown>) => {
            if (key === 'scanCleanup.detectAll.preAnalyzing') {
                return 'Pre-analyzing pages';
            }
            if (key === 'scanCleanup.runCount') {
                return `${String(values?.completed)} of ${String(values?.total)} pages`;
            }
            if (key === 'scanCleanup.runStatus') {
                return `${String(values?.phase)} — ${String(values?.counter)}`;
            }
            if (key === 'scanCleanup.etaMinutes') {
                return `Current task: about ${String(values?.minutes)} min`;
            }
            if (key === 'scanCleanup.etaSeconds') {
                return `Current task: about ${String(values?.seconds)} sec`;
            }
            if (key === 'scanCleanup.runProgress.assembling') {
                return 'Building PDF';
            }
            if (key === 'scanCleanup.runProgress.handoff') {
                return 'Opening result';
            }
            return values?.output === undefined ? key : `${key}:${String(values.output)}`;
        },
    }),
}));

function previewResult(
    pageNumber: number,
    classification: IScanCleanupPreviewResult['pageMetadata']['layoutClassification'],
    totalPages = 3,
): IScanCleanupPreviewResult {
    return {
        pageNumber: requirePageNumber(pageNumber),
        totalPages,
        rawImageData: new Uint8Array([1]),
        rawWidthPx: 1,
        rawHeightPx: 1,
        pageMetadata: {
            canvasScope: 'page',
            layoutClassification: classification,
            layoutConfidence: 0.9,
            cutterXPx: null,
            rotationDegrees: 0,
            excluded: false,
            blankOutputsSkipped: 0,
            tier1Verdict: classification,
            reconciled: false,
            clusterAgreement: 0,
        },
        outputs: [],
        basePreviewId: `base-${String(pageNumber)}`,
    };
}

function scanCleanupOptions(): IScanCleanupOptions {
    return {
        preserveOriginalQuality: false,
        layoutMode: 'auto',
        outputMode: 'bw',
        readingOrder: 'ltr',
        thickness: 0,
        crop: true,
        matchPageSize: true,
        pageAlignment: 'top-center',
        marginsMm: {
            leftMm: 5,
            topMm: 5,
            rightMm: 5,
            bottomMm: 5,
        },
        despeckle: true,
        skipBlankPages: false,
        pageOverrides: {},
    };
}

function inkPlacementOptions() {
    const options = scanCleanupOptions();
    options.pageAlignment = 'ink';
    return options;
}

function detectionState(jobId: string, status: 'queued' | 'completed' | 'canceled', totalPages = 3): TScanCleanupDetectionJobState {
    const results =
        status === 'queued'
            ? []
            : Array.from({ length: totalPages }, (_, index) => ({
                  pageNumber: requirePageNumber(index + 1),
                  classification: 'single-uncut-page' as const,
                  confidence: 0.9,
                  cutterXPx: null,
                  tier1Verdict: 'single-uncut-page' as const,
                  reconciled: false,
                  clusterAgreement: 0,
                  documentPrior: null,
                  ...(status === 'completed'
                      ? {
                            pagePlanEvidence: {
                                pageNumber: requirePageNumber(index + 1),
                                rotationDegrees: 0,
                                layoutClassification: 'single-uncut-page' as const,
                                outputs: {},
                            } satisfies IScanCleanupPagePlanEvidence,
                        }
                      : {}),
              }));
    return {
        jobId: requireJobId(jobId),
        status,
        progress: {
            stage: 'detecting',
            completedUnits: results.length,
            totalUnits: totalPages,
            percent: (results.length / totalPages) * 100,
            completedPageNumbers: results.map((result) => result.pageNumber),
        },
        results,
        updatedAtMs: requireEpochMs(Date.now()),
    };
}

function placementAnchorSummary(anchorY: number, options: IScanCleanupOptions = inkPlacementOptions()): IScanCleanupPlacementAnchorSummary {
    return {
        schemaVersion: 1,
        sampleCount: 1_025,
        referenceHeightPoints: 792,
        toleranceNormalized: 0.014,
        // Marks which calibration is installed; the renderer reads anchors
        // from the per-page calibration, not from the summary.
        topEdgeNormalized: anchorY,
        identity: placementAnchorIdentity(options),
        clusters: [
            {
                startNormalized: 0.1,
                endNormalized: 0.1,
                valueNormalized: 0.1,
                size: 1,
            },
        ],
    };
}

function placementAnchorIdentity(options: IScanCleanupOptions = inkPlacementOptions()) {
    return {
        documentRevision: 'revision-1',
        detectionSignature: createScanCleanupDetectionSignature(options),
        calibrationSignature: createScanCleanupPlacementAnchorCalibrationSignature(options),
    };
}

function placementAnchorCalibration(
    anchorY: number,
    options: IScanCleanupOptions = inkPlacementOptions(),
): IScanCleanupPlacementAnchorCalibration {
    return {
        summary: placementAnchorSummary(anchorY, options),
        placementAnchors: { full: { yNormalized: anchorY } },
    };
}

function setPlacementAnchorCalibrationCapability(
    capabilityValue: IScanCleanupCapability,
    resolve: NonNullable<IScanCleanupCapability['resolvePlacementAnchorCalibration']>,
) {
    Reflect.set(capabilityValue, 'resolvePlacementAnchorCalibration', resolve);
}

function completedLargeDetectionState(summary = placementAnchorSummary(0)): TScanCleanupDetectionJobState {
    const state = detectionState('detect-1', 'completed', 1_025);
    state.progress = {
        ...state.progress,
        completedUnits: 1_025,
        totalUnits: 1_025,
        percent: 100,
    };
    state.resultCount = 1_025;
    state.detectionResultStoreId = 'calibration-store';
    state.placementAnchorSummary = summary;
    return state;
}

function capabilityHarness() {
    let nextJob = 0;
    let detectionListener: (state: TScanCleanupDetectionJobState | IScanCleanupJobClosure) => void = () => undefined;
    let runListener: (state: TScanCleanupJobState) => void = () => undefined;
    const value: IScanCleanupCapability = {
        getSupport: () => FULL_SCAN_CLEANUP_SUPPORT,
        preview: vi.fn(async () => {
            throw new DOMException('Superseded', 'AbortError');
        }),
        cancelPreview: vi.fn(async () => true),
        detectAll: vi.fn(async () => ({
            started: true as const,
            jobId: requireJobId(`detect-${++nextJob}`),
        })),
        cancelDetection: vi.fn(async () => true),
        getDetectionJobState: vi.fn(async () => null),
        subscribeDetectionJob: vi.fn(async (jobId) => detectionState(jobId, 'queued')),
        start: vi.fn(),
        cancel: vi.fn(),
        getJobState: vi.fn(),
        subscribeJob: vi.fn(),
        reconnectJob: vi.fn(),
        pruneGeneratedOutputs: vi.fn(),
        onPreviewRaw: vi.fn(() => () => undefined),
        onJobState: vi.fn((listener) => {
            runListener = listener;
            return () => {
                runListener = () => undefined;
            };
        }),
        onDetectionJobState: vi.fn((listener) => {
            detectionListener = listener;
            return () => {
                detectionListener = () => undefined;
            };
        }),
        onSettingsChanged: vi.fn(() => () => undefined),
    };
    return {
        emitDetection: (state: TScanCleanupDetectionJobState | IScanCleanupJobClosure) => detectionListener(state),
        emitRun: (state: TScanCleanupJobState) => runListener(state),
        value,
    };
}

function isDetectionActive(detection: ReturnType<typeof useScanCleanupWorkspaceSession>['detection']) {
    return detection.pending.value && detection.jobProgress.value !== null && detection.terminalStatus.value === null;
}

function mountSession(
    documentKey: string,
    overrides: {
        active?: () => boolean;
        currentPage?: () => number;
        documentKey?: () => string | null;
        documentRevision?: () => string | null;
        holdSameKeyRebuild?: () => boolean;
        initialPreviewPage?: () => number | undefined;
        ownerId?: () => string;
        pageMapping?: () => TScanCleanupPageOutputMapping | null | undefined;
        sourcePath?: () => TDocumentRef | null;
        sourceSha256?: () => string | null;
        sourceIdentity?: IScanCleanupSourceIdentity;
        totalPages?: () => number;
    } = {},
) {
    let session: ReturnType<typeof useScanCleanupWorkspaceSession> | null = null;
    const host = document.createElement('div');
    document.body.append(host);
    const Child = defineComponent({
        setup() {
            session = useScanCleanupWorkspaceSession({
                active: overrides.active ?? (() => true),
                sourcePath: overrides.sourcePath ?? (() => requireDocumentRef(`/docs/${documentKey}.pdf`)),
                documentKey: overrides.documentKey ?? (() => documentKey),
                ...(overrides.documentRevision === undefined ? {} : { documentRevision: overrides.documentRevision }),
                ...(overrides.holdSameKeyRebuild === undefined ? {} : { holdSameKeyRebuild: overrides.holdSameKeyRebuild }),
                ...(overrides.sourceSha256 === undefined ? {} : { sourceSha256: overrides.sourceSha256 }),
                currentPage: overrides.currentPage ?? (() => 1),
                totalPages: overrides.totalPages ?? (() => 3),
                ...(overrides.initialPreviewPage === undefined ? {} : { initialPreviewPage: overrides.initialPreviewPage }),
                ...(overrides.ownerId === undefined ? {} : { ownerId: overrides.ownerId }),
                ...(overrides.pageMapping === undefined ? {} : { pageMapping: overrides.pageMapping }),
            });
            return () => h('div');
        },
    });
    const app = createApp(
        defineComponent({
            setup() {
                if (overrides.sourceIdentity !== undefined) {
                    provide(scanCleanupSourceIdentityKey, overrides.sourceIdentity);
                }
                return () => h(Child);
            },
        }),
    );
    app.mount(host);
    return {
        get session() {
            return session!;
        },
        unmount() {
            app.unmount();
            host.remove();
        },
    };
}

type TMountedSession = ReturnType<typeof mountSession>;

// A matched-size review exactly as the host names it for this session's
// current settings, unless a test overrides part of its identity.
function matchedSizeReviewFor(
    mounted: TMountedSession,
    documentRevision: string,
    entries: IScanCleanupMatchedSizeReview['entries'],
    overrides: Partial<Pick<IScanCleanupMatchedSizeReview, 'settled'>> & Partial<IScanCleanupMatchedSizeReview['identity']> = {},
): IScanCleanupMatchedSizeReview {
    return {
        identity: {
            ownerId: overrides.ownerId ?? mounted.session.run.ownerId,
            documentRevision: overrides.documentRevision ?? documentRevision,
            matchedSizeSignature:
                overrides.matchedSizeSignature ??
                createScanCleanupMatchedSizeSignature(toPlainScanCleanupOptions(mounted.session.settings.values)),
        },
        appliedPolicy: 'cropped-matched',
        settled: overrides.settled ?? true,
        targetWidthPoints: 890,
        targetHeightPoints: 686,
        referenceWidthPoints: 470,
        referenceHeightPoints: 686,
        entries,
        totalCount: entries.length,
    };
}

function wideDriver(pageNumber: number, widthPoints = 890): IScanCleanupMatchedSizeReview['entries'][number] {
    return {
        pageNumber: requirePageNumber(pageNumber),
        half: 'whole',
        axes: 'width',
        role: 'sets-size',
        widthPoints,
        heightPoints: 686,
    };
}

describe('scan cleanup workspace session detection guidance', () => {
    beforeEach(() => {
        const previousIndexedDb = globalThis.indexedDB;
        onTestFinished(() => {
            vi.stubGlobal('indexedDB', previousIndexedDb);
        });
        resetScanCleanupPreferencesStore();
        localStorage.clear();
        scanCleanupAutoDetectionCanceledDocuments.clear();
        scanCleanupDetectionSessionCache.clear();
        scanCleanupRun.activeJobId = null;
        scanCleanupRun.inFlight = false;
        scanCleanupRun.workspaceOwnerIds.clear();
        scanCleanupRun.jobState = null;
        scanCleanupRun.lastError = null;
        scanCleanupRun.ownerDocumentRef = null;
        scanCleanupRun.ownerDocumentRevision = null;
        scanCleanupRun.ownerId = null;
        scanCleanupRun.pendingDocumentRef = null;
    });

    afterEach(() => {
        capability.value = null;
    });

    it('blocks only an all-blank target confirmed by the current preview', async () => {
        const harness = capabilityHarness();
        capability.value = harness.value;
        vi.mocked(harness.value.preview).mockImplementation(async (request) => {
            const preview = previewResult(request.pageNumber, 'single-uncut-page');
            preview.pageMetadata.blankOutputsSkipped = request.options.skipBlankPages && request.pageNumber === 1 ? 1 : 0;
            return preview;
        });
        const mounted = mountSession('last-blank');
        onTestFinished(() => mounted.unmount());
        const { preview, selection, settings, run } = mounted.session;
        settings.values.pageAlignment = 'center';
        settings.values.skipBlankPages = true;
        await vi.waitFor(() => expect(harness.value.subscribeDetectionJob).toHaveBeenCalledOnce());
        harness.emitDetection(detectionState('detect-1', 'completed'));
        await vi.waitFor(() => expect(preview.resultCurrent.value).toBe(true));
        expect(preview.result.value?.pageMetadata.blankOutputsSkipped).toBe(1);

        // Only the selected page is blank. The other two may still produce output.
        expect(run.canRunSelection.value).toBe(false);
        expect(run.selectionRunDisabledReason.value).toBe('scanCleanup.runDisabled.allBlank');
        expect(run.canRun.value).toBe(true);
        await run.runSelection();
        expect(harness.value.start).not.toHaveBeenCalled();

        selection.updatePagesExcluded([2, 3], true);
        await vi.waitFor(() => expect(preview.resultCurrent.value).toBe(true));
        expect(run.canRun.value).toBe(false);
        expect(run.runDisabledReason.value).toBe('scanCleanup.runDisabled.allBlank');
        await run.run();
        expect(harness.value.start).not.toHaveBeenCalled();

        // A previous preview must not keep blocking a changed setting.
        settings.values.skipBlankPages = false;
        expect(run.canRun.value).toBe(true);
        expect(run.canRunSelection.value).toBe(true);
        selection.updatePagesExcluded([1], true);
        expect(run.runDisabledReason.value).toBe('scanCleanup.runDisabled.noIncludedPages');
    });

    it('admits cleanup only after pending settings merge and sends the merged options', async () => {
        const desktop = vi.spyOn(platform, 'isDesktopPlatformActive').mockReturnValue(true);
        onTestFinished(() => desktop.mockRestore());
        const harness = capabilityHarness();
        const stored = createDefaultScanCleanupSettingsFile();
        const sourceSha256 = 'a'.repeat(64);
        stored.settings.pageAlignment = 'center';
        stored.documentOverrides[sourceSha256] = {
            outputMode: 'grayscale',
            marginsMm: {
                leftMm: 11,
                topMm: 12,
                rightMm: 13,
                bottomMm: 14,
            },
            lastUsedAtMs: Date.now(),
        };
        let resolveRead!: (value: typeof stored) => void;
        vi.mocked(harness.value.start).mockResolvedValue({
            started: true,
            jobId: requireJobId('coherent-settings'),
            outputPdfPath: '/managed/coherent-settings.pdf',
        });
        vi.mocked(harness.value.subscribeJob).mockResolvedValue({
            jobId: requireJobId('coherent-settings'),
            status: 'canceled',
            progress: {
                stage: 'queued',
                completedUnits: 0,
                totalUnits: 3,
                percent: 0,
                completedPageNumbers: [],
            },
            updatedAtMs: requireEpochMs(Date.now()),
        });
        capability.value = {
            ...harness.value,
            getSettings: vi
                .fn()
                .mockResolvedValue(stored)
                .mockImplementationOnce(
                    () =>
                        new Promise<typeof stored>((resolve) => {
                            resolveRead = resolve;
                        }),
                ),
            updateSettings: vi.fn(async () => stored),
        };
        vi.mocked(harness.value.preview).mockImplementation(async (request) => previewResult(request.pageNumber, 'single-uncut-page'));
        const mounted = mountSession('coherent-settings', { sourceSha256: () => sourceSha256 });
        onTestFinished(() => mounted.unmount());
        mounted.session.settings.setMarginsLinked(false);
        mounted.session.settings.updateMargin('topMm', 18);
        mounted.session.settings.editDocumentSettings([], () => {
            mounted.session.settings.values.outputMode = 'color';
        });
        mounted.session.settings.values.pageAlignment = 'center';
        await nextTick();
        expect(mounted.session.run.canRun.value).toBe(false);
        await mounted.session.run.run();
        expect(harness.value.start).not.toHaveBeenCalled();
        expect(harness.value.detectAll).not.toHaveBeenCalled();
        resolveRead(stored);
        await vi.waitFor(() => expect(mounted.session.settings.documentSettingsReady.value).toBe(true));
        const completedRun = mounted.session.run.run();
        await vi.waitFor(() => expect(mounted.session.run.waitingForDetection.value).toBe(true));
        await vi.waitFor(() => expect(harness.value.subscribeDetectionJob).toHaveBeenCalledOnce());
        expect(vi.mocked(harness.value.detectAll).mock.calls[0]![0].options.marginsMm).toEqual({
            leftMm: 11,
            topMm: 18,
            rightMm: 13,
            bottomMm: 14,
        });
        harness.emitDetection(detectionState('detect-1', 'completed'));
        await completedRun;
        expect(harness.value.detectAll).toHaveBeenCalledOnce();
        expect(harness.value.start).toHaveBeenCalledWith(
            expect.objectContaining({
                options: expect.objectContaining({
                    outputMode: 'color',
                    marginsMm: {
                        leftMm: 11,
                        topMm: 18,
                        rightMm: 13,
                        bottomMm: 14,
                    },
                }),
            }),
        );
    });

    it('waits for saved document settings before starting automatic detection and avoids restarting from page 1', async () => {
        const desktop = vi.spyOn(platform, 'isDesktopPlatformActive').mockReturnValue(true);
        onTestFinished(() => desktop.mockRestore());
        const harness = capabilityHarness();
        const stored = createDefaultScanCleanupSettingsFile();
        const sourceSha256 = 'e'.repeat(64);
        stored.documentOverrides[sourceSha256] = {
            outputMode: 'auto',
            marginsMm: {
                leftMm: 11,
                topMm: 12,
                rightMm: 13,
                bottomMm: 14,
            },
            lastUsedAtMs: Date.now(),
        };
        const read = Promise.withResolvers<typeof stored>();
        capability.value = {
            ...harness.value,
            getSettings: vi.fn(() => read.promise),
            updateSettings: vi.fn(async () => stored),
        };
        const mounted = mountSession('wait-for-saved-settings', { sourceSha256: () => sourceSha256 });
        onTestFinished(() => mounted.unmount());

        await nextTick();
        expect(mounted.session.settings.documentSettingsReady.value).toBe(false);
        expect(harness.value.detectAll).not.toHaveBeenCalled();

        read.resolve(stored);
        await vi.waitFor(() => expect(mounted.session.settings.documentSettingsReady.value).toBe(true));
        await vi.waitFor(() => expect(harness.value.subscribeDetectionJob).toHaveBeenCalledOnce());
        expect(vi.mocked(harness.value.detectAll).mock.calls[0]![0].options.marginsMm).toEqual({
            leftMm: 11,
            topMm: 12,
            rightMm: 13,
            bottomMm: 14,
        });

        harness.emitDetection(detectionState('detect-1', 'completed'));
        await vi.waitFor(() => expect(mounted.session.detection.terminalStatus.value).toBe('completed'));
        await nextTick();
        expect(harness.value.detectAll).toHaveBeenCalledOnce();
    });

    it('reuses cached detection after reopen when saved document settings load asynchronously', async () => {
        const desktop = vi.spyOn(platform, 'isDesktopPlatformActive').mockReturnValue(true);
        onTestFinished(() => desktop.mockRestore());
        const harness = capabilityHarness();
        const stored = createDefaultScanCleanupSettingsFile();
        const sourcePath = requireDocumentRef('/docs/reopen-saved-margins.pdf');
        const sourceSha256 = 'f'.repeat(64);
        stored.documentOverrides[sourceSha256] = {
            outputMode: 'auto',
            marginsMm: {
                leftMm: 11,
                topMm: 12,
                rightMm: 13,
                bottomMm: 14,
            },
            lastUsedAtMs: Date.now(),
        };
        capability.value = {
            ...harness.value,
            getSettings: vi.fn(async () => structuredClone(stored)),
            updateSettings: vi.fn(async () => structuredClone(stored)),
        };
        const sessionOptions = {
            documentKey: () => sourcePath,
            documentRevision: () => 'stable-revision',
            sourcePath: () => sourcePath,
            sourceSha256: () => sourceSha256,
        };
        const first = mountSession('reopen-saved-margins', sessionOptions);
        await vi.waitFor(() => expect(harness.value.subscribeDetectionJob).toHaveBeenCalledOnce());
        harness.emitDetection(detectionState('detect-1', 'completed'));
        await vi.waitFor(() => expect(first.session.detection.terminalStatus.value).toBe('completed'));
        first.unmount();

        const reopened = mountSession('reopen-saved-margins', sessionOptions);
        onTestFinished(() => reopened.unmount());
        await vi.waitFor(() => expect(reopened.session.detection.terminalStatus.value).toBe('completed'));
        expect(harness.value.detectAll).toHaveBeenCalledOnce();
    });

    it('does not restart completed xlarge detection when reactivating the workspace tab', async () => {
        const harness = capabilityHarness();
        capability.value = harness.value;
        const active = ref(true);
        const mounted = mountSession(`xlarge-reactivate-${Date.now()}`, {
            active: () => active.value,
            totalPages: () => 2_000,
        });
        onTestFinished(() => mounted.unmount());

        await vi.waitFor(() => expect(harness.value.subscribeDetectionJob).toHaveBeenCalledOnce());
        const completed = completedLargeDetectionState();
        completed.progress = {
            ...completed.progress,
            completedUnits: 2_000,
            totalUnits: 2_000,
            percent: 100,
        };
        completed.resultCount = 2_000;
        harness.emitDetection(completed);
        await vi.waitFor(() => expect(mounted.session.detection.terminalStatus.value).toBe('completed'));
        expect(scanCleanupDetectionSessionCache.size).toBe(1);
        scanCleanupDetectionSessionCache.clear();

        vi.useFakeTimers({ toFake: ['setTimeout', 'clearTimeout'] });
        try {
            active.value = false;
            await nextTick();
            active.value = true;
            await nextTick();
            await vi.runAllTimersAsync();
        } finally {
            vi.useRealTimers();
        }

        expect(harness.value.detectAll).toHaveBeenCalledOnce();
        expect(mounted.session.detection.terminalStatus.value).toBe('completed');
    });

    it('refreshes stale xlarge evidence once and retries cleanup with the new store', async () => {
        const harness = capabilityHarness();
        capability.value = harness.value;
        const mounted = mountSession(`refresh-detection-store-${Date.now()}`, { totalPages: () => 20_001 });
        onTestFinished(() => mounted.unmount());
        mounted.session.settings.values.pageAlignment = 'top-center';
        await vi.waitFor(() => expect(harness.value.detectAll).toHaveBeenCalledOnce());

        const stale = detectionState('detect-1', 'completed');
        stale.progress = {
            ...stale.progress,
            completedUnits: 20_001,
            totalUnits: 20_001,
            percent: 100,
            completedPageNumbers: [],
        };
        stale.resultCount = 20_001;
        stale.detectionResultStoreId = 'stale-detection-store';
        harness.emitDetection(stale);
        await vi.waitFor(() => expect(mounted.session.detection.terminalStatus.value).toBe('completed'));

        vi.mocked(harness.value.start)
            .mockResolvedValueOnce({
                started: false,
                jobId: requireJobId('missing-store-start'),
                error: 'Detection results are no longer available for this document',
                errorCode: 'detection-results-unavailable',
            })
            .mockResolvedValueOnce({
                started: true,
                jobId: requireJobId('cleanup-after-store-refresh'),
                outputPdfPath: '/managed/cleanup-after-store-refresh.pdf',
            });
        vi.mocked(harness.value.subscribeJob).mockResolvedValue({
            jobId: requireJobId('cleanup-after-store-refresh'),
            status: 'canceled',
            progress: {
                stage: 'queued',
                completedUnits: 0,
                totalUnits: 20_001,
                percent: 0,
                completedPageNumbers: [],
            },
            updatedAtMs: requireEpochMs(Date.now() + 1),
        });

        const run = mounted.session.run.run();
        await vi.waitFor(() => expect(harness.value.detectAll).toHaveBeenCalledTimes(2));
        const duplicateRun = mounted.session.run.run();

        const fresh = detectionState('detect-2', 'completed');
        fresh.progress = {
            ...fresh.progress,
            completedUnits: 20_001,
            totalUnits: 20_001,
            percent: 100,
            completedPageNumbers: [],
        };
        fresh.resultCount = 20_001;
        fresh.detectionResultStoreId = 'fresh-detection-store';
        harness.emitDetection(fresh);
        await Promise.all([run, duplicateRun]);

        expect(harness.value.detectAll).toHaveBeenCalledTimes(2);
        expect(harness.value.start).toHaveBeenCalledTimes(2);
        expect(harness.value.start).toHaveBeenNthCalledWith(
            1,
            expect.objectContaining({ detectionResultStoreId: 'stale-detection-store' }),
        );
        expect(harness.value.start).toHaveBeenNthCalledWith(
            2,
            expect.objectContaining({ detectionResultStoreId: 'fresh-detection-store' }),
        );
        expect(mounted.session.run.error.value).toBe('');
    });

    it('bounds xlarge page evidence and refuses full-document ink placement above the IPC capacity', async () => {
        const harness = capabilityHarness();
        capability.value = harness.value;
        const mounted = mountSession(`ink-capacity-${Date.now()}`, { totalPages: () => 20_001 });
        mounted.session.settings.values.pageAlignment = 'ink';
        await vi.waitFor(() => expect(harness.value.detectAll).toHaveBeenCalledOnce());

        const state = detectionState('detect-1', 'completed');
        state.progress.totalUnits = 20_001;
        state.progress.completedUnits = 20_001;
        state.resultCount = 20_001;
        state.detectionResultStoreId = 'store-1';
        state.results = Array.from({ length: 300 }, (_, index) => ({
            ...state.results[0]!,
            pageNumber: requirePageNumber(index + 1),
            pagePlanEvidence: {
                ...state.results[0]!.pagePlanEvidence!,
                pageNumber: requirePageNumber(index + 1),
            },
            sourcePageMetadata: {
                ...state.results[0]!.sourcePageMetadata!,
                pageNumber: requirePageNumber(index + 1),
            },
        }));
        harness.emitDetection(state);
        await vi.waitFor(() => expect(mounted.session.detection.terminalStatus.value).toBe('completed'));

        expect(mounted.session.detection.resolveConversionEvidence(null).pagePlanEvidenceCount).toBeLessThanOrEqual(256);
        expect(mounted.session.detection.settledPages.value.size).toBeLessThanOrEqual(256);
        await mounted.session.run.run();

        expect(harness.value.start).not.toHaveBeenCalled();
        expect(mounted.session.run.runDisabledReason.value).toBe('scanCleanup.errors.inkPlacementTooLarge');
        mounted.unmount();
    });

    it('recalibrates ink placement for option-only edits without rerunning native detection', async () => {
        const harness = capabilityHarness();
        vi.mocked(harness.value.preview).mockImplementation(async (request) => previewResult(request.pageNumber, 'single-uncut-page'));
        const calibration = vi.fn(async (request: IScanCleanupPlacementAnchorCalibrationRequest) => {
            const override = request.options.pageOverrides['1'];
            const anchorY = override?.manualContentBoxes?.full?.yNormalized ?? (override?.excluded === true ? 0.3 : 0.1);
            return placementAnchorCalibration(anchorY, request.options);
        });
        const recalculationCalls = () => calibration.mock.calls.filter(([request]) => request.pageNumber === undefined);
        capability.value = harness.value;
        const mounted = mountSession(`ink-option-calibration-${Date.now()}`, {
            currentPage: () => 1,
            totalPages: () => 1_025,
        });
        mounted.session.settings.values.pageAlignment = 'ink';
        await vi.waitFor(() => expect(harness.value.detectAll).toHaveBeenCalledOnce());
        harness.emitDetection(completedLargeDetectionState());
        await vi.waitFor(() => expect(mounted.session.detection.terminalStatus.value).toBe('completed'));
        expect(calibration).not.toHaveBeenCalled();
        setPlacementAnchorCalibrationCapability(harness.value, calibration);

        const updateAndAssert = async (override: IScanCleanupOptions['pageOverrides'][string], anchorY: number) => {
            const callsBefore = recalculationCalls().length;
            mounted.session.selection.updatePageOverride(1, override);
            await vi.waitFor(() => expect(recalculationCalls().length).toBeGreaterThan(callsBefore));
            await vi.waitFor(() => expect(mounted.session.detection.placementAnchorSummary.value?.topEdgeNormalized).toBe(anchorY));
            expect(harness.value.detectAll).toHaveBeenCalledOnce();
            expect(mounted.session.detection.placementAnchorCalibrationPending.value).toBe(false);
            expect(mounted.session.detection.placementAnchorCalibrationError.value).toBe('');
        };

        await updateAndAssert(
            {
                rotationDegrees: 0,
                layoutOverride: 'auto',
                excluded: true,
                manualSplit: null,
            },
            0.3,
        );
        await updateAndAssert(
            {
                rotationDegrees: 0,
                layoutOverride: 'auto',
                excluded: false,
                manualSplit: null,
                manualContentBoxes: {
                    full: {
                        xNormalized: 0.1,
                        yNormalized: 0.2,
                        widthNormalized: 0.8,
                        heightNormalized: 0.7,
                        rotationDegrees: 0,
                    },
                },
            },
            0.2,
        );
        await updateAndAssert(
            {
                rotationDegrees: 0,
                layoutOverride: 'auto',
                excluded: false,
                manualSplit: null,
                placementOverrides: { full: 'top-center' },
            },
            0.1,
        );
        mounted.unmount();
    });

    it('fences stale calibration and keeps a failed recalculation explicit', async () => {
        const harness = capabilityHarness();
        const first = Promise.withResolvers<IScanCleanupPlacementAnchorCalibration>();
        const second = Promise.withResolvers<IScanCleanupPlacementAnchorCalibration>();
        let recalculation = 0;
        const calibration = vi.fn((request: IScanCleanupPlacementAnchorCalibrationRequest) => {
            if (request.pageNumber !== undefined) {
                return Promise.resolve(placementAnchorCalibration(0, request.options));
            }
            recalculation += 1;
            return recalculation === 1 ? first.promise : second.promise;
        });
        const recalculationCalls = () => calibration.mock.calls.filter(([request]) => request.pageNumber === undefined);
        capability.value = harness.value;
        const mounted = mountSession(`ink-stale-calibration-${Date.now()}`, {
            currentPage: () => 1,
            totalPages: () => 1_025,
        });
        mounted.session.settings.values.pageAlignment = 'ink';
        await vi.waitFor(() => expect(harness.value.detectAll).toHaveBeenCalledOnce());
        harness.emitDetection(completedLargeDetectionState());
        await vi.waitFor(() => expect(mounted.session.detection.terminalStatus.value).toBe('completed'));
        setPlacementAnchorCalibrationCapability(harness.value, calibration);

        mounted.session.selection.updatePageOverride(1, {
            rotationDegrees: 0,
            layoutOverride: 'auto',
            excluded: false,
            manualSplit: null,
            manualContentBoxes: {
                full: {
                    xNormalized: 0.1,
                    yNormalized: 0.2,
                    widthNormalized: 0.8,
                    heightNormalized: 0.7,
                    rotationDegrees: 0,
                },
            },
        });
        await vi.waitFor(() => expect(recalculationCalls()).toHaveLength(1));
        expect(mounted.session.detection.placementAnchorCalibrationPending.value).toBe(true);
        mounted.session.selection.updatePageOverride(1, {
            rotationDegrees: 0,
            layoutOverride: 'auto',
            excluded: false,
            manualSplit: null,
            manualContentBoxes: {
                full: {
                    xNormalized: 0.1,
                    yNormalized: 0.3,
                    widthNormalized: 0.8,
                    heightNormalized: 0.7,
                    rotationDegrees: 0,
                },
            },
        });
        await vi.waitFor(() => expect(recalculationCalls()).toHaveLength(2));

        first.resolve(placementAnchorCalibration(0.2));
        await Promise.resolve();
        expect(mounted.session.detection.placementAnchorSummary.value).toBe(null);
        expect(mounted.session.detection.placementAnchorCalibrationPending.value).toBe(true);
        second.resolve(placementAnchorCalibration(0.3, mounted.session.settings.values));
        await vi.waitFor(() => expect(mounted.session.detection.placementAnchorSummary.value?.topEdgeNormalized).toBe(0.3));
        expect(mounted.session.detection.placementAnchorCalibrationPending.value).toBe(false);
        expect(harness.value.detectAll).toHaveBeenCalledOnce();

        const failedCalibration = vi.fn(async (request: IScanCleanupPlacementAnchorCalibrationRequest) => {
            if (request.pageNumber !== undefined) {
                return placementAnchorCalibration(0.4, request.options);
            }
            throw new Error('result store read failed');
        });
        setPlacementAnchorCalibrationCapability(harness.value, failedCalibration);
        mounted.session.selection.updatePageOverride(1, {
            rotationDegrees: 0,
            layoutOverride: 'auto',
            excluded: true,
            manualSplit: null,
        });
        await vi.waitFor(() =>
            expect(failedCalibration.mock.calls.filter(([request]) => request.pageNumber === undefined)).toHaveLength(1),
        );
        await vi.waitFor(() => expect(mounted.session.detection.placementAnchorCalibrationPending.value).toBe(false));
        expect(mounted.session.detection.placementAnchorCalibrationError.value).toContain('result store read failed');
        expect(mounted.session.detection.error.value).toContain('result store read failed');
        expect(mounted.session.detection.placementAnchorSummary.value).toBe(null);
        expect(mounted.session.run.runDisabledReason.value).toContain('result store read failed');
        await mounted.session.run.run();
        expect(harness.value.start).not.toHaveBeenCalled();
        mounted.unmount();
    });

    it('uses native document size for completion before viewer metadata arrives', async () => {
        const harness = capabilityHarness();
        capability.value = harness.value;
        const totalPages = ref(0);
        let mounted: ReturnType<typeof mountSession> | null = null;
        try {
            const mountedSession = mountSession(`unknown-page-count-${Date.now()}`, { totalPages: () => totalPages.value });
            mounted = mountedSession;
            await vi.waitFor(() => expect(harness.value.detectAll).toHaveBeenCalledOnce());

            const state: TScanCleanupDetectionJobState = detectionState('detect-1', 'completed', 1_025);
            state.resultCount = 1_025;
            state.progress = {
                ...state.progress,
                completedPageNumbers: [],
                completedPageNumbersTruncated: true,
            };
            state.results = state.results.map((result) => ({
                ...result,
                sourcePageMetadata: {
                    pageNumber: result.pageNumber,
                    xPoints: 0,
                    yPoints: 0,
                    widthPoints: 612,
                    heightPoints: 792,
                    rotation: 0,
                    sourceDpi: 300,
                },
            }));
            harness.emitDetection(state);

            await vi.waitFor(() => {
                expect(mountedSession.session.detection.terminalStatus.value).toBe('completed');
                expect(mountedSession.session.detection.detectionEvidenceComplete.value).toBe(true);
                expect(mountedSession.session.detection.settledPages.value.has(1_025)).toBe(true);
                expect(mountedSession.session.detection.resolveConversionEvidence(null).pagePlanEvidenceCount).toBeLessThanOrEqual(256);
                expect(mountedSession.session.detection.settledPages.value.size).toBeLessThanOrEqual(256);
                expect(mountedSession.session.detection.authoritativeLayoutByPage.value.size).toBeLessThanOrEqual(256);
                expect(mountedSession.session.detection.settledPages.value.size).toBeLessThanOrEqual(256);
            });
            totalPages.value = 1_025;
            await nextTick();
            expect(harness.value.detectAll).toHaveBeenCalledOnce();
        } finally {
            mounted?.unmount();
        }
    });

    it('starts a full xlarge ink run with bounded document calibration', async () => {
        const harness = capabilityHarness();
        capability.value = harness.value;
        vi.mocked(harness.value.start).mockResolvedValue({
            started: false as const,
            jobId: requireJobId('run-1'),
            error: 'test stop',
            errorCode: 'internal' as const,
        });
        const mounted = mountSession(`ink-summary-${Date.now()}`, {
            currentPage: () => 1,
            totalPages: () => 20_001,
        });
        mounted.session.settings.values.pageAlignment = 'ink';
        await vi.waitFor(() => expect(harness.value.detectAll).toHaveBeenCalledOnce());

        const placementAnchorSummary: IScanCleanupPlacementAnchorSummary = {
            schemaVersion: 1,
            sampleCount: 20_001,
            referenceHeightPoints: 792,
            toleranceNormalized: 0.014,
            topEdgeNormalized: 0.1,
            identity: placementAnchorIdentity(),
            clusters: [
                {
                    startNormalized: 0.1,
                    endNormalized: 0.1,
                    valueNormalized: 0.1,
                    size: 1,
                },
            ],
        };
        // A store-backed document previews through the main process, which
        // resolves each page from the same summary the run streams with.
        setPlacementAnchorCalibrationCapability(
            harness.value,
            vi.fn(async () => ({
                summary: placementAnchorSummary,
                placementAnchors: { full: { yNormalized: 0 } },
            })),
        );
        const state = detectionState('detect-1', 'completed');
        state.progress = {
            ...state.progress,
            completedUnits: 20_001,
            totalUnits: 20_001,
            percent: 100,
        };
        state.resultCount = 20_001;
        state.detectionResultStoreId = 'ink-summary-store';
        state.placementAnchorSummary = placementAnchorSummary;
        state.results = [
            {
                ...state.results[0]!,
                pageNumber: requirePageNumber(20_001),
                sourcePageMetadata: {
                    pageNumber: requirePageNumber(20_001),
                    xPoints: 0,
                    yPoints: 0,
                    widthPoints: 612,
                    heightPoints: 792,
                    rotation: 0,
                    sourceDpi: 300,
                },
                pagePlanEvidence: {
                    ...state.results[0]!.pagePlanEvidence!,
                    pageNumber: requirePageNumber(20_001),
                    outputs: {
                        full: {
                            contentBox: {
                                xNormalized: 0.1,
                                yNormalized: 0.2,
                                widthNormalized: 0.7,
                                heightNormalized: 0.6,
                                rotationDegrees: 0,
                            },
                        },
                    },
                },
            },
        ];
        harness.emitDetection(state);
        await vi.waitFor(() => expect(mounted.session.detection.terminalStatus.value).toBe('completed'));
        await vi.waitFor(() =>
            expect(
                vi
                    .mocked(harness.value.preview)
                    .mock.calls.some(
                        ([request]) =>
                            request !== undefined && request.pageNumber === 1 && request.placementAnchors?.full?.yNormalized === 0,
                    ),
            ).toBe(true),
        );

        expect(mounted.session.run.runDisabledReason.value).not.toContain('20,000');
        await mounted.session.run.run();

        expect(harness.value.start).toHaveBeenCalledOnce();
        expect(harness.value.start).toHaveBeenCalledWith(
            expect.objectContaining({
                detectionResultStoreId: 'ink-summary-store',
                placementAnchorSummary,
            }),
        );
        expect(vi.mocked(harness.value.start).mock.calls[0]?.[0]).not.toHaveProperty('placementAnchorsByPage');
        mounted.unmount();
    });

    it('measures ink against every retained sheet, with or without page-plan evidence', async () => {
        // Four tall sheets carry no page-plan evidence. They still vote for the
        // reference height, as they do in the core summary and the CLI, so the
        // tall page 4 sits three quarters down rather than past the canvas.
        const harness = capabilityHarness();
        capability.value = harness.value;
        const mounted = mountSession(`ink-reference-population-${Date.now()}`, {
            currentPage: () => 4,
            totalPages: () => 8,
        });
        mounted.session.settings.values.pageAlignment = 'ink';
        await vi.waitFor(() => expect(harness.value.detectAll).toHaveBeenCalledOnce());
        const state = detectionState('detect-1', 'completed', 8);
        state.results = state.results.map((result) => {
            const pageNumber = result.pageNumber;
            const tall = pageNumber >= 4;
            const { pagePlanEvidence, ...withoutEvidence } = result;
            return {
                ...(pageNumber <= 4
                    ? {
                          ...result,
                          pagePlanEvidence: {
                              ...pagePlanEvidence!,
                              outputs: {
                                  full: {
                                      contentBox: {
                                          xNormalized: 0.1,
                                          yNormalized: tall ? 0.8 : 0.1,
                                          widthNormalized: 0.8,
                                          heightNormalized: 0.1,
                                          rotationDegrees: 0,
                                      },
                                  },
                              },
                          },
                      }
                    : withoutEvidence),
                sourcePageMetadata: {
                    pageNumber,
                    xPoints: 0,
                    yPoints: 0,
                    widthPoints: 612,
                    heightPoints: tall ? 1_134 : 567,
                    rotation: 0,
                    sourceDpi: 300,
                },
            };
        });
        harness.emitDetection(state);

        await vi.waitFor(() =>
            expect(
                vi
                    .mocked(harness.value.preview)
                    .mock.calls.some(
                        ([request]) =>
                            request !== undefined &&
                            request.pageNumber === 4 &&
                            Math.abs((request.placementAnchors?.full?.yNormalized ?? 0) - 0.75) < 1e-9,
                    ),
            ).toBe(true),
        );
        mounted.unmount();
    });

    it("runs a selected kept half without asking for the discarded half's anchor", async () => {
        // A box drawn on the left while the sheet was a spread stays with the
        // page after keep-right; only the right half is an output to place.
        const harness = capabilityHarness();
        capability.value = harness.value;
        vi.mocked(harness.value.start).mockResolvedValue({
            started: false as const,
            jobId: requireJobId('run-1'),
            error: 'test stop',
            errorCode: 'internal' as const,
        });
        const mounted = mountSession(`ink-kept-half-${Date.now()}`, {
            currentPage: () => 1,
            totalPages: () => 3,
        });
        const settle = async () => {
            for (let turn = 0; turn < 8; turn += 1) {
                await Promise.resolve();
            }
        };
        const box = (yNormalized: number) => ({
            xNormalized: 0.1,
            yNormalized,
            widthNormalized: 0.7,
            heightNormalized: 0.6,
            rotationDegrees: 0 as const,
        });
        await vi.waitFor(() => expect(harness.value.detectAll).toHaveBeenCalledOnce());
        const first = detectionState('detect-1', 'completed');
        harness.emitDetection(first);
        await vi.waitFor(() => expect(mounted.session.detection.terminalStatus.value).toBe('completed'));

        mounted.session.selection.updatePageOverride(1, {
            rotationDegrees: 0,
            layoutOverride: 'keep-right',
            excluded: false,
            manualSplit: null,
            manualContentBoxes: { left: box(0.118) },
        });
        mounted.session.selection.setSettingsTab('pages');
        await vi.waitFor(() => expect(harness.value.detectAll).toHaveBeenCalledTimes(2));
        await settle();
        const state = detectionState('detect-2', 'completed');
        state.results = state.results.map((result) => ({
            ...result,
            recommendedOutputMode: 'bw' as const,
            ...(result.pageNumber === 1 ? { classification: 'page-with-offcut' as const } : {}),
            pagePlanEvidence: {
                ...result.pagePlanEvidence!,
                ...(result.pageNumber === 1
                    ? {
                          layoutClassification: 'page-with-offcut' as const,
                          outputs: { right: { contentBox: box(0.121) } },
                      }
                    : { outputs: { full: { contentBox: box(0.1) } } }),
            },
            sourcePageMetadata: {
                pageNumber: result.pageNumber,
                xPoints: 0,
                yPoints: 0,
                widthPoints: 612,
                heightPoints: 792,
                rotation: 0,
                sourceDpi: 300,
            },
        }));
        harness.emitDetection(state);
        await vi.waitFor(() => expect(mounted.session.detection.terminalStatus.value).toBe('completed'));
        await vi.waitFor(() =>
            expect(mounted.session.detection.getPreviewPageEvidence(1)?.pagePlanEvidence?.layoutClassification).toBe('page-with-offcut'),
        );
        // Ink is chosen after detection, so no summary was built for it.
        mounted.session.settings.values.pageAlignment = 'ink';
        await settle();
        expect(mounted.session.detection.placementAnchorSummary.value).toBe(null);

        await mounted.session.run.run();

        expect(harness.value.start).toHaveBeenCalledOnce();
        expect(vi.mocked(harness.value.start).mock.calls[0]?.[0].placementAnchorsByPage?.['1']).toEqual({
            right: expect.objectContaining({ yNormalized: expect.any(Number) }),
        });
        mounted.unmount();
    });

    it('settles every page a coalesced snapshot reports, not one page per event', async () => {
        const harness = capabilityHarness();
        vi.mocked(harness.value.subscribeDetectionJob).mockImplementation(async (jobId) => {
            const queued = detectionState(jobId, 'queued', 4);
            return {
                ...queued,
                progress: {
                    ...queued.progress,
                    stage: 'queued',
                },
            };
        });
        capability.value = harness.value;
        const mounted = mountSession('coalesced-settled-pages');
        await vi.waitFor(() => expect(harness.value.subscribeDetectionJob).toHaveBeenCalledOnce());
        const settled = mounted.session.detection.settledPages;

        // The progress pump coalesces: a snapshot supersedes the pending ones it
        // replaces, so the events that reported pages 2 and 3 on their own are
        // never delivered. Each snapshot carries the whole completed set, and a
        // consumer that counted events would leave those pages spinning.
        harness.emitDetection({
            ...detectionState('detect-1', 'queued', 4),
            status: 'running',
            progress: {
                stage: 'rasterizing',
                completedUnits: 1,
                totalUnits: 4,
                percent: 25,
                completedPageNumbers: [1],
            },
            updatedAtMs: requireEpochMs(Date.now() + 1_000),
        });
        await vi.waitFor(() => expect(settled.value.has(1)).toBe(true));

        harness.emitDetection({
            ...detectionState('detect-1', 'queued', 4),
            status: 'running',
            progress: {
                stage: 'rasterizing',
                completedUnits: 4,
                totalUnits: 4,
                percent: 100,
                completedPageNumbers: [1, 2, 3, 4],
            },
            updatedAtMs: requireEpochMs(Date.now() + 2_000),
        });
        await vi.waitFor(() => expect(settled.value.size).toBe(4));
        expect([...settled.value].sort((left, right) => left - right)).toEqual([1, 2, 3, 4]);

        // Analysis streams only the classifications this subscriber has not seen
        // yet, so a snapshot's results are a delta while its progress stays
        // whole: the earlier page keeps its classification and stays settled.
        harness.emitDetection({
            jobId: requireJobId('detect-1'),
            status: 'running',
            progress: {
                stage: 'detecting',
                completedUnits: 1,
                totalUnits: 4,
                percent: 25,
                completedPageNumbers: [1],
            },
            results: [
                {
                    pageNumber: requirePageNumber(1),
                    classification: 'two-page-spread',
                    confidence: 0.9,
                    cutterXPx: null,
                    tier1Verdict: 'two-page-spread',
                    reconciled: false,
                    clusterAgreement: 0,
                    documentPrior: null,
                },
            ],
            updatedAtMs: requireEpochMs(Date.now() + 3_000),
        });
        await vi.waitFor(() => expect(mounted.session.detection.authoritativeLayoutByPage.value.get(1)).toBe('two-page-spread'));

        harness.emitDetection({
            jobId: requireJobId('detect-1'),
            status: 'running',
            progress: {
                stage: 'detecting',
                completedUnits: 2,
                totalUnits: 4,
                percent: 50,
                completedPageNumbers: [1, 2],
            },
            results: [
                {
                    pageNumber: requirePageNumber(2),
                    classification: 'page-with-offcut',
                    confidence: 0.9,
                    cutterXPx: null,
                    tier1Verdict: 'page-with-offcut',
                    reconciled: false,
                    clusterAgreement: 0,
                    documentPrior: null,
                },
            ],
            updatedAtMs: requireEpochMs(Date.now() + 4_000),
        });
        await vi.waitFor(() => expect(mounted.session.detection.authoritativeLayoutByPage.value.get(2)).toBe('page-with-offcut'));
        expect(mounted.session.detection.authoritativeLayoutByPage.value.get(1)).toBe('two-page-spread');
        expect(settled.value.size).toBe(4);

        mounted.unmount();
    });

    // A same-document reload empties the PDF document until it loads again;
    // its count is not known then, which is not a count of zero pages.
    it('keeps the preview page and settings scope while a reload has not counted the pages', async () => {
        capability.value = capabilityHarness().value;
        const pages = ref(4);
        const mounted = mountSession(`reload-keeps-page-${Date.now()}`, {
            currentPage: () => 1,
            totalPages: () => pages.value,
        });
        mounted.session.selection.selectPage(3, 'single', [1, 2, 3, 4]);
        mounted.session.selection.setSettingsTab('pages');
        await nextTick();

        pages.value = 0;
        await nextTick();
        const whileLoading = { leader: mounted.session.selection.leader.value, scope: mounted.session.selection.settingsTab.value };
        pages.value = 4;
        await nextTick();
        expect({
            whileLoading,
            loaded: { leader: mounted.session.selection.leader.value, scope: mounted.session.selection.settingsTab.value },
        }).toEqual({
            whileLoading: { leader: 3, scope: 'pages' },
            loaded: { leader: 3, scope: 'pages' },
        });
        mounted.unmount();
    });

    it('resets an out-of-range page-scoped selection when the document is replaced without mapping', async () => {
        capability.value = capabilityHarness().value;
        const revision = ref<string | null>('revision-1');
        const sourcePath = ref<TDocumentRef | null>(requireDocumentRef('/docs/old.pdf'));
        const totalPages = ref(6);
        const mounted = mountSession(`replacement-without-mapping-${Date.now()}`, {
            currentPage: () => 1,
            documentRevision: () => revision.value,
            pageMapping: () => undefined,
            sourcePath: () => sourcePath.value,
            totalPages: () => totalPages.value,
        });

        mounted.session.selection.selectPage(5, 'single', [1, 2, 3, 4, 5, 6]);
        mounted.session.selection.setSettingsTab('pages');
        mounted.session.selection.updateScopeOverrides((current) => ({
            ...current,
            outputModeOverride: 'color',
        }));

        revision.value = 'revision-2';
        sourcePath.value = requireDocumentRef('/docs/new.pdf');
        totalPages.value = 2;
        await nextTick();

        expect(mounted.session.selection.leader.value).toBe(1);
        expect([...mounted.session.selection.selectedPages.value]).toEqual([1]);
        expect(mounted.session.selection.settingsTab.value).toBe('document');
        expect([...mounted.session.selection.selectedPages.value].every((page) => page <= 2)).toBe(true);
        expect(mounted.session.selection.currentPageOverride.value.outputModeOverride).toBeUndefined();

        mounted.unmount();
    });

    it('maps the selected page to the unique output page on replacement', async () => {
        capability.value = capabilityHarness().value;
        const revision = ref<string | null>('revision-1');
        const sourcePath = ref<TDocumentRef | null>(requireDocumentRef('/docs/old.pdf'));
        const totalPages = ref(6);
        const pageMapping: TScanCleanupPageOutputMapping = { '5': [2] };
        const mounted = mountSession(`replacement-with-mapping-${Date.now()}`, {
            currentPage: () => 1,
            documentRevision: () => revision.value,
            pageMapping: () => pageMapping,
            sourcePath: () => sourcePath.value,
            totalPages: () => totalPages.value,
        });

        mounted.session.selection.selectPage(5, 'single', [1, 2, 3, 4, 5, 6]);
        mounted.session.selection.setSettingsTab('pages');
        mounted.session.selection.updateScopeOverrides((current) => ({
            ...current,
            outputModeOverride: 'color',
        }));

        revision.value = 'revision-2';
        sourcePath.value = requireDocumentRef('/docs/new.pdf');
        totalPages.value = 2;
        await nextTick();

        expect(mounted.session.selection.leader.value).toBe(2);
        expect([...mounted.session.selection.selectedPages.value]).toEqual([2]);
        expect(mounted.session.selection.settingsTab.value).toBe('pages');
        expect(mounted.session.selection.currentPageOverride.value.outputModeOverride).toBeUndefined();
        expect([...mounted.session.selection.selectedPages.value].every((page) => page <= 2)).toBe(true);

        mounted.unmount();
    });

    it('uses final page completion to replace a run-paused preview instead of leaving it pending', async () => {
        const harness = capabilityHarness();
        const abandonedPreview = Promise.withResolvers<IScanCleanupPreviewResult>();
        let visibleRequests = 0;
        vi.mocked(harness.value.preview).mockImplementation(async (request) => {
            if (request.visible === true && request.pageNumber === 1) {
                visibleRequests += 1;
                if (visibleRequests === 1) {
                    return abandonedPreview.promise;
                }
            }
            return previewResult(request.pageNumber, 'single-uncut-page');
        });
        capability.value = harness.value;
        const documentKey = `run-page-preview-handoff-${Date.now()}`;
        const sourcePath = `/docs/${documentKey}.pdf`;
        const mounted = mountSession(documentKey);

        await vi.waitFor(() => expect(visibleRequests).toBe(1));
        await mounted.session.preview.pauseForRun();
        expect(mounted.session.preview.loading.value).toBe(false);
        expect(mounted.session.preview.result.value).toBeNull();

        scanCleanupRun.activeJobId = requireJobId('cleanup-page-handoff');
        scanCleanupRun.ownerDocumentRef = requireDocumentRef(sourcePath);
        scanCleanupRun.ownerDocumentRevision = documentKey;
        scanCleanupRun.ownerId = mounted.session.run.ownerId;
        scanCleanupRun.jobState = {
            jobId: requireJobId('cleanup-page-handoff'),
            status: 'running',
            progress: {
                stage: 'rendering',
                completedUnits: 1,
                totalUnits: 3,
                percent: 33,
                completedPageNumbers: [1],
            },
            updatedAtMs: requireEpochMs(Date.now()),
        };

        await vi.waitFor(() => expect(visibleRequests).toBe(2));
        await vi.waitFor(() => expect(mounted.session.preview.resultCurrent.value).toBe(true));
        expect(mounted.session.preview.result.value?.pageNumber).toBe(1);

        // Coalesced progress for the same completed page cannot start another
        // preview generation.
        scanCleanupRun.jobState = {
            ...scanCleanupRun.jobState,
            updatedAtMs: requireEpochMs(Date.now() + 1),
        } as TScanCleanupJobState;
        await nextTick();
        expect(visibleRequests).toBe(2);
        mounted.unmount();
    });

    it('retains typed scan-preview codes from message-only IPC errors', async () => {
        const typedHarness = capabilityHarness();
        vi.mocked(typedHarness.value.preview).mockRejectedValue(
            new Error(
                encodeSerializableErrorEnvelope({
                    code: 'too-large',
                    message: 'Preview exceeds native limits',
                }),
            ),
        );
        capability.value = typedHarness.value;
        const typed = mountSession(`preview-typed-error-${Date.now()}`);

        await vi.waitFor(() =>
            expect(typed.session.preview.error.value).toBe('scanCleanup.errors.tooLarge (Preview exceeds native limits)'),
        );
        expect(typed.session.preview.errorCode.value).toBe('too-large');
        typed.unmount();

        const unknownHarness = capabilityHarness();
        vi.mocked(unknownHarness.value.preview).mockRejectedValue(
            new Error(
                encodeSerializableErrorEnvelope({
                    code: 'unknown-native-code',
                    message: 'Unknown preview failure',
                }),
            ),
        );
        capability.value = unknownHarness.value;
        const unknown = mountSession(`preview-unknown-error-${Date.now()}`);

        await vi.waitFor(() => expect(unknown.session.preview.errorCode.value).toBe('internal'));
        expect(unknown.session.preview.error.value).toBe('scanCleanup.preview.unavailable');
        unknown.unmount();
    });

    it('restores stale-base recovery when returning to a cached page after leaving it', async () => {
        const harness = capabilityHarness();
        let nextId = 0;
        vi.mocked(harness.value.preview).mockImplementation(async (request) => {
            if (request.detail) {
                return { canceled: true, staleBase: true };
            }
            return {
                ...previewResult(request.pageNumber, 'single-uncut-page'),
                basePreviewId: `base-${String(++nextId)}`,
            };
        });
        capability.value = harness.value;
        const mounted = mountSession(`stale-base-return-${Date.now()}`);
        mounted.session.settings.editDocumentSettings([], () => {
            mounted.session.settings.values.outputMode = 'bw';
        });
        await vi.waitFor(() => expect(mounted.session.preview.resultCurrent.value).toBe(true));
        const page1BaseCalls = () =>
            vi.mocked(harness.value.preview).mock.calls.filter(([request]) => request?.pageNumber === 1 && !request.detail).length;
        const viewport = {
            full: { xNormalized: 0, yNormalized: 0, widthNormalized: 1, heightNormalized: 1, rotationDegrees: 0 as const },
        };
        const initialCalls = page1BaseCalls();

        try {
            await mounted.session.preview.requestDetail(viewport);
            await vi.waitFor(() => expect(page1BaseCalls()).toBe(initialCalls + 1));
            await vi.waitFor(() => expect(mounted.session.preview.resultCurrent.value).toBe(true));

            mounted.session.preview.navigate(1);
            await vi.waitFor(() => expect(mounted.session.preview.result.value?.pageNumber).toBe(2));

            mounted.session.preview.navigate(-1);
            await vi.waitFor(() => expect(mounted.session.preview.result.value?.pageNumber).toBe(1));
            const callsBeforeReturnDetail = page1BaseCalls();

            await mounted.session.preview.requestDetail(viewport);
            await vi.waitFor(() => expect(page1BaseCalls()).toBe(callsBeforeReturnDetail + 1));
        } finally {
            mounted.unmount();
        }
    });

    it.each(['stationary release', 'placement edit', 'explicit retry'] as const)(
        'settles a held same-key preview rebuild after %s',
        async (action) => {
            const harness = capabilityHarness();
            const rebuildStarted = Promise.withResolvers<void>();
            const rebuilt = Promise.withResolvers<IScanCleanupPreviewResult>();
            const placed = Promise.withResolvers<IScanCleanupPreviewResult>();
            const original = { ...previewResult(1, 'two-page-spread'), basePreviewId: 'original-base' };
            const rebuiltBase = { ...original, basePreviewId: 'rebuilt-base' };
            const placedBase = { ...original, basePreviewId: 'placed-base' };
            const manualBase = { ...original, basePreviewId: 'manual-retry-base' };
            let rebuildRequested = false;
            let manualRetry = false;
            const detailBaseIds: string[] = [];
            const viewport = {
                full: { xNormalized: 0, yNormalized: 0, widthNormalized: 1, heightNormalized: 1, rotationDegrees: 0 as const },
            };
            vi.mocked(harness.value.preview).mockImplementation((request) => {
                if (request.detail) {
                    detailBaseIds.push(request.detail.basePreviewId);
                    if (request.detail.basePreviewId === original.basePreviewId) {
                        rebuildRequested = true;
                        return Promise.resolve({ canceled: true, staleBase: true });
                    }
                    return Promise.resolve(rebuiltBase);
                }
                if (request.options.pageOverrides['1']?.placementOverrides?.left === 'top-center') {
                    return placed.promise;
                }
                if (manualRetry) {
                    return Promise.resolve(manualBase);
                }
                if (rebuildRequested) {
                    rebuildStarted.resolve();
                    return rebuilt.promise;
                }
                return Promise.resolve(original);
            });
            capability.value = harness.value;
            const active = ref(false);
            const held = ref(false);
            const mounted = mountSession(`held-preview-rebuild-${action}`, {
                active: () => active.value,
                holdSameKeyRebuild: () => held.value,
            });
            onTestFinished(mounted.unmount);
            await vi.waitFor(() => expect(mounted.session.settings.documentSettingsReady.value).toBe(true));
            mounted.session.settings.editDocumentSettings([], () => {
                mounted.session.settings.values.outputMode = 'bw';
                mounted.session.settings.values.pageAlignment = 'ink';
            });
            active.value = true;

            const { preview, selection } = mounted.session;
            await vi.waitFor(() => expect(preview.resultCurrent.value).toBe(true));
            const originalFrame = preview.frame.value;
            const published: Array<string | undefined> = [];
            onTestFinished(watch(preview.frame, (frame) => published.push(frame?.result.basePreviewId), { flush: 'sync' }));

            await preview.requestDetail(viewport);
            expect(detailBaseIds).toEqual([original.basePreviewId]);
            await rebuildStarted.promise;

            // Real input can capture the old, still-current overlay while the
            // worker rebuilds its expired detail base. Deliver the answer mid-drag.
            held.value = true;
            rebuilt.resolve(rebuiltBase);
            await rebuilt.promise;
            await nextTick();
            expect(preview.frame.value).toBe(originalFrame);
            expect(preview.resultCurrent.value).toBe(true);
            expect(published).toEqual([]);

            if (action === 'explicit retry') {
                // Only background rebuilds wait; an explicit retry supersedes the
                // staged result rather than publishing it when capture ends.
                manualRetry = true;
                preview.retry();
                await vi.waitFor(() => expect(preview.result.value?.basePreviewId).toBe(manualBase.basePreviewId));
                held.value = false;
                await nextTick();
                expect(published).toEqual([manualBase.basePreviewId]);
                return;
            }

            held.value = false;
            if (action === 'placement edit') {
                // Pointerup clears capture first, then commits its new placement
                // in the same task. The intermediate old placement must not flash.
                selection.updateCurrentPlacement('left', 'top-center');
                placed.resolve(placedBase);
                await vi.waitFor(() => expect(preview.result.value?.basePreviewId).toBe(placedBase.basePreviewId));
                expect(selection.currentPageOverride.value.placementOverrides).toEqual({ left: 'top-center' });
                expect(published).toEqual([placedBase.basePreviewId]);
            } else {
                await vi.waitFor(() => expect(preview.result.value?.basePreviewId).toBe(rebuiltBase.basePreviewId));
                expect(preview.frame.value?.key).toBe(originalFrame?.key);
                expect(preview.frame.value?.presentationKey).not.toBe(originalFrame?.presentationKey);
                expect(published).toEqual([rebuiltBase.basePreviewId]);
                await preview.requestDetail(viewport);
                expect(detailBaseIds).toEqual([original.basePreviewId, rebuiltBase.basePreviewId]);
            }
        },
    );

    it('auto-detects on open and does not auto-restart a document after user cancellation', async () => {
        const harness = capabilityHarness();
        capability.value = harness.value;
        const documentKey = `cancel-${Date.now()}`;
        const first = mountSession(documentKey);

        await vi.waitFor(() => expect(harness.value.detectAll).toHaveBeenCalledOnce());
        expect(Object.keys(first.session)).toEqual([
            'selection',
            'settings',
            'detection',
            'preview',
            'review',
            'run',
            'activity',
            'activityTimeline',
        ]);
        expect(first.session.detection.pending.value).toBe(true);
        await first.session.detection.cancel();
        harness.emitDetection(detectionState('detect-1', 'canceled'));
        first.unmount();

        const reopened = mountSession(documentKey);
        await nextTick();
        expect(harness.value.detectAll).toHaveBeenCalledOnce();
        expect(reopened.session.detection.pending.value).toBe(false);
        reopened.unmount();
    });

    it('shares global preferences across sessions while keeping output mode and detection scoped to its document', async () => {
        const harness = capabilityHarness();
        capability.value = harness.value;
        const firstKey = `preferences-a-${Date.now()}`;
        const secondKey = `preferences-b-${Date.now()}`;
        const first = mountSession(firstKey);
        const second = mountSession(secondKey);
        await expect.poll(() => first.session.settings.documentSettingsReady.value).toBe(true);
        await expect.poll(() => second.session.settings.documentSettingsReady.value).toBe(true);

        first.session.settings.editDocumentSettings([], () => {
            first.session.settings.values.outputMode = 'color';
        });
        expect(second.session.settings.values.outputMode).toBe('auto');
        second.session.settings.values.readingOrder = 'rtl';
        expect(first.session.settings.values.readingOrder).toBe('rtl');

        await vi.waitFor(() =>
            expect(JSON.parse(localStorage.getItem('evb.scanCleanup.settings.v1') ?? '{}')).toMatchObject({ readingOrder: 'rtl' }),
        );
        expect(JSON.parse(localStorage.getItem('evb.scanCleanup.settings.v1') ?? '{}')).not.toHaveProperty('outputMode');
        await vi.waitFor(() =>
            expect(JSON.parse(localStorage.getItem('evb.scanCleanup.documentOverrides.v1') ?? '{}')[firstKey]).toMatchObject({
                outputMode: 'color',
            }),
        );
        first.unmount();
        second.unmount();

        const reopened = mountSession(firstKey);
        await expect.poll(() => reopened.session.settings.documentSettingsReady.value).toBe(true);
        expect(reopened.session.settings.values.outputMode).toBe('color');
        reopened.unmount();
    });

    it('keeps another documents running job out of this workspaces controls', async () => {
        const harness = capabilityHarness();
        const canceledJobs: string[] = [];
        vi.mocked(harness.value.cancel).mockImplementation(async (jobId) => {
            canceledJobs.push(jobId);
            return true;
        });
        capability.value = harness.value;
        const mounted = mountSession('document-b');
        onTestFinished(() => mounted.unmount());
        Object.assign(scanCleanupRun, {
            activeJobId: requireJobId('document-a-job'),
            inFlight: true,
            ownerId: 'document-a-owner',
            ownerDocumentRef: requireDocumentRef('/docs/document-a.pdf'),
            ownerDocumentRevision: 'document-a-revision',
            jobState: {
                jobId: requireJobId('document-a-job'),
                status: 'running',
                progress: {
                    stage: 'rendering',
                    completedUnits: 1,
                    totalUnits: 3,
                    percent: 33,
                },
                updatedAtMs: requireEpochMs(1_000),
            },
        });

        expect.soft(mounted.session.run.isRunning.value).toBe(false);
        expect(mounted.session.run.jobProgress.value).toBeNull();
        await mounted.session.run.cancel();
        expect(canceledJobs).toEqual([]);
    });

    it("keeps another view's newer page edit when this view edits a different page", async () => {
        const harness = capabilityHarness();
        capability.value = harness.value;
        const identity = { sourceSha256: () => 'e'.repeat(64) };
        const first = mountSession('shared-source-later-edit', identity);
        const second = mountSession('shared-source-later-edit', identity);
        onTestFinished(() => {
            first.unmount();
            second.unmount();
        });
        await expect.poll(() => first.session.settings.documentSettingsReady.value).toBe(true);
        await expect.poll(() => second.session.settings.documentSettingsReady.value).toBe(true);
        first.session.selection.updatePageOverride(1, createScanCleanupPageOverride({ rotationDegrees: 90 }));
        await nextTick();
        await flushScanCleanupDocumentPreferencesStore();

        // The second view changes page 1 and the first view edits page 2
        // before it has read that change back.
        second.session.selection.updatePageOverride(1, createScanCleanupPageOverride({ rotationDegrees: 270 }));
        await nextTick();
        first.session.selection.updatePageOverride(2, createScanCleanupPageOverride({ rotationDegrees: 180 }));
        await nextTick();
        await flushScanCleanupDocumentPreferencesStore();

        const reopened = mountSession('shared-source-later-edit', identity);
        onTestFinished(() => reopened.unmount());
        await expect.poll(() => reopened.session.settings.documentSettingsReady.value).toBe(true);
        expect(reopened.session.settings.values.pageOverrides).toMatchObject({
            '1': { rotationDegrees: 270 },
            '2': { rotationDegrees: 180 },
        });
    });

    it('shows completed detection evidence when detection finishes before subscribe without polling', async () => {
        const harness = capabilityHarness();
        const terminal = detectionState('detect-early', 'completed');
        let retained: TScanCleanupDetectionJobState | null = null;
        vi.mocked(harness.value.detectAll).mockImplementation(async () => {
            // The owner streams terminal state before the renderer knows the
            // job ID. Subscribe returns the full retained projection.
            retained = terminal;
            harness.emitDetection(terminal);
            return {
                started: true,
                jobId: terminal.jobId,
            };
        });
        vi.mocked(harness.value.getDetectionJobState).mockRejectedValue(new Error('Direct detection-state read unavailable'));
        vi.mocked(harness.value.subscribeDetectionJob).mockImplementation(async (jobId) => (retained?.jobId === jobId ? retained : null));
        capability.value = harness.value;
        const mounted = mountSession('detection-finished-before-subscribe', { active: () => false });
        await vi.waitFor(() => expect(mounted.session.settings.documentSettingsReady.value).toBe(true));
        vi.useFakeTimers({ toFake: ['setTimeout', 'clearTimeout', 'Date'] });
        try {
            await mounted.session.detection.detectAllPages();

            expect(mounted.session.detection.terminalStatus.value).toBe('completed');
            expect(mounted.session.detection.authoritativeLayoutByPage.value.get(3)).toBe('single-uncut-page');
            expect(mounted.session.detection.pending.value).toBe(false);
        } finally {
            mounted.unmount();
            vi.useRealTimers();
        }
    });

    it('shows an error and releases the detection guard when the record retires before subscribe', async () => {
        const harness = capabilityHarness();
        // Both platform owners currently answer null for a retired record.
        vi.mocked(harness.value.subscribeDetectionJob).mockResolvedValue(null);
        vi.mocked(harness.value.getDetectionJobState).mockRejectedValue(new Error('Direct detection-state read unavailable'));
        capability.value = harness.value;
        const mounted = mountSession('detection-retired-before-subscribe', { active: () => false });
        await vi.waitFor(() => expect(mounted.session.settings.documentSettingsReady.value).toBe(true));
        vi.useFakeTimers({ toFake: ['setTimeout', 'clearTimeout', 'Date'] });
        try {
            await mounted.session.detection.detectAllPages();

            expect({
                pending: mounted.session.detection.pending.value,
                error: mounted.session.detection.error.value,
            }).toEqual({
                pending: false,
                error: expect.stringMatching(/scanCleanup\.errors\.detectionSubscriptionFailed/u),
            });
        } finally {
            mounted.unmount();
            vi.useRealTimers();
        }
    });

    it('keeps completed detection evidence when the pending subscription rejects', async () => {
        const harness = capabilityHarness();
        const subscribing = Promise.withResolvers<void>();
        const subscription = Promise.withResolvers<TScanCleanupDetectionJobState | null>();
        vi.mocked(harness.value.subscribeDetectionJob).mockImplementation(() => {
            subscribing.resolve();
            return subscription.promise;
        });
        vi.mocked(harness.value.cancelDetection).mockImplementation(async () => {
            harness.emitDetection(detectionState('detect-1', 'canceled'));
            return true;
        });
        capability.value = harness.value;
        const mounted = mountSession('detection-completed-during-subscribe', { active: () => false });
        onTestFinished(() => mounted.unmount());
        await vi.waitFor(() => expect(mounted.session.settings.documentSettingsReady.value).toBe(true));
        const { detection } = mounted.session;

        const started = detection.detectAllPages();
        await subscribing.promise;
        harness.emitDetection(detectionState('detect-1', 'completed'));
        subscription.reject(new Error('subscription transport failed'));
        await started;

        expect(detection.terminalStatus.value).toBe('completed');
        expect(detection.authoritativeLayoutByPage.value.get(3)).toBe('single-uncut-page');
        expect(detection.error.value).toBe('');
    });

    it.each(['retired', 'disconnected'] as const)('ends pending detection only when its own channel reports %s', async (status) => {
        const harness = capabilityHarness();
        capability.value = harness.value;
        const mounted = mountSession(`detection-closure-${status}`, { active: () => false });
        try {
            await vi.waitFor(() => expect(mounted.session.settings.documentSettingsReady.value).toBe(true));
            const { detection } = mounted.session;
            await detection.detectAllPages();
            harness.emitDetection(detectionState('detect-1', 'completed'));
            expect(detection.terminalStatus.value).toBe('completed');
            await detection.detectAllPages();
            expect(detection.pending.value).toBe(true);

            harness.emitDetection({ jobId: requireJobId('detect-1'), status });

            expect(detection.pending.value).toBe(true);
            expect(detection.error.value).toBe('');

            harness.emitDetection({ jobId: requireJobId('detect-2'), status });

            expect(detection.pending.value).toBe(false);
            expect(detection.error.value).toBe('scanCleanup.errors.detectionSubscriptionFailed');
        } finally {
            mounted.unmount();
        }
    });

    it('rejects an older subscribe response after a newer detection event without regressing progress or maps', async () => {
        const harness = capabilityHarness();
        const subscription = Promise.withResolvers<TScanCleanupDetectionJobState | null>();
        vi.mocked(harness.value.subscribeDetectionJob).mockImplementation(() => subscription.promise);
        capability.value = harness.value;
        const mounted = mountSession(`monotonic-detection-${Date.now()}`);

        await vi.waitFor(() => expect(harness.value.subscribeDetectionJob).toHaveBeenCalledOnce());
        const newerUpdatedAt = requireEpochMs(Date.now() + 1_000);
        const newer = detectionState('detect-1', 'completed');
        newer.status = 'running';
        newer.results = newer.results.slice(0, 2);
        newer.results[0] = {
            ...newer.results[0]!,
            classification: 'two-page-spread',
            recommendedOutputMode: 'color',
            recommendedOutputModeConfidence: 0.93,
        };
        newer.progress = {
            stage: 'detecting',
            completedUnits: 2,
            totalUnits: 3,
            percent: 200 / 3,
            completedPageNumbers: [1, 2],
        };
        newer.updatedAtMs = newerUpdatedAt;
        harness.emitDetection(newer);
        await vi.waitFor(() => expect(mounted.session.detection.jobProgress.value?.completedUnits).toBe(2));
        expect(mounted.session.detection.authoritativeLayoutByPage.value.get(1)).toBe('two-page-spread');
        expect(mounted.session.detection.recommendedOutputModeByPage.value.get(1)).toBe('color');

        subscription.resolve({
            ...detectionState('detect-1', 'queued'),
            updatedAtMs: requireEpochMs(newerUpdatedAt - 1),
        });
        await subscription.promise;
        await nextTick();

        expect(mounted.session.detection.jobProgress.value?.completedUnits).toBe(2);
        expect(mounted.session.detection.authoritativeLayoutByPage.value.get(1)).toBe('two-page-spread');
        expect(mounted.session.detection.recommendedOutputModeByPage.value.get(1)).toBe('color');
        mounted.unmount();
    });

    it('queues an Auto cleanup click until every included page has a durable mode decision', async () => {
        const harness = capabilityHarness();
        capability.value = harness.value;
        const mounted = mountSession(`auto-decision-lock-${Date.now()}`);
        await vi.waitFor(() => expect(isDetectionActive(mounted.session.detection)).toBe(true));
        const partialResultAt = requireEpochMs(Date.now() + 1_000);
        harness.emitDetection({
            jobId: requireJobId('detect-1'),
            status: 'running',
            progress: {
                stage: 'detecting',
                completedUnits: 1,
                totalUnits: 3,
                percent: 100 / 3,
                completedPageNumbers: [1],
            },
            results: [
                {
                    pageNumber: requirePageNumber(1),
                    classification: 'two-page-spread',
                    confidence: 0.94,
                    cutterXPx: 100,
                    tier1Verdict: 'two-page-spread',
                    reconciled: false,
                    clusterAgreement: 0,
                    documentPrior: null,
                    recommendedOutputMode: 'bw',
                    sourcePageMetadata: {
                        pageNumber: requirePageNumber(1),
                        xPoints: 0,
                        yPoints: 0,
                        widthPoints: 612,
                        heightPoints: 792,
                        rotation: 0,
                        sourceDpi: 300,
                    },
                },
            ],
            updatedAtMs: partialResultAt,
        });
        await vi.waitFor(() =>
            expect(mounted.session.activity.value?.count).toEqual({
                completed: 1,
                total: 3,
            }),
        );
        expect(mounted.session.run.canRun.value).toBe(true);
        vi.mocked(harness.value.start).mockResolvedValue({
            started: true,
            jobId: requireJobId('cleanup-after-auto-lock'),
            outputPdfPath: '/managed/cleanup-after-auto-lock.pdf',
        });
        vi.mocked(harness.value.subscribeJob).mockResolvedValue({
            jobId: requireJobId('cleanup-after-auto-lock'),
            status: 'canceled',
            progress: {
                stage: 'queued',
                completedUnits: 0,
                totalUnits: 3,
                percent: 0,
                completedPageNumbers: [],
            },
            updatedAtMs: requireEpochMs(Date.now() + 3),
        });
        const run = mounted.session.run.run();
        await vi.waitFor(() => expect(mounted.session.run.waitingForDetection.value).toBe(true));
        expect(mounted.session.activity.value).toMatchObject({
            run: true,
            phase: 'analyze',
        });
        expect(mounted.session.run.isRunning.value).toBe(true);
        expect(harness.value.cancelDetection).not.toHaveBeenCalled();
        expect(harness.value.start).not.toHaveBeenCalled();

        const completed = detectionState('detect-1', 'completed');
        completed.results = completed.results.map((result) => ({
            ...result,
            recommendedOutputMode: result.pageNumber === 1 ? 'bw' : 'grayscale',
        }));
        completed.updatedAtMs = requireEpochMs(partialResultAt + 1);
        harness.emitDetection(completed);
        await run;
        expect(harness.value.cancelDetection).not.toHaveBeenCalled();
        expect(harness.value.start).toHaveBeenCalledOnce();
        expect(harness.value.start).toHaveBeenCalledWith(
            expect.objectContaining({
                outputModeRecommendations: {
                    '1': 'bw',
                    '2': 'grayscale',
                    '3': 'grayscale',
                },
            }),
        );
        expect(scanCleanupAutoDetectionCanceledDocuments.size).toBe(0);
        mounted.unmount();
    });

    it('cancels any in-flight preview and starts cleanup immediately without waiting for preview refresh', async () => {
        const harness = capabilityHarness();
        const finalPreview = Promise.withResolvers<IScanCleanupPreviewResult>();
        vi.mocked(harness.value.preview).mockImplementation(async (request) => {
            if (request.visible === true && request.layoutDetectionComplete) {
                return finalPreview.promise;
            }
            return previewResult(request.pageNumber, 'single-uncut-page');
        });
        vi.mocked(harness.value.start).mockResolvedValue({
            started: true,
            jobId: requireJobId('cleanup-immediate-start'),
            outputPdfPath: '/managed/cleanup-immediate-start.pdf',
        });
        vi.mocked(harness.value.subscribeJob).mockResolvedValue({
            jobId: requireJobId('cleanup-immediate-start'),
            status: 'canceled',
            progress: {
                stage: 'queued',
                completedUnits: 0,
                totalUnits: 3,
                percent: 0,
                completedPageNumbers: [],
            },
            updatedAtMs: requireEpochMs(Date.now() + 1),
        });
        capability.value = harness.value;
        const mounted = mountSession(`immediate-run-cancels-preview-${Date.now()}`);
        try {
            mounted.session.settings.values.outputMode = 'grayscale';
            await vi.waitFor(() => expect(mounted.session.preview.resultCurrent.value).toBe(true));

            harness.emitDetection(detectionState('detect-1', 'completed'));
            await vi.waitFor(() => expect(mounted.session.detection.terminalStatus.value).toBe('completed'));
            expect(mounted.session.preview.resultCurrent.value).toBe(false);

            // Wait until the deferred final preview is in flight, then clear
            // cancelPreview calls made while it was being scheduled.
            await vi.waitFor(() =>
                expect(harness.value.preview).toHaveBeenCalledWith(
                    expect.objectContaining({
                        visible: true,
                        layoutDetectionComplete: true,
                    }),
                ),
            );
            vi.mocked(harness.value.cancelPreview).mockClear();

            // Clean up must not block behind a pending final preview render.
            await mounted.session.run.run();

            expect(mounted.session.run.error.value).toBe('');
            expect(harness.value.cancelPreview).toHaveBeenCalledWith(
                expect.objectContaining({
                    invalidateRawCache: false,
                }),
            );
            expect(harness.value.start).toHaveBeenCalledOnce();
        } finally {
            finalPreview.resolve(previewResult(1, 'single-uncut-page'));
            mounted.unmount();
        }
    });

    it('keeps run-owned detection alive when its cleanup tab becomes inactive', async () => {
        const harness = capabilityHarness();
        const active = ref(true);
        const documentKey = `hidden-run-detection-${Date.now()}`;
        capability.value = harness.value;
        const mounted = mountSession(documentKey, { active: () => active.value });
        await vi.waitFor(() => expect(isDetectionActive(mounted.session.detection)).toBe(true));
        mounted.session.settings.values.outputMode = 'grayscale';
        await nextTick();
        vi.mocked(harness.value.start).mockResolvedValue({
            started: true,
            jobId: requireJobId('cleanup-after-hidden-detection'),
            outputPdfPath: '/managed/cleanup-after-hidden-detection.pdf',
        });
        vi.mocked(harness.value.subscribeJob).mockResolvedValue({
            jobId: requireJobId('cleanup-after-hidden-detection'),
            status: 'canceled',
            progress: {
                stage: 'queued',
                completedUnits: 0,
                totalUnits: 3,
                percent: 0,
                completedPageNumbers: [],
            },
            updatedAtMs: requireEpochMs(Date.now() + 1),
        });

        const run = mounted.session.run.run();
        await vi.waitFor(() => expect(mounted.session.run.waitingForDetection.value).toBe(true));
        vi.mocked(harness.value.cancelPreview).mockClear();
        active.value = false;
        await nextTick();

        expect(harness.value.cancelDetection).not.toHaveBeenCalled();
        expect(harness.value.cancelPreview).toHaveBeenCalledWith(
            expect.objectContaining({
                documentRevision: documentKey,
                invalidateRawCache: false,
                ownerId: mounted.session.run.ownerId,
                sourcePdfPath: expect.stringContaining('hidden-run-detection'),
            }),
        );
        expect(harness.value.start).not.toHaveBeenCalled();

        harness.emitDetection(detectionState('detect-1', 'completed'));
        await run;

        expect(harness.value.cancelDetection).not.toHaveBeenCalled();
        expect(harness.value.start).toHaveBeenCalledOnce();
        expect(getScanCleanupRunError(mounted.session.run.ownerId)).toBe('');
        mounted.unmount();
    });

    it('starts and waits for scheduled replacement detection when Run lands in the empty-state turn', async () => {
        const harness = capabilityHarness();
        capability.value = harness.value;
        const mounted = mountSession(`run-before-scheduled-detection-${Date.now()}`);
        await vi.waitFor(() => expect(isDetectionActive(mounted.session.detection)).toBe(true));
        harness.emitDetection(detectionState('detect-1', 'completed'));
        await vi.waitFor(() => expect(mounted.session.detection.terminalStatus.value).toBe('completed'));
        mounted.session.settings.values.outputMode = 'grayscale';
        mounted.session.settings.values.marginsMm.leftMm = 6;
        await nextTick();

        // Invalidating evidence clears the terminal snapshot and schedules a
        // replacement for the next timer turn. This used to look idle to Run,
        // which immediately surfaced evidenceMissing without starting work.
        expect(mounted.session.detection.terminalStatus.value).toBeNull();
        expect(mounted.session.detection.pending.value).toBe(false);
        vi.mocked(harness.value.start).mockResolvedValue({
            started: true,
            jobId: requireJobId('cleanup-after-scheduled-detection'),
            outputPdfPath: '/managed/cleanup-after-scheduled-detection.pdf',
        });
        vi.mocked(harness.value.subscribeJob).mockResolvedValue({
            jobId: requireJobId('cleanup-after-scheduled-detection'),
            status: 'canceled',
            progress: {
                stage: 'queued',
                completedUnits: 0,
                totalUnits: 3,
                percent: 0,
                completedPageNumbers: [],
            },
            updatedAtMs: requireEpochMs(Date.now() + 1),
        });

        const run = mounted.session.run.run();
        await nextTick();

        expect(mounted.session.run.waitingForDetection.value).toBe(true);
        expect(mounted.session.activity.value).toMatchObject({
            run: true,
            phase: 'analyze',
        });
        expect(mounted.session.run.isRunning.value).toBe(true);
        await vi.waitFor(() => expect(harness.value.detectAll).toHaveBeenCalledTimes(2));
        expect(harness.value.start).not.toHaveBeenCalled();

        harness.emitDetection(detectionState('detect-2', 'completed'));
        await run;

        expect(getScanCleanupRunError(mounted.session.run.ownerId)).toBe('');
        expect(harness.value.start).toHaveBeenCalledOnce();
        mounted.unmount();
    });

    it('promotes an in-flight path detection without a second native request', async () => {
        const harness = capabilityHarness();
        const sourcePath = requireDocumentRef('/docs/identity-promotion.pdf');
        const sourceSha256 = ref<string | null>(null);
        capability.value = harness.value;
        const mounted = mountSession('identity-promotion', {
            documentKey: () => sourcePath,
            documentRevision: () => 'stable-revision',
            sourcePath: () => sourcePath,
            sourceSha256: () => sourceSha256.value,
        });

        await vi.waitFor(() => expect(harness.value.detectAll).toHaveBeenCalledOnce());
        vi.mocked(harness.value.cancelDetection).mockClear();
        sourceSha256.value = 'e'.repeat(64);
        await nextTick();

        expect(harness.value.detectAll).toHaveBeenCalledOnce();
        expect(harness.value.cancelDetection).not.toHaveBeenCalled();
        expect(isDetectionActive(mounted.session.detection)).toBe(true);

        harness.emitDetection(detectionState('detect-1', 'completed'));
        await vi.waitFor(() => expect(mounted.session.detection.terminalStatus.value).toBe('completed'));
        expect(scanCleanupDetectionSessionCache.has(`${'e'.repeat(64)}\u0000stable-revision`)).toBe(true);
        expect(scanCleanupDetectionSessionCache.has(`${sourcePath}\u0000stable-revision`)).toBe(false);
        mounted.unmount();
    });

    it('reuses completed detection after authoritative reopen but invalidates it on settings change', async () => {
        const harness = capabilityHarness();
        const sourcePath = requireDocumentRef('/docs/authoritative-reopen.pdf');
        const sourceSha256 = '1'.repeat(64);
        const options = {
            documentKey: () => sourcePath,
            documentRevision: () => 'stable-revision',
            sourcePath: () => sourcePath,
            sourceSha256: () => sourceSha256,
        };
        capability.value = harness.value;
        const first = mountSession('authoritative-reopen', options);
        await vi.waitFor(() => expect(harness.value.detectAll).toHaveBeenCalledOnce());
        harness.emitDetection(detectionState('detect-1', 'completed'));
        await vi.waitFor(() => expect(first.session.detection.terminalStatus.value).toBe('completed'));
        first.unmount();

        const reopened = mountSession('authoritative-reopen', options);
        onTestFinished(() => reopened.unmount());
        await vi.waitFor(() => expect(reopened.session.detection.terminalStatus.value).toBe('completed'));
        expect(harness.value.detectAll).toHaveBeenCalledOnce();

        reopened.session.settings.values.layoutMode = 'force-single';
        await vi.waitFor(() => expect(harness.value.detectAll).toHaveBeenCalledTimes(2));
    });

    it('clears detection evidence on a path change and runs cleanup with only the new source evidence', async () => {
        const harness = capabilityHarness();
        const sourcePath = ref<TDocumentRef>(requireDocumentRef('/docs/immediate-run-first.pdf'));
        const documentKey = ref('immediate-run-first');
        capability.value = harness.value;
        const mounted = mountSession('immediate-run-first', {
            documentKey: () => documentKey.value,
            documentRevision: () => 'shared-revision',
            sourcePath: () => sourcePath.value,
        });
        onTestFinished(() => mounted.unmount());
        const { detection } = mounted.session;
        const first = {
            ...detectionState('detect-1', 'completed'),
            detectionResultStoreId: 'first-store',
        };
        first.results = first.results.map((result) => ({
            ...result,
            recommendedOutputMode: 'grayscale',
        }));
        const second = {
            ...detectionState('detect-2', 'completed'),
            detectionResultStoreId: 'second-store',
        };
        second.results = second.results.map((result) => ({
            ...result,
            recommendedOutputMode: 'bw',
            pagePlanEvidence: {
                ...result.pagePlanEvidence!,
                rotationDegrees: 90,
            },
        }));

        await vi.waitFor(() => expect(isDetectionActive(detection)).toBe(true));
        harness.emitDetection({ ...first, updatedAtMs: requireEpochMs(Date.now()) });
        expect(detection.terminalStatus.value).toBe('completed');
        expect(detection.recommendedOutputModeByPage.value.get(1)).toBe('grayscale');
        expect(detection.getPreviewPageEvidence(1)?.pagePlanEvidence).toEqual(first.results[0]!.pagePlanEvidence);
        expect(detection.detectionResultStoreId.value).toBe('first-store');
        mounted.session.settings.values.outputMode = 'grayscale';
        await nextTick();
        vi.mocked(harness.value.start).mockResolvedValue({
            started: true,
            jobId: requireJobId('cleanup-second-document'),
            outputPdfPath: '/managed/cleanup-second-document.pdf',
        });
        vi.mocked(harness.value.subscribeJob).mockResolvedValue({
            jobId: requireJobId('cleanup-second-document'),
            status: 'canceled',
            progress: {
                stage: 'queued',
                completedUnits: 0,
                totalUnits: 3,
                percent: 0,
                completedPageNumbers: [],
            },
            updatedAtMs: requireEpochMs(Date.now() + 1),
        });

        const secondPath = requireDocumentRef('/docs/immediate-run-second.pdf');
        sourcePath.value = secondPath;
        // Verify the path change alone, before publishing the new legacy key.
        // Keep exercising B's cleanup even if main still exposes A's evidence.
        expect
            .soft({
                settled: detection.settledPages.value.size,
                recommendations: detection.recommendedOutputModeByPage.value.size,
                pagePlans: detection.resolveConversionEvidence(null).pagePlanEvidenceCount,
                storeId: detection.detectionResultStoreId.value,
                terminalStatus: detection.terminalStatus.value,
            })
            .toEqual({
                settled: 0,
                recommendations: 0,
                pagePlans: 0,
                storeId: null,
                terminalStatus: null,
            });
        documentKey.value = 'immediate-run-second';
        const run = mounted.session.run.run();
        expect(mounted.session.run.waitingForDetection.value).toBe(true);
        expect(mounted.session.activity.value).toMatchObject({
            run: true,
            phase: 'analyze',
        });
        expect(harness.value.start).not.toHaveBeenCalled();

        await vi.waitFor(() => expect(isDetectionActive(detection)).toBe(true));
        harness.emitDetection({ ...first, updatedAtMs: requireEpochMs(Date.now()) });
        // Drain the run continuations that the stale event could have woken.
        await new Promise<void>((resolve) => setImmediate(resolve));
        expect(mounted.session.run.waitingForDetection.value).toBe(true);
        expect(detection.terminalStatus.value).toBeNull();
        expect(detection.settledPages.value.size).toBe(0);
        expect(detection.detectionResultStoreId.value).toBeNull();
        expect(harness.value.start).not.toHaveBeenCalled();

        harness.emitDetection({ ...second, updatedAtMs: requireEpochMs(Date.now()) });
        await run;

        expect(detection.terminalStatus.value).toBe('completed');
        expect(detection.recommendedOutputModeByPage.value).toEqual(
            new Map([
                [1, 'bw'],
                [2, 'bw'],
                [3, 'bw'],
            ]),
        );
        expect(detection.resolveConversionEvidence(null).pagePlanEvidenceByPage).toEqual(
            new Map(second.results.map((result) => [result.pageNumber, result.pagePlanEvidence])),
        );
        expect(harness.value.start).toHaveBeenCalledExactlyOnceWith(
            expect.objectContaining({
                sourcePdfPath: secondPath,
                documentRevision: 'shared-revision',
                detectionResultStoreId: 'second-store',
            }),
        );
        // Store-backed cleanup uses the store descriptor for all page evidence.
        const [request] = vi.mocked(harness.value.start).mock.lastCall!;
        expect(request).not.toHaveProperty('outputModeRecommendations');
        expect(request).not.toHaveProperty('pagePlanEvidenceByPage');
        expect(getScanCleanupRunError(mounted.session.run.ownerId)).toBe('');
    });

    it('serializes lifecycle replacement detection behind the exact old cancellation', async () => {
        const harness = capabilityHarness();
        const sourceSha256 = ref<string | null>(null);
        const deferredCancellation = Promise.withResolvers<boolean>();
        capability.value = harness.value;
        const mounted = mountSession(`serialized-detection-retirement-${Date.now()}`, {
            documentRevision: () => 'revision-1',
            sourceSha256: () => sourceSha256.value,
        });
        await vi.waitFor(() => expect(isDetectionActive(mounted.session.detection)).toBe(true));
        vi.mocked(harness.value.cancelDetection).mockImplementationOnce(() => deferredCancellation.promise);

        sourceSha256.value = 'd'.repeat(64);
        await nextTick();
        await vi.waitFor(() =>
            expect(harness.value.cancelDetection).toHaveBeenCalledWith('detect-1', {
                ownerId: mounted.session.run.ownerId,
                documentRevision: 'revision-1',
            }),
        );
        await nextTick();
        await Promise.resolve();

        expect(harness.value.detectAll).toHaveBeenCalledOnce();
        expect(mounted.session.detection.terminalStatus.value).toBeNull();

        deferredCancellation.resolve(true);
        harness.emitDetection(detectionState('detect-1', 'canceled'));
        await vi.waitFor(() => expect(harness.value.detectAll).toHaveBeenCalledTimes(2));

        expect(isDetectionActive(mounted.session.detection)).toBe(true);
        expect(mounted.session.detection.terminalStatus.value).toBeNull();
        harness.emitDetection(detectionState('detect-2', 'completed'));
        await vi.waitFor(() => expect(mounted.session.detection.terminalStatus.value).toBe('completed'));
        await nextTick();
        await Promise.resolve();
        expect(harness.value.detectAll).toHaveBeenCalledTimes(2);
        mounted.unmount();
    });

    it('reports canceled detection as a typed run error', async () => {
        const harness = capabilityHarness();
        capability.value = harness.value;
        const mounted = mountSession(`canceled-before-run-${Date.now()}`);
        await vi.waitFor(() => expect(harness.value.detectAll).toHaveBeenCalledOnce());
        harness.emitDetection(detectionState('detect-1', 'canceled'));
        await vi.waitFor(() => expect(mounted.session.detection.pending.value).toBe(false));
        mounted.session.settings.values.outputMode = 'grayscale';
        await nextTick();

        await mounted.session.run.run();

        expect(harness.value.start).not.toHaveBeenCalled();
        expect(getScanCleanupRunError(mounted.session.run.ownerId)).toBe('scanCleanup.detectAll.evidenceMissing');
        expect(getScanCleanupRunErrorCode(mounted.session.run.ownerId)).toBe('canceled');
        mounted.unmount();
    });

    it('rejects a revision-changed run after the detection lifecycle retires its job', async () => {
        const harness = capabilityHarness();
        const revision = ref('revision-1');
        capability.value = harness.value;
        const mounted = mountSession(`revision-during-cancel-${Date.now()}`, { documentRevision: () => revision.value });
        await vi.waitFor(() => expect(isDetectionActive(mounted.session.detection)).toBe(true));
        mounted.session.settings.values.outputMode = 'grayscale';
        await nextTick();
        const run = mounted.session.run.run();
        await vi.waitFor(() => expect(mounted.session.run.waitingForDetection.value).toBe(true));
        expect(mounted.session.activity.value).toMatchObject({
            run: true,
            phase: 'analyze',
        });
        revision.value = 'revision-2';
        await nextTick();
        harness.emitDetection(detectionState('detect-1', 'completed'));
        await run;

        // Changing the source revision retires the detection session itself;
        // the cleanup run still only waits and then rejects its stale click.
        expect(harness.value.cancelDetection).toHaveBeenCalledOnce();
        expect(harness.value.cancelDetection).toHaveBeenCalledWith('detect-1', {
            ownerId: mounted.session.run.ownerId,
            documentRevision: 'revision-1',
        });
        expect(harness.value.start).not.toHaveBeenCalled();
        expect(getScanCleanupRunError(mounted.session.run.ownerId)).toBe('scanCleanup.documentChangedBeforeRun');
        mounted.unmount();
    });

    it('retires a deferred detect-all request and starts the replacement revision', async () => {
        const harness = capabilityHarness();
        const revision = ref('revision-1');
        const deferred = Promise.withResolvers<{
            started: true;
            jobId: TJobId;
        }>();
        vi.mocked(harness.value.detectAll)
            .mockImplementationOnce(() => deferred.promise)
            .mockResolvedValueOnce({
                started: true,
                jobId: requireJobId('detect-revision-2'),
            });
        capability.value = harness.value;
        const documentKey = `revision-during-detect-all-${Date.now()}`;
        const mounted = mountSession(documentKey, { documentRevision: () => revision.value });

        await vi.waitFor(() => expect(harness.value.detectAll).toHaveBeenCalledOnce());
        revision.value = 'revision-2';
        await nextTick();
        deferred.resolve({
            started: true,
            jobId: requireJobId('detect-revision-1'),
        });

        await vi.waitFor(() => expect(harness.value.detectAll).toHaveBeenCalledTimes(2));
        expect(harness.value.cancelDetection).toHaveBeenCalledWith('detect-revision-1', {
            ownerId: mounted.session.run.ownerId,
            documentRevision: 'revision-1',
        });
        expect(harness.value.subscribeDetectionJob).not.toHaveBeenCalledWith('detect-revision-1', expect.anything());
        expect(scanCleanupDetectionSessionCache.size).toBe(0);
        expect(harness.value.detectAll).toHaveBeenLastCalledWith(expect.objectContaining({ documentRevision: 'revision-2' }));
        await nextTick();
        await Promise.resolve();
        expect(harness.value.detectAll).toHaveBeenCalledTimes(2);
        mounted.unmount();
    });

    it('surfaces a failed run after the document workspace remounts with a new owner', async () => {
        const harness = capabilityHarness();
        const revision = ref('revision-1');
        const documentKey = `persisted-run-error-${Date.now()}`;
        const sourcePath = requireDocumentRef(`/docs/${documentKey}.pdf`);
        capability.value = harness.value;
        const first = mountSession(documentKey, { documentRevision: () => revision.value });
        await vi.waitFor(() => expect(harness.value.detectAll).toHaveBeenCalledOnce());
        setScanCleanupRunError(first.session.run.ownerId, 'Native cleanup failed', 'internal', sourcePath, revision.value);
        first.unmount();

        const second = mountSession(documentKey, { documentRevision: () => revision.value });
        expect(second.session.run.error.value).toBe('Native cleanup failed');
        expect(second.session.run.errorCode.value).toBe('internal');
        expect(second.session.run.ownerId).not.toBe(first.session.run.ownerId);

        revision.value = 'revision-2';
        await nextTick();
        expect(second.session.run.error.value).toBe('');
        revision.value = 'revision-1';
        await nextTick();
        expect(second.session.run.error.value).toBe('Native cleanup failed');
        second.session.run.dismissError();
        expect(second.session.run.error.value).toBe('');
        second.unmount();
    });

    it('starts cleanup from one atomic click-time request after detection completes', async () => {
        const harness = capabilityHarness();
        capability.value = harness.value;
        const mounted = mountSession(`atomic-run-request-${Date.now()}`);
        await vi.waitFor(() => expect(isDetectionActive(mounted.session.detection)).toBe(true));
        mounted.session.settings.values.outputMode = 'mixed';
        mounted.session.settings.values.thickness = 2;
        mounted.session.selection.setSettingsTab('pages');
        vi.mocked(harness.value.start).mockResolvedValue({
            started: true,
            jobId: requireJobId('atomic-cleanup'),
            outputPdfPath: '/managed/atomic-cleanup.pdf',
        });
        vi.mocked(harness.value.subscribeJob).mockResolvedValue({
            jobId: requireJobId('atomic-cleanup'),
            status: 'canceled',
            progress: {
                stage: 'queued',
                completedUnits: 0,
                totalUnits: 3,
                percent: 0,
                completedPageNumbers: [],
            },
            updatedAtMs: requireEpochMs(Date.now() + 3),
        });

        const run = mounted.session.run.run();
        await vi.waitFor(() => expect(mounted.session.run.waitingForDetection.value).toBe(true));
        expect(mounted.session.activity.value).toMatchObject({
            run: true,
            phase: 'analyze',
        });
        mounted.session.settings.values.outputMode = 'color';
        mounted.session.settings.values.thickness = -3;
        harness.emitDetection(detectionState('detect-1', 'completed'));
        await run;

        expect(harness.value.cancelDetection).not.toHaveBeenCalled();
        expect(harness.value.start).toHaveBeenCalledWith(
            expect.objectContaining({
                documentRevision: expect.any(String),
                sourcePdfPath: expect.stringContaining('atomic-run-request'),
                options: expect.objectContaining({
                    outputMode: 'mixed',
                    thickness: 2,
                    marginsMm: expect.objectContaining({ leftMm: 5 }),
                }),
            }),
        );
        mounted.unmount();
    });

    it('records a thrown cleanup bridge error for the global toast coordinator', async () => {
        const harness = capabilityHarness();
        capability.value = harness.value;
        const mounted = mountSession(`run-bridge-error-${Date.now()}`);
        await vi.waitFor(() => expect(isDetectionActive(mounted.session.detection)).toBe(true));
        harness.emitDetection(detectionState('detect-1', 'completed'));
        await vi.waitFor(() => expect(mounted.session.detection.pending.value).toBe(false));
        mounted.session.settings.values.outputMode = 'grayscale';
        await nextTick();
        vi.mocked(harness.value.start).mockRejectedValue(new Error('scan-cleanup IPC codec failed'));

        await mounted.session.run.run();

        expect(getScanCleanupRunError(mounted.session.run.ownerId)).toBe('scanCleanup.errors.internal (scan-cleanup IPC codec failed)');
        mounted.unmount();
    });

    it('keeps detection idle when the global run stops without the surface re-activating', async () => {
        const harness = capabilityHarness();
        capability.value = harness.value;
        const mounted = mountSession(`run-stop-${Date.now()}`);

        await vi.waitFor(() => expect(harness.value.detectAll).toHaveBeenCalledOnce());
        // A terminal detection state is delivered before the global run guard.
        harness.emitDetection(detectionState('detect-1', 'canceled'));
        scanCleanupRun.inFlight = true;
        await nextTick();

        // Run completion hands off to the generated document; the source
        // workspace must not restart full-document detection the instant the
        // guard clears, or it races the output handoff.
        scanCleanupRun.inFlight = false;
        await nextTick();
        await nextTick();

        expect(harness.value.detectAll).toHaveBeenCalledOnce();
        expect(mounted.session.detection.pending.value).toBe(false);
        mounted.unmount();
    });

    it('retains review evidence outside the renderer result window', () => {
        const state = detectionState('detect-large', 'completed', 1025);
        state.reviewEvidence = [{ pageNumber: requirePageNumber(1), confidence: 0.2 }];
        const projected = projectScanCleanupDetectionStateForRenderer(state);
        expect(projected.results).toHaveLength(256);
        expect(projected.results.some((result) => result.pageNumber === 1)).toBe(false);
        expect(projected.reviewEvidence).toEqual([{ pageNumber: 1, confidence: 0.2 }]);
    });

    it('restores layout and sideways review evidence when rotation is undone during replacement detection', async () => {
        const harness = capabilityHarness();
        capability.value = harness.value;
        const mounted = mountSession(`undo-rotation-evidence-${Date.now()}`);

        await vi.waitFor(() => expect(harness.value.detectAll).toHaveBeenCalledOnce());
        const completed = detectionState('detect-1', 'completed');
        completed.results[0] = {
            ...completed.results[0]!,
            confidence: 0.2,
            textAxis: { sideways: true, confidence: 0.98 },
        };
        harness.emitDetection(completed);
        await vi.waitFor(() => expect(mounted.session.detection.reviewEvidenceByPage.value.get(1)?.textAxis?.sideways).toBe(true));

        mounted.session.selection.updatePageOverride(1, createScanCleanupPageOverride({ rotationDegrees: 90 }));
        await vi.waitFor(() => expect(harness.value.detectAll).toHaveBeenCalledTimes(2));
        expect(isDetectionActive(mounted.session.detection)).toBe(true);

        mounted.session.selection.updatePageOverride(1, createScanCleanupPageOverride({ rotationDegrees: 0 }));
        await nextTick();
        expect(mounted.session.detection.reviewEvidenceByPage.value.get(1)).toMatchObject({
            confidence: 0.2,
            textAxis: { sideways: true, confidence: 0.98 },
        });
        mounted.unmount();
    });

    it('preserves recommendations across output-mode changes and keeps them usable back in auto', async () => {
        const harness = capabilityHarness();
        capability.value = harness.value;
        const mounted = mountSession(`output-mode-recommendation-${Date.now()}`);

        await vi.waitFor(() => expect(harness.value.detectAll).toHaveBeenCalledOnce());
        const completed = detectionState('detect-1', 'completed');
        completed.results[0] = {
            ...completed.results[0]!,
            recommendedOutputMode: 'color',
            recommendedOutputModeConfidence: 0.94,
            recommendedOutputModeReason: 'blank',
        };
        harness.emitDetection(completed);
        await vi.waitFor(() => expect(mounted.session.detection.recommendedOutputModeByPage.value.get(1)).toBe('color'));
        expect(mounted.session.detection.blankPageCount.value).toBe(1);

        mounted.session.settings.values.outputMode = 'bw';
        await nextTick();
        expect(mounted.session.detection.recommendedOutputModeByPage.value.get(1)).toBe('color');
        expect(mounted.session.detection.recommendedOutputModeConfidenceByPage.value.get(1)).toBe(0.94);

        harness.emitDetection(completed);
        expect(mounted.session.detection.recommendedOutputModeByPage.value.get(1)).toBe('color');

        mounted.session.settings.values.outputMode = 'auto';
        await nextTick();
        await nextTick();
        expect(mounted.session.detection.recommendedOutputModeByPage.value.get(1)).toBe('color');
        expect(harness.value.detectAll).toHaveBeenCalledOnce();
        mounted.unmount();
    });

    it('reports blank pages a completed detection counted beyond its result window', async () => {
        const harness = capabilityHarness();
        capability.value = harness.value;
        const mounted = mountSession(`blank-page-count-${Date.now()}`);

        await vi.waitFor(() => expect(harness.value.detectAll).toHaveBeenCalledOnce());
        // Above 1,024 results the completed state carries no per-page results,
        // only counts; the blank-page hint must still see the blank pages.
        const completed = detectionState('detect-1', 'completed');
        completed.resultCount = completed.results.length;
        completed.results = [];
        completed.blankPageCount = 2;
        harness.emitDetection(completed);

        await vi.waitFor(() => expect(mounted.session.detection.blankPageCount.value).toBe(2));
        mounted.unmount();
    });

    it('pins completed detection plans for every page into the final run', async () => {
        const harness = capabilityHarness();
        capability.value = harness.value;
        const mounted = mountSession(`detection-page-plans-${Date.now()}`);

        await vi.waitFor(() => expect(harness.value.detectAll).toHaveBeenCalledOnce());
        const completed = detectionState('detect-1', 'completed');
        completed.results = completed.results.map((result) => ({
            ...result,
            recommendedOutputMode: 'grayscale',
            pagePlanEvidence: {
                pageNumber: result.pageNumber,
                rotationDegrees: 0,
                layoutClassification: result.classification,
                outputs: {},
            },
        }));
        harness.emitDetection(completed);
        await vi.waitFor(() => expect(mounted.session.detection.pending.value).toBe(false));
        vi.mocked(harness.value.start).mockResolvedValue({
            started: true,
            jobId: requireJobId('cleanup-with-detection-plans'),
            outputPdfPath: '/managed/cleanup-with-detection-plans.pdf',
        });
        vi.mocked(harness.value.subscribeJob).mockResolvedValue({
            jobId: requireJobId('cleanup-with-detection-plans'),
            status: 'canceled',
            progress: {
                stage: 'queued',
                completedUnits: 0,
                totalUnits: 3,
                percent: 0,
                completedPageNumbers: [],
            },
            updatedAtMs: requireEpochMs(Date.now() + 1),
        });

        await mounted.session.run.run();

        expect(harness.value.start).toHaveBeenCalledWith(
            expect.objectContaining({
                pagePlanEvidenceByPage: {
                    '1': expect.objectContaining({ pageNumber: 1 }),
                    '2': expect.objectContaining({ pageNumber: 2 }),
                    '3': expect.objectContaining({ pageNumber: 3 }),
                },
            }),
        );
        mounted.unmount();
    });

    it('keeps detection running across tab switches while canceling only live preview rendering', async () => {
        const harness = capabilityHarness();
        const active = ref(true);
        const sourceSha256 = 'b'.repeat(64);
        capability.value = harness.value;
        const mounted = mountSession(`hidden-tab-${Date.now()}`, {
            active: () => active.value,
            documentRevision: () => 'stable-revision',
            sourceSha256: () => sourceSha256,
        });

        await vi.waitFor(() => expect(harness.value.detectAll).toHaveBeenCalledOnce());
        const ownerId = mounted.session.run.ownerId;
        expect(scanCleanupRun.workspaceOwnerIds.has(ownerId)).toBe(true);

        active.value = false;
        await nextTick();

        expect(scanCleanupRun.workspaceOwnerIds.has(ownerId)).toBe(false);
        expect(harness.value.cancelDetection).not.toHaveBeenCalled();
        expect(harness.value.cancelPreview).toHaveBeenCalledWith(
            expect.objectContaining({
                documentRevision: 'stable-revision',
                invalidateRawCache: false,
                ownerId,
                sourcePdfPath: expect.stringContaining('hidden-tab'),
            }),
        );

        // Detection completes in the background while the tab is hidden.
        harness.emitDetection(detectionState('detect-1', 'completed'));
        await nextTick();
        expect(mounted.session.detection.terminalStatus.value).toBe('completed');

        // Returning to the tab reuses the completed background detection without restarting it.
        active.value = true;
        await nextTick();
        await Promise.resolve();

        expect(mounted.session.run.ownerId).toBe(ownerId);
        expect(scanCleanupRun.workspaceOwnerIds.has(ownerId)).toBe(true);
        expect(harness.value.detectAll).toHaveBeenCalledOnce();
        mounted.unmount();
    });

    it('starts detection in the background once engaged if settings finish loading after switching tabs', async () => {
        const desktopSpy = vi.spyOn(platform, 'isDesktopPlatformActive').mockReturnValue(true);
        onTestFinished(() => desktopSpy.mockRestore());
        const harness = capabilityHarness();
        const active = ref(true);
        const identityState = ref<'unavailable' | 'pending' | 'ready' | 'failed'>('pending');
        const sourceSha256 = ref<string | null>(null);
        const stored = createDefaultScanCleanupSettingsFile();
        capability.value = {
            ...harness.value,
            getSettings: vi.fn(async () => stored),
            updateSettings: vi.fn(async () => stored),
        };
        const mounted = mountSession(`hidden-engaged-settings-${Date.now()}`, {
            active: () => active.value,
            documentRevision: () => 'stable-revision',
            sourceSha256: () => sourceSha256.value,
            sourceIdentity: {
                state: identityState,
                retry: vi.fn(),
            },
        });

        // Switch away before the desktop SHA-256 hash finishes and settings become ready.
        active.value = false;
        await nextTick();
        expect(harness.value.detectAll).not.toHaveBeenCalled();

        sourceSha256.value = 'c'.repeat(64);
        identityState.value = 'ready';
        await vi.waitFor(() => expect(harness.value.detectAll).toHaveBeenCalledOnce());
        mounted.unmount();
    });

    it('allows detection on another document while a different document runs scan cleanup in the background', async () => {
        const harness = capabilityHarness();
        capability.value = harness.value;
        Object.assign(scanCleanupRun, {
            activeJobId: requireJobId('doc-a-run'),
            inFlight: true,
            ownerId: 'doc-a-owner',
            ownerDocumentRef: requireDocumentRef('/docs/doc-a.pdf'),
            ownerDocumentRevision: 'doc-a-rev',
            pendingDocumentRef: null,
            jobState: {
                jobId: requireJobId('doc-a-run'),
                status: 'running',
                progress: {
                    stage: 'rendering',
                    completedUnits: 1,
                    totalUnits: 5,
                    percent: 20,
                },
                updatedAtMs: requireEpochMs(1_000),
            },
        });
        const mounted = mountSession(`doc-b-detect-${Date.now()}`);
        onTestFinished(() => mounted.unmount());

        await vi.waitFor(() => expect(harness.value.detectAll).toHaveBeenCalledOnce());
    });

    it('reopens with stored overrides, no cached recommendations, and repopulates from fresh detection', async () => {
        const harness = capabilityHarness();
        capability.value = harness.value;
        const documentKey = `reopen-overrides-${Date.now()}`;
        const first = mountSession(documentKey);
        await expect.poll(() => first.session.settings.documentSettingsReady.value).toBe(true);

        first.session.settings.editDocumentSettings(['2'], () => {
            first.session.settings.values.pageOverrides['2'] = {
                rotationDegrees: 0,
                layoutOverride: 'auto',
                excluded: false,
                manualSplit: null,
                outputModeOverride: 'color',
            };
        });
        await vi.waitFor(() =>
            expect(
                JSON.parse(localStorage.getItem('evb.scanCleanup.documentOverrides.v1') ?? '{}')[documentKey]?.overrides?.['2']
                    ?.outputModeOverride,
            ).toBe('color'),
        );
        await vi.waitFor(() => expect(harness.value.detectAll).toHaveBeenCalledOnce());
        const firstCompleted = detectionState('detect-1', 'completed');
        firstCompleted.results[0] = {
            ...firstCompleted.results[0]!,
            recommendedOutputMode: 'bw',
            recommendedOutputModeConfidence: 0.92,
            recommendedOutputModeReason: 'bimodal-text',
        };
        harness.emitDetection(firstCompleted);
        await vi.waitFor(() => expect(first.session.detection.recommendedOutputModeByPage.value.get(1)).toBe('bw'));
        first.unmount();

        const reopened = mountSession(documentKey);
        await expect.poll(() => reopened.session.settings.documentSettingsReady.value).toBe(true);
        expect(reopened.session.settings.values.pageOverrides['2']?.outputModeOverride).toBe('color');
        expect(reopened.session.detection.recommendedOutputModeByPage.value.size).toBe(0);
        expect(reopened.session.detection.recommendedOutputModeConfidenceByPage.value.size).toBe(0);
        expect(reopened.session.detection.recommendedOutputModeReasonByPage.value.size).toBe(0);
        await vi.waitFor(() => expect(harness.value.detectAll).toHaveBeenCalledTimes(2));

        const refreshed = detectionState('detect-2', 'completed');
        refreshed.results[0] = {
            ...refreshed.results[0]!,
            recommendedOutputMode: 'mixed',
            recommendedOutputModeConfidence: 0.95,
            recommendedOutputModeReason: 'text-with-pictures',
        };
        harness.emitDetection(refreshed);
        await vi.waitFor(() => expect(reopened.session.detection.recommendedOutputModeByPage.value.get(1)).toBe('mixed'));
        expect(reopened.session.detection.recommendedOutputModeConfidenceByPage.value.get(1)).toBe(0.95);
        expect(reopened.session.detection.recommendedOutputModeReasonByPage.value.get(1)).toBe('text-with-pictures');
        expect(reopened.session.settings.values.pageOverrides['2']?.outputModeOverride).toBe('color');
        reopened.unmount();
    });

    it('clears only the page recommendation whose picture or fill zones changed', async () => {
        const harness = capabilityHarness();
        capability.value = harness.value;
        const mounted = mountSession(`zone-recommendation-${Date.now()}`);

        await vi.waitFor(() => expect(harness.value.detectAll).toHaveBeenCalledOnce());
        const completed = detectionState('detect-1', 'completed');
        completed.results[0] = {
            ...completed.results[0]!,
            recommendedOutputMode: 'mixed',
            recommendedOutputModeConfidence: 0.91,
        };
        completed.results[1] = {
            ...completed.results[1]!,
            recommendedOutputMode: 'bw',
            recommendedOutputModeConfidence: 0.87,
        };
        harness.emitDetection(completed);
        await vi.waitFor(() => expect(mounted.session.detection.recommendedOutputModeByPage.value.size).toBe(2));

        mounted.session.settings.values.pageOverrides['1'] = {
            rotationDegrees: 0,
            layoutOverride: 'auto',
            excluded: false,
            manualSplit: null,
            manualZones: {
                picture: [],
                fill: [
                    {
                        rotationDegrees: 0,
                        points: [
                            {
                                xNormalized: 0.1,
                                yNormalized: 0.1,
                            },
                            {
                                xNormalized: 0.2,
                                yNormalized: 0.1,
                            },
                            {
                                xNormalized: 0.2,
                                yNormalized: 0.2,
                            },
                        ],
                    },
                ],
            },
        };
        await nextTick();

        expect(mounted.session.detection.recommendedOutputModeByPage.value.has(1)).toBe(false);
        expect(mounted.session.detection.recommendedOutputModeConfidenceByPage.value.has(1)).toBe(false);
        expect(mounted.session.detection.recommendedOutputModeByPage.value.get(2)).toBe('bw');
        expect(mounted.session.detection.recommendedOutputModeConfidenceByPage.value.get(2)).toBe(0.87);
        await vi.waitFor(() => expect(harness.value.detectAll).toHaveBeenCalledTimes(2));
        mounted.unmount();
    });

    it('reschedules completed recommendations only when detection evidence changes', async () => {
        const harness = capabilityHarness();
        capability.value = harness.value;
        const mounted = mountSession(`evidence-invalidation-${Date.now()}`);

        await vi.waitFor(() => expect(harness.value.detectAll).toHaveBeenCalledOnce());
        harness.emitDetection(detectionState('detect-1', 'completed'));
        await vi.waitFor(() => expect(mounted.session.detection.terminalStatus.value).toBe('completed'));

        mounted.session.settings.values.normalizeIllumination = false;
        await vi.waitFor(() => expect(harness.value.detectAll).toHaveBeenCalledTimes(2));
        harness.emitDetection(detectionState('detect-2', 'completed'));
        await vi.waitFor(() => expect(mounted.session.detection.terminalStatus.value).toBe('completed'));

        // With normalization already disabled, preserve-quality used to collide
        // with the same derived signature and incorrectly retain the map.
        mounted.session.settings.values.preserveOriginalQuality = true;
        await vi.waitFor(() => expect(harness.value.detectAll).toHaveBeenCalledTimes(3));
        harness.emitDetection(detectionState('detect-3', 'completed'));
        await vi.waitFor(() => expect(mounted.session.detection.terminalStatus.value).toBe('completed'));

        mounted.session.settings.values.pageOverrides['1'] = {
            rotationDegrees: 90,
            layoutOverride: 'auto',
            excluded: false,
            manualSplit: null,
        };
        await vi.waitFor(() => expect(harness.value.detectAll).toHaveBeenCalledTimes(4));
        harness.emitDetection(detectionState('detect-4', 'completed'));
        await vi.waitFor(() => expect(mounted.session.detection.terminalStatus.value).toBe('completed'));

        mounted.session.settings.values.pageOverrides['1'] = {
            ...mounted.session.settings.values.pageOverrides['1']!,
            excluded: true,
        };
        await nextTick();
        await Promise.resolve();
        expect(harness.value.detectAll).toHaveBeenCalledTimes(4);
        expect(mounted.session.detection.authoritativeLayoutByPage.value.get(1)).toBe('single-uncut-page');

        mounted.session.settings.values.pageOverrides['1'] = {
            ...mounted.session.settings.values.pageOverrides['1']!,
            excluded: false,
            manualContentBoxes: {
                right: {
                    xNormalized: 0.55,
                    yNormalized: 0.1,
                    widthNormalized: 0.35,
                    heightNormalized: 0.8,
                    rotationDegrees: 90,
                },
            },
        };
        await nextTick();
        await Promise.resolve();
        expect(harness.value.detectAll).toHaveBeenCalledTimes(4);
        expect(mounted.session.detection.authoritativeLayoutByPage.value.get(1)).toBe('single-uncut-page');
        mounted.unmount();
    });

    it('keeps a right-half manual crop through preview refresh and later detection results', async () => {
        const harness = capabilityHarness();
        vi.mocked(harness.value.preview).mockImplementation(async (request) => previewResult(request.pageNumber, 'two-page-spread'));
        capability.value = harness.value;
        const mounted = mountSession(`manual-crop-detection-${Date.now()}`);
        const automaticRight = (xNormalized: number): IScanCleanupPagePlanEvidence => ({
            pageNumber: requirePageNumber(1),
            rotationDegrees: 0,
            layoutClassification: 'two-page-spread',
            automaticSplit: {
                xNormalized: 0.5,
                rotationDegrees: 0,
            },
            outputs: {
                right: {
                    contentBox: {
                        xNormalized,
                        yNormalized: 0.05,
                        widthNormalized: 0.4,
                        heightNormalized: 0.9,
                        rotationDegrees: 0,
                    },
                },
            },
        });
        const completedSpread = (jobId: string, xNormalized: number): TScanCleanupDetectionJobState => {
            const state = detectionState(jobId, 'completed');
            state.results[0] = {
                ...state.results[0]!,
                classification: 'two-page-spread',
                cutterXPx: 500,
                tier1Verdict: 'two-page-spread',
                pagePlanEvidence: automaticRight(xNormalized),
            };
            return state;
        };
        const visiblePageOneRequests = () =>
            vi
                .mocked(harness.value.preview)
                .mock.calls.flatMap(([request]) => (request?.pageNumber === 1 && request.visible === true ? [request] : []));

        await vi.waitFor(() => expect(harness.value.detectAll).toHaveBeenCalledOnce());
        harness.emitDetection(completedSpread('detect-1', 0.52));
        await vi.waitFor(() => expect(mounted.session.detection.pending.value).toBe(false));
        await vi.waitFor(() => expect(visiblePageOneRequests().length).toBeGreaterThan(0));
        const previewRequestsBeforeManualCrop = visiblePageOneRequests().length;
        const retainedEvidence = mounted.session.detection.getPreviewPageEvidence(1)?.pagePlanEvidence;
        const manualRight = {
            xNormalized: 0.6,
            yNormalized: 0.12,
            widthNormalized: 0.3,
            heightNormalized: 0.75,
            rotationDegrees: 0 as const,
        };

        mounted.session.selection.updateCurrentManualContentBox('right', manualRight);

        await vi.waitFor(() => expect(visiblePageOneRequests().length).toBeGreaterThan(previewRequestsBeforeManualCrop));
        expect(harness.value.detectAll).toHaveBeenCalledOnce();
        expect(mounted.session.detection.pending.value).toBe(false);
        expect(mounted.session.detection.authoritativeLayoutByPage.value.get(1)).toBe('two-page-spread');
        expect(mounted.session.detection.getPreviewPageEvidence(1)?.pagePlanEvidence).toBe(retainedEvidence);
        expect(mounted.session.settings.values.pageOverrides['1']?.manualContentBoxes).toEqual({ right: manualRight });
        expect(visiblePageOneRequests().at(-1)?.options.pageOverrides['1']?.manualContentBoxes).toEqual({ right: manualRight });

        await mounted.session.detection.detectAllPages();
        expect(harness.value.detectAll).toHaveBeenCalledTimes(2);
        harness.emitDetection(completedSpread('detect-2', 0.54));

        await vi.waitFor(() => expect(mounted.session.detection.pending.value).toBe(false));
        expect(mounted.session.detection.getPreviewPageEvidence(1)?.pagePlanEvidence).toEqual(automaticRight(0.54));
        expect(mounted.session.settings.values.pageOverrides['1']?.manualContentBoxes).toEqual({ right: manualRight });
        await vi.waitFor(() =>
            expect(visiblePageOneRequests().at(-1)?.options.pageOverrides['1']?.manualContentBoxes).toEqual({ right: manualRight }),
        );
        mounted.unmount();
    });

    it('replaces a completed job when its evidence changed while detection was running', async () => {
        const harness = capabilityHarness();
        capability.value = harness.value;
        const mounted = mountSession(`mid-detection-evidence-${Date.now()}`);

        await vi.waitFor(() => expect(harness.value.detectAll).toHaveBeenCalledOnce());
        await expect.poll(() => mounted.session.settings.documentSettingsReady.value).toBe(true);
        mounted.session.settings.values.pageOverrides['1'] = {
            rotationDegrees: 90,
            layoutOverride: 'auto',
            excluded: false,
            manualSplit: null,
        };
        await nextTick();
        harness.emitDetection(detectionState('detect-1', 'completed'));
        // The job measured page 1 before its edit: that result is not taken
        // as page 1's plan, while the untouched pages keep theirs.
        expect(mounted.session.detection.getPreviewPageEvidence(1)?.pagePlanEvidence).toBeUndefined();
        expect(mounted.session.detection.getPreviewPageEvidence(2)?.pagePlanEvidence).toBeDefined();

        await vi.waitFor(() => expect(harness.value.detectAll).toHaveBeenCalledTimes(2));
        expect(scanCleanupDetectionSessionCache.size).toBe(0);
        mounted.unmount();
    });

    it('keeps the output estimate unchanged when a differing page preview arrives', async () => {
        const harness = capabilityHarness();
        const firstPreview = Promise.withResolvers<IScanCleanupPreviewResult>();
        vi.mocked(harness.value.preview).mockImplementation(async (request) =>
            request.pageNumber === 1 ? firstPreview.promise : previewResult(request.pageNumber, 'single-uncut-page'),
        );
        capability.value = harness.value;
        const mounted = mountSession(`estimate-${Date.now()}`);

        await vi.waitFor(() => expect(harness.value.detectAll).toHaveBeenCalledOnce());
        await vi.waitFor(() => expect(harness.value.preview).toHaveBeenCalled());
        harness.emitDetection({
            ...detectionState('detect-1', 'completed'),
            results: [
                {
                    pageNumber: requirePageNumber(1),
                    classification: 'two-page-spread',
                    confidence: 0.92,
                    cutterXPx: 0.5,
                    tier1Verdict: 'single-uncut-page',
                    reconciled: true,
                    clusterAgreement: 0.8,
                    documentPrior: {
                        dominantLayout: 'two-page-spread',
                        cutterRatioMedian: 0.5,
                        clusterDims: {
                            widthPx: 1,
                            heightPx: 1,
                        },
                        agreementStrength: 0.8,
                    },
                },
                ...detectionState('detect-1', 'completed').results.slice(1),
            ],
        });
        await vi.waitFor(() => expect(mounted.session.detection.outputEstimate.value).toBe('scanCleanup.estimateExact:4'));
        const estimateBeforePreview = mounted.session.detection.outputEstimate.value;

        firstPreview.resolve(previewResult(1, 'single-uncut-page'));
        await vi.waitFor(() => expect(mounted.session.preview.result.value?.pageNumber).toBe(1));

        expect(mounted.session.detection.outputEstimate.value).toBe(estimateBeforePreview);
        expect(mounted.session.preview.classificationDiffersByPage.value.get(1)).toBe(true);
        mounted.unmount();
    });

    it('keeps the page B preview cache key stable when only the page A override changes', () => {
        const before = scanCleanupOptions();
        const after = structuredClone(before);
        after.pageOverrides['1'] = {
            rotationDegrees: 0,
            layoutOverride: 'auto',
            excluded: false,
            manualSplit: null,
            manualContentBoxes: {
                full: {
                    xNormalized: 0.1,
                    yNormalized: 0.1,
                    widthNormalized: 0.8,
                    heightNormalized: 0.8,
                    rotationDegrees: 0,
                },
            },
        };

        const documentRef = requireDocumentRef('/document.pdf');
        expect(createScanCleanupPreviewCacheKey(1, after, documentRef)).not.toBe(createScanCleanupPreviewCacheKey(1, before, documentRef));
        expect(createScanCleanupPreviewCacheKey(2, after, documentRef)).toBe(createScanCleanupPreviewCacheKey(2, before, documentRef));
    });

    it('redraws the shown page when another page leaves the matched canvas', async () => {
        // Matched page size measures one rectangle over the whole document, so
        // excluding page 3 can change the sheet page 1 is presented on. The
        // page the user is looking at has to be re-rendered against it rather
        // than served from a cache measured against the document as it was.
        const harness = capabilityHarness();
        vi.mocked(harness.value.preview).mockImplementation(async (request) => previewResult(request.pageNumber, 'single-uncut-page'));
        capability.value = harness.value;
        const mounted = mountSession(`canvas-rekey-${Date.now()}`);

        await vi.waitFor(() => expect(mounted.session.preview.result.value?.pageNumber).toBe(1));
        const pageOnePreviewCalls = () =>
            vi.mocked(harness.value.preview).mock.calls.filter(([request]) => request?.pageNumber === 1).length;
        const callsBeforeExclusion = pageOnePreviewCalls();
        const shownBeforeExclusion = mounted.session.preview.result.value;
        const presentationBeforeExclusion = mounted.session.preview.resultPresentationKey.value;

        mounted.session.selection.updatePageOverride(3, {
            rotationDegrees: 0,
            layoutOverride: 'auto',
            excluded: true,
            manualSplit: null,
        });

        await vi.waitFor(() => expect(pageOnePreviewCalls()).toBeGreaterThan(callsBeforeExclusion));
        await vi.waitFor(() => expect(mounted.session.preview.result.value).not.toBe(shownBeforeExclusion));
        // The pane keeps a settled frame against later frames of the same
        // presentation, so the redrawn page must arrive as a new one.
        expect(mounted.session.preview.resultPresentationKey.value).not.toBe(presentationBeforeExclusion);
        mounted.unmount();
    });
    describe('matched-size review', () => {
        it('accepts a completed detection review only for its owner, revision and settled settings', async () => {
            const harness = capabilityHarness();
            capability.value = harness.value;
            const documentKey = `size-review-identity-${Date.now()}`;
            const mounted = mountSession(documentKey);
            onTestFinished(() => mounted.unmount());
            await vi.waitFor(() => expect(harness.value.detectAll).toHaveBeenCalledOnce());
            const sizeReviewByPage = () => mounted.session.review.sizeReviewByPage.value;

            for (const stale of [
                { ownerId: 'another-owner' },
                { documentRevision: 'older-revision' },
                { matchedSizeSignature: 'other-settings' },
                { settled: false },
            ]) {
                const state = detectionState('detect-1', 'completed');
                state.matchedSizeReview = matchedSizeReviewFor(mounted, documentKey, [wideDriver(3)], stale);
                harness.emitDetection(state);
                await nextTick();
                expect(sizeReviewByPage().size).toBe(0);
            }

            const state = detectionState('detect-1', 'completed');
            state.matchedSizeReview = matchedSizeReviewFor(mounted, documentKey, [wideDriver(3)]);
            harness.emitDetection(state);
            await vi.waitFor(() => expect(sizeReviewByPage().get(3)?.role).toBe('sets-size'));
        });

        it('hides size findings while matching is off or the page is excluded, and brings them back on undo', async () => {
            const harness = capabilityHarness();
            capability.value = harness.value;
            const documentKey = `size-review-toggle-${Date.now()}`;
            const mounted = mountSession(documentKey);
            onTestFinished(() => mounted.unmount());
            await vi.waitFor(() => expect(harness.value.detectAll).toHaveBeenCalledOnce());
            const state = detectionState('detect-1', 'completed');
            state.matchedSizeReview = matchedSizeReviewFor(mounted, documentKey, [wideDriver(3)]);
            harness.emitDetection(state);
            const sizeReviewByPage = () => mounted.session.review.sizeReviewByPage.value;
            await vi.waitFor(() => expect(sizeReviewByPage().has(3)).toBe(true));

            mounted.session.settings.values.matchPageSize = false;
            await nextTick();
            expect(sizeReviewByPage().size).toBe(0);
            mounted.session.settings.values.matchPageSize = true;
            await nextTick();
            expect(sizeReviewByPage().has(3)).toBe(true);

            mounted.session.selection.updatePagesExcluded([3], true);
            await nextTick();
            expect(sizeReviewByPage().size).toBe(0);
            mounted.session.selection.updatePagesExcluded([3], false);
            await nextTick();
            expect(sizeReviewByPage().has(3)).toBe(true);
        });

        it("accepts the current base preview's settled review, and a settled empty review clears the drivers", async () => {
            const harness = capabilityHarness();
            capability.value = harness.value;
            const documentKey = `size-review-preview-${Date.now()}`;
            let previewReview: IScanCleanupMatchedSizeReview | undefined;
            vi.mocked(harness.value.preview).mockImplementation(async (request) => ({
                ...previewResult(request.pageNumber, 'single-uncut-page'),
                ...(previewReview === undefined ? {} : { matchedSizeReview: previewReview }),
            }));
            const mounted = mountSession(documentKey);
            onTestFinished(() => mounted.unmount());
            await vi.waitFor(() => expect(harness.value.detectAll).toHaveBeenCalledOnce());
            const state = detectionState('detect-1', 'completed');
            state.matchedSizeReview = matchedSizeReviewFor(mounted, documentKey, [wideDriver(3)]);
            harness.emitDetection(state);
            const sizeReviewByPage = () => mounted.session.review.sizeReviewByPage.value;
            await vi.waitFor(() => expect(sizeReviewByPage().has(3)).toBe(true));

            // A provisional replan never replaces the settled explanation.
            previewReview = matchedSizeReviewFor(mounted, documentKey, [], { settled: false });
            mounted.session.preview.schedule(true);
            await vi.waitFor(() => expect(mounted.session.preview.result.value?.matchedSizeReview?.settled).toBe(false));
            expect(sizeReviewByPage().has(3)).toBe(true);

            previewReview = matchedSizeReviewFor(mounted, documentKey, []);
            mounted.session.preview.cancel();
            mounted.session.settings.values.thickness = 1;
            await vi.waitFor(() => expect(mounted.session.preview.result.value?.matchedSizeReview?.settled).toBe(true));
            expect(sizeReviewByPage().size).toBe(0);
        });

        it('keeps an acknowledged size until its measured effect changes', async () => {
            const harness = capabilityHarness();
            capability.value = harness.value;
            const documentKey = `size-review-ack-${Date.now()}`;
            const mounted = mountSession(documentKey);
            onTestFinished(() => mounted.unmount());
            await vi.waitFor(() => expect(harness.value.detectAll).toHaveBeenCalledOnce());
            const emit = (widthPoints: number) => {
                const state = detectionState('detect-1', 'completed');
                state.matchedSizeReview = matchedSizeReviewFor(mounted, documentKey, [wideDriver(2, 600), wideDriver(3, widthPoints)]);
                harness.emitDetection(state);
            };
            emit(890);
            const sizeReviewByPage = () => mounted.session.review.sizeReviewByPage.value;
            await vi.waitFor(() => expect([...sizeReviewByPage().keys()]).toEqual([2, 3]));

            mounted.session.review.acknowledgeSizeOutlier(3);
            await nextTick();
            expect([...sizeReviewByPage().keys()]).toEqual([2]);

            emit(910);
            await vi.waitFor(() => expect([...sizeReviewByPage().keys()]).toEqual([2, 3]));

            mounted.session.review.acknowledgeSizeOutlier(3);
            await nextTick();
            expect([...sizeReviewByPage().keys()]).toEqual([2]);
            mounted.session.settings.values.matchPageSize = false;
            await nextTick();
            mounted.session.settings.values.matchPageSize = true;
            await nextTick();
            expect([...sizeReviewByPage().keys()]).toEqual([2, 3]);
        });
    });

    it('keeps the full layout evidence of a turned page through replacement detection and undo', async () => {
        const harness = capabilityHarness();
        capability.value = harness.value;
        const mounted = mountSession(`rotated-layout-evidence-${Date.now()}`);
        onTestFinished(() => mounted.unmount());
        await vi.waitFor(() => expect(harness.value.detectAll).toHaveBeenCalledOnce());
        const cohortConflict = {
            expectedClassification: 'spread' as const,
            supportCount: 2,
            consideredCount: 3,
            reason: 'no-safe-cutter' as const,
        };
        const withLayoutQuestion = (state: TScanCleanupDetectionJobState, textAxis: { sideways: boolean; confidence: number }) => {
            state.results[0] = {
                ...state.results[0]!,
                confidence: 0.95,
                textAxis,
                layoutDecisionBasis: 'abstention-fallback',
                cohortConflict,
                suggestedKeepHalf: { side: 'left', cutterRatio: 0.55 },
            };
            return state;
        };
        harness.emitDetection(withLayoutQuestion(detectionState('detect-1', 'completed'), { sideways: true, confidence: 0.98 }));
        await vi.waitFor(() =>
            expect(mounted.session.detection.reviewEvidenceByPage.value.get(1)).toMatchObject({
                classification: 'single-uncut-page',
                decisionBasis: 'abstention-fallback',
                cohortConflict,
                suggestedKeepHalf: { side: 'left', cutterRatio: 0.55 },
                textAxis: { sideways: true },
            }),
        );

        mounted.session.selection.updatePageOverride(1, createScanCleanupPageOverride({ rotationDegrees: 90 }));
        await vi.waitFor(() => expect(harness.value.detectAll).toHaveBeenCalledTimes(2));
        // The half and its cut were measured unturned: replacement detection
        // must not offer them for the turned page.
        expect(mounted.session.detection.reviewEvidenceByPage.value.get(1)).toMatchObject({ cohortConflict });
        expect(mounted.session.detection.reviewEvidenceByPage.value.get(1)?.suggestedKeepHalf).toBeUndefined();
        expect(mounted.session.detection.layoutReviewByPage.value.has(1)).toBe(false);
        harness.emitDetection(withLayoutQuestion(detectionState('detect-2', 'completed'), { sideways: false, confidence: 0.99 }));
        await vi.waitFor(() => expect(mounted.session.detection.pending.value).toBe(false));
        // The turned page keeps every layout fact it was measured with, and
        // the unturned text axis for an undo.
        expect(mounted.session.detection.reviewEvidenceByPage.value.get(1)).toMatchObject({
            classification: 'single-uncut-page',
            decisionBasis: 'abstention-fallback',
            cohortConflict,
            suggestedKeepHalf: { side: 'left', cutterRatio: 0.55 },
            textAxis: { sideways: true },
        });
        expect(mounted.session.detection.layoutReviewByPage.value.get(1)).toEqual({
            decisionBasis: 'abstention-fallback',
            cohortConflict,
            suggestedKeepHalf: { side: 'left', cutterRatio: 0.55 },
        });

        mounted.session.selection.updatePageOverride(1, createScanCleanupPageOverride({ rotationDegrees: 0 }));
        await nextTick();
        expect(mounted.session.detection.reviewEvidenceByPage.value.get(1)).toMatchObject({
            decisionBasis: 'abstention-fallback',
            cohortConflict,
            textAxis: { sideways: true },
        });
        expect(mounted.session.detection.reviewEvidenceByPage.value.get(1)?.suggestedKeepHalf).toBeUndefined();
    });

    it('caches and restores completed store-backed >1024-page detection on remount for the same owner', async () => {
        const harness = capabilityHarness();
        capability.value = harness.value;
        const totalPages = 1_025;
        const documentKey = `large-doc-cache-${Date.now()}`;
        const ownerId = `owner-${documentKey}`;
        const sourcePath = requireDocumentRef(`/docs/${documentKey}.pdf`);

        const first = mountSession(documentKey, {
            ownerId: () => ownerId,
            sourcePath: () => sourcePath,
            totalPages: () => totalPages,
        });
        await vi.waitFor(() => expect(harness.value.detectAll).toHaveBeenCalledOnce());

        const completed: TScanCleanupDetectionJobState = {
            jobId: requireJobId('detect-1'),
            status: 'completed',
            progress: {
                stage: 'detecting',
                completedUnits: totalPages,
                totalUnits: totalPages,
                percent: 100,
                completedPageNumbers: [],
                completedPageNumbersTruncated: true,
            },
            resultCount: totalPages,
            blankPageCount: 4,
            detectionResultStoreId: 'large-store-1',
            placementAnchorSummary: placementAnchorSummary(0.14),
            reviewEvidence: [
                {
                    pageNumber: requirePageNumber(2),
                    confidence: 0.25,
                    classification: 'single-uncut-page',
                    decisionBasis: 'abstention-fallback',
                },
            ],
            results: [],
            updatedAtMs: requireEpochMs(Date.now()),
        };
        harness.emitDetection(completed);
        await vi.waitFor(() => expect(first.session.detection.detectionResultStoreId.value).toBe('large-store-1'));
        expect(first.session.detection.blankPageCount.value).toBe(4);
        expect(first.session.detection.reviewEvidenceByPage.value.get(2)?.confidence).toBe(0.25);

        first.unmount();

        const second = mountSession(documentKey, {
            ownerId: () => ownerId,
            sourcePath: () => sourcePath,
            totalPages: () => totalPages,
        });
        onTestFinished(() => second.unmount());
        await vi.waitFor(() => expect(second.session.detection.terminalStatus.value).toBe('completed'));

        expect(harness.value.detectAll).toHaveBeenCalledOnce();
        expect(second.session.detection.detectionResultStoreId.value).toBe('large-store-1');
        expect(second.session.detection.placementAnchorSummary.value?.topEdgeNormalized).toBe(0.14);
        expect(second.session.detection.blankPageCount.value).toBe(4);
        expect(second.session.detection.reviewEvidenceByPage.value.get(2)).toMatchObject({
            confidence: 0.25,
            classification: 'single-uncut-page',
            decisionBasis: 'abstention-fallback',
        });
    });

    it('does not restore a store-backed >1024-page cache entry into a different owner even with matching SHA-256', async () => {
        const harness = capabilityHarness();
        capability.value = harness.value;
        const totalPages = 1_025;
        const sourceSha256 = 'd'.repeat(64);
        const documentKey = `large-doc-cross-owner-${Date.now()}`;
        const sourcePath = requireDocumentRef(`/docs/${documentKey}.pdf`);

        const first = mountSession(documentKey, {
            ownerId: () => `owner-a-${documentKey}`,
            sourcePath: () => sourcePath,
            sourceSha256: () => sourceSha256,
            totalPages: () => totalPages,
        });
        await vi.waitFor(() => expect(harness.value.detectAll).toHaveBeenCalledOnce());

        harness.emitDetection({
            jobId: requireJobId('detect-1'),
            status: 'completed',
            progress: {
                stage: 'detecting',
                completedUnits: totalPages,
                totalUnits: totalPages,
                percent: 100,
                completedPageNumbers: [],
                completedPageNumbersTruncated: true,
            },
            resultCount: totalPages,
            detectionResultStoreId: 'owner-a-store',
            reviewEvidence: [],
            results: [],
            updatedAtMs: requireEpochMs(Date.now()),
        });
        await vi.waitFor(() => expect(first.session.detection.detectionResultStoreId.value).toBe('owner-a-store'));
        first.unmount();

        const second = mountSession(documentKey, {
            ownerId: () => `owner-b-${documentKey}`,
            sourcePath: () => sourcePath,
            sourceSha256: () => sourceSha256,
            totalPages: () => totalPages,
        });
        onTestFinished(() => second.unmount());

        await vi.waitFor(() => expect(harness.value.detectAll).toHaveBeenCalledTimes(2));
        expect(second.session.detection.detectionResultStoreId.value).toBeNull();
        expect(scanCleanupDetectionSessionCache.size).toBe(1);
    });

    it('retires a cached store-backed entry once a manual re-detect starts and is canceled', async () => {
        const harness = capabilityHarness();
        capability.value = harness.value;
        const totalPages = 1_025;
        const documentKey = `large-doc-cancel-retire-${Date.now()}`;
        const ownerId = `owner-${documentKey}`;
        const sourcePath = requireDocumentRef(`/docs/${documentKey}.pdf`);

        const first = mountSession(documentKey, {
            ownerId: () => ownerId,
            sourcePath: () => sourcePath,
            totalPages: () => totalPages,
        });
        await vi.waitFor(() => expect(harness.value.detectAll).toHaveBeenCalledOnce());

        harness.emitDetection({
            jobId: requireJobId('detect-1'),
            status: 'completed',
            progress: {
                stage: 'detecting',
                completedUnits: totalPages,
                totalUnits: totalPages,
                percent: 100,
                completedPageNumbers: [],
                completedPageNumbersTruncated: true,
            },
            resultCount: totalPages,
            detectionResultStoreId: 'retired-store-1',
            reviewEvidence: [],
            results: [],
            updatedAtMs: requireEpochMs(Date.now()),
        });
        await vi.waitFor(() => expect(first.session.detection.detectionResultStoreId.value).toBe('retired-store-1'));

        await first.session.detection.detectAllPages(false);
        await vi.waitFor(() => expect(harness.value.detectAll).toHaveBeenCalledTimes(2));
        harness.emitDetection({
            jobId: requireJobId('detect-2'),
            status: 'canceled',
            progress: {
                stage: 'detecting',
                completedUnits: 10,
                totalUnits: totalPages,
                percent: 1,
                completedPageNumbers: [],
                completedPageNumbersTruncated: true,
            },
            results: [],
            updatedAtMs: requireEpochMs(Date.now()),
        });
        await vi.waitFor(() => expect(first.session.detection.terminalStatus.value).toBe('canceled'));
        first.unmount();

        const second = mountSession(documentKey, {
            ownerId: () => ownerId,
            sourcePath: () => sourcePath,
            totalPages: () => totalPages,
        });
        onTestFinished(() => second.unmount());

        // Remounting must not restore the retired store id from detect-1.
        await vi.waitFor(() => expect(harness.value.detectAll).toHaveBeenCalledTimes(3));
        expect(second.session.detection.detectionResultStoreId.value).toBeNull();
    });
});
