// @vitest-environment happy-dom

import type {Affine} from '@contracts/scan-cleanup/nativeWire.generated';
import type {IScanCleanupZoneSelection} from '@app/modules/scan-cleanup/geometry/zoneGeometry';
import type {TScanCleanupPageOverrides} from '@contracts/scan-cleanup/domain';
import {FULL_SCAN_CLEANUP_SUPPORT} from '@contracts/scan-cleanup/scanCleanupPlatformFeature';
import type * as TViMockOriginalModule from '@app/composables/useTypedI18n';
import type * as scanCleanupWorkspaceSessionModule from '@app/modules/scan-cleanup/composables/useScanCleanupWorkspaceSession';

import {afterEach, describe, expect, it, onTestFinished, vi} from 'vitest';
import {createApp, computed, defineComponent, h, nextTick, reactive, provide, ref, shallowRef, unref, type Ref, type PropType} from 'vue';
import type {IFailureToastAction} from '@app/composables/useFailureToast';
import type {IScanCleanupPreviewFailure} from '@app/modules/scan-cleanup/composables/useScanCleanupPreviewSession';
import EN_MESSAGES from '@i18n-app/messages/en';
import type {
    IScanCleanupCapability,
    TScanCleanupDetectionJobState,
    IScanCleanupManualZones,
    IScanCleanupNormalizedRect,
    IScanCleanupNormalizedSplit,
    IScanCleanupPreviewRequest,
    IScanCleanupRawPreviewResult,
    IScanCleanupPreviewResult,
    IScanCleanupPreviewPageMetadata,
    TScanCleanupOutputHalf,
    TScanCleanupPageAlignment,
    TScanCleanupProgress,
} from '@contracts/scan-cleanup/electronApiScanCleanup';
import {requireDocumentRef} from '@contracts/documentRef';
import {requireJobId} from '@contracts/shared';
import {requireEpochMs} from '@contracts/timestamps';
import type {TJobId} from '@contracts/shared';
import {requirePageNumber} from '@contracts/pageNumbers';
import {createScanCleanupPageOverride, getScanCleanupPageOverride} from '@contracts/scan-cleanup/scanCleanupPageOverrides';
import {useWorkspaceCommandLedger} from '@app/modules/workspace-shell/composables/useWorkspaceCommandLedger';
import {workspaceCommandSinkKey} from '@app/types/workspaceCommand';
import {useScanCleanupSelection} from '@app/modules/scan-cleanup/composables/useScanCleanupSelection';
import ScanCleanupPreviewPane from '@app/modules/scan-cleanup/components/preview/PreviewShell.vue';
import CleanedCanvas from '@app/modules/scan-cleanup/components/preview/CleanedCanvas.vue';
import ZoneEditorControls from '@app/modules/scan-cleanup/components/preview/ZoneEditorControls.vue';
import ZoneEditorOverlay from '@app/modules/scan-cleanup/components/preview/ZoneEditorOverlay.vue';
import ScanCleanupActivityMeter from '@app/modules/scan-cleanup/components/ScanCleanupActivityMeter.vue';
import ScanCleanupPageFindings from '@app/modules/scan-cleanup/components/settings/ScanCleanupPageFindings.vue';
import type {IScanCleanupPageFacts, IScanCleanupSizeReviewJump} from '@app/modules/scan-cleanup/runtime/describeScanCleanupPage';
import ScanCleanupToolbar from '@app/modules/scan-cleanup/components/ScanCleanupToolbar.vue';
import ScanCleanupWorkspace from '@app/modules/scan-cleanup/components/ScanCleanupWorkspace.vue';
import {resolveScanCleanupActivity} from '@app/modules/scan-cleanup/runtime/resolveScanCleanupActivity';
import {captureFailureForPresentation} from '@app/utils/failureReporter';
import ScanCleanupAutoValueRow from '@app/modules/scan-cleanup/components/settings/ScanCleanupAutoValueRow.vue';
import ScanCleanupSettingsPanel from '@app/modules/scan-cleanup/components/settings/ScanCleanupSettingsPanel.vue';
import ToolbarOverflowMenu from '@app/components/toolbar/ToolbarOverflowMenu.vue';
import {
    SCAN_CLEANUP_RUN_METER_SELECTOR,
    SCAN_CLEANUP_TOOLBAR_CANCEL_DETECTION_SELECTOR,
    SCAN_CLEANUP_TOOLBAR_COUNT_SELECTOR,
    SCAN_CLEANUP_TOOLBAR_PRIMARY_ACTION_SELECTOR,
} from '@contracts/scan-cleanup/toolbarSelectors';
import {useScanCleanupDocumentSettings} from '@app/modules/scan-cleanup/composables/useScanCleanupDocumentSettings';
import {
    flushScanCleanupDocumentPreferencesStore,
    resetScanCleanupPreferencesStore,
} from '@app/modules/scan-cleanup/runtime/scanCleanupPreferencesStore';
import type {IScanCleanupTabSessionState} from '@app/modules/workspace-shell/tabs/tabSessionStoreTypes';
import type {IDocumentPageSource} from '@app/modules/document-viewer/source/documentPageSource';

const workspaceSession = vi.hoisted(() => ({value: null as Record<string, unknown> | null}));
const realWorkspaceSession = vi.hoisted(() => ({
    create: null as typeof scanCleanupWorkspaceSessionModule.useScanCleanupWorkspaceSession | null,
    value: null as ReturnType<typeof scanCleanupWorkspaceSessionModule.useScanCleanupWorkspaceSession> | null,
}));
const realWorkspaceFindings = vi.hoisted(() => ({value: false}));
const realWorkspaceSizeFinding = vi.hoisted(() => ({value: false}));
const workspaceSessionOptions = vi.hoisted(() => ({
    value: null as Parameters<typeof scanCleanupWorkspaceSessionModule.useScanCleanupWorkspaceSession>[0] | null,
}));
const workspaceSessionInitial = vi.hoisted(() => ({
    value: null as {
        page: unknown;
        viewMode: unknown;
    } | null,
}));

vi.mock('@app/modules/scan-cleanup/composables/useScanCleanupWorkspaceSession', () => ({
    useScanCleanupWorkspaceSession: (options: Parameters<typeof scanCleanupWorkspaceSessionModule.useScanCleanupWorkspaceSession>[0]) => {
        if (realWorkspaceSession.create) {
            realWorkspaceSession.value = realWorkspaceSession.create(options);
            if (realWorkspaceFindings.value) {
                Object.assign(realWorkspaceSession.value.detection, {
                    confidenceByPage: computed(() => new Map([[1, 0.4]])),
                    textAxisByPage: computed(() => new Map([[1, {sideways: true, confidence: 0.98}]])),
                    reviewEvidenceByPage: computed(() => new Map()),
                });
            }
            // Page 1 kept whole against a spread cohort while its crop sets
            // the matched width: one layout finding with its size cause.
            if (realWorkspaceSizeFinding.value) {
                Object.assign(realWorkspaceSession.value.detection, {
                    confidenceByPage: computed(() => new Map([[1, 0.97]])),
                    layoutReviewByPage: computed(
                        () =>
                            new Map([
                                [
                                    1,
                                    {
                                        decisionBasis: 'abstention-fallback' as const,
                                        cohortConflict: {
                                            expectedClassification: 'spread' as const,
                                            supportCount: 40,
                                            consideredCount: 42,
                                            reason: 'no-safe-cutter' as const,
                                        },
                                        // The right column starts at 43% of
                                        // the sheet, short of its middle.
                                        suggestedKeepHalf: {side: 'right' as const, cutterRatio: 0.42},
                                    },
                                ],
                            ]),
                    ),
                });
                realWorkspaceSession.value.review = {
                    ...realWorkspaceSession.value.review,
                    sizeReviewByPage: computed(
                        () =>
                            new Map([
                                [
                                    1,
                                    {
                                        pageNumber: requirePageNumber(1),
                                        half: 'whole' as const,
                                        axes: 'width' as const,
                                        role: 'sets-size' as const,
                                        widthPoints: 890,
                                        heightPoints: 686,
                                    },
                                ],
                            ]),
                    ),
                };
            }
            return realWorkspaceSession.value;
        }
        workspaceSessionOptions.value = options;
        workspaceSessionInitial.value = {
            page: options.initialPreviewPage?.(),
            viewMode: options.initialPreviewViewMode?.(),
        };
        const session = workspaceSession.value! as Record<string, unknown> & {
            selectedPages?: Ref<ReadonlySet<number>>;
            selectionLeader: Ref<number>;
            selectPage: (page: number) => void;
            settingsTab?: Ref<'document' | 'pages'>;
        };
        const settingsTab = session.settingsTab ?? ref<'document' | 'pages'>('document');
        return {
            settings: {
                alignmentItems: session.alignmentItems,
                documentSettingsLoadFailure: session.documentSettingsLoadFailure ?? ref(null),
                handleThicknessInput: session.handleThicknessInput,
                layoutItems: session.layoutItems,
                marginsLinked: session.documentMarginsLinked ?? ref(true),
                setMarginsLinked: session.setDocumentMarginsLinked ?? vi.fn(),
                outputItems: session.outputItems,
                readingOrderItems: session.readingOrderItems,
                resetPageOverrides: session.resetPageOverrides,
                updateMargin: session.updateDocumentMargin ?? vi.fn(),
                values: session.settings,
                editDocumentSettings: (_pages: Iterable<number | string>, change: () => void) => change(),
            },
            selection: {
                applyLeaderOverrides: session.applyLeaderOverrides,
                currentPageOverride: session.currentPageOverride,
                pageTabPageNumbers:
                    session.pageTabPageNumbers ??
                    computed(() => Array.from(unref(session.selectedPages) ?? [unref(session.selectionLeader)])),
                inspectPage:
                    session.inspectPage ??
                    ((page: number) => {
                        session.selectPage(page);
                        settingsTab.value = 'pages';
                    }),
                leader: session.selectionLeader,
                resetControlOverride: session.resetControlOverride ?? vi.fn(),
                resetPageTabOverrides: session.resetPageTabOverrides ?? vi.fn(),
                selectedPages: session.selectedPages,
                selectPage: session.selectPage,
                setMarginsLinked: session.setSelectionMarginsLinked ?? vi.fn(),
                setSettingsTab: session.setSettingsTab ?? vi.fn(),
                settingsTab,
                updateCurrentManualContentBox: session.updateCurrentManualContentBox,
                updateCurrentManualSplit: session.updateCurrentManualSplit,
                updateCurrentManualZones: session.updateCurrentManualZones ?? vi.fn(),
                updateCurrentPlacement: session.updateCurrentPlacement,
                updatePageOverride: session.updatePageOverride,
                updateScopeLayout: session.updateScopeLayout ?? vi.fn(),
                updateScopeMargins: session.updateScopeMargins ?? vi.fn(),
                updateScopeOverrides: session.updateScopeOverrides ?? vi.fn(),
                updateScopePlacement: session.updateScopePlacement ?? vi.fn(),
            },
            detection: {
                activePages: computed(() => unref(session.detectionActivePages) ?? new Set()),
                authoritativeLayoutByPage: computed(() => unref(session.authoritativeLayoutByPage)),
                blankPageCount: session.blankPageCount ?? computed(() => 0),
                canDetectAll: session.canDetectAll,
                cancel: session.cancelDetection,
                cancelRequested: session.detectionCancelRequested,
                confidenceByPage: computed(() => unref(session.detectedLayoutConfidenceByPage) ?? new Map()),
                detectAllPages: session.detectAllPages,
                detectionResultStoreId: session.detectionResultStoreId ?? ref(null),
                error: session.detectionError,
                outputEstimate: session.outputEstimate,
                pending: session.detectionPending,
                settledPages: computed(() => unref(session.detectionSettledPages) ?? new Set()),
                recommendedOutputModeByPage: computed(() => unref(session.recommendedOutputModeByPage) ?? new Map()),
                recommendedOutputModeConfidenceByPage: computed(() => unref(session.recommendedOutputModeConfidenceByPage) ?? new Map()),
                recommendedOutputModeReasonByPage: computed(() => unref(session.recommendedOutputModeReasonByPage) ?? new Map()),
                textAxisByPage: computed(() => unref(session.detectedTextAxisByPage) ?? new Map()),
                reviewEvidenceByPage: computed(() => new Map()),
                layoutReviewByPage: computed(() => unref(session.layoutReviewByPage) ?? new Map()),
            },
            review: {
                matchedSizeReview: computed(() => null),
                sizeReviewByPage: computed(() => unref(session.sizeReviewByPage) ?? new Map()),
                acknowledgeSizeOutlier: session.acknowledgeSizeOutlier ?? vi.fn(),
            },
            preview: {
                clearDetail: session.clearPreviewDetail,
                detailError: session.previewDetailError ?? ref(null),
                error: session.previewError,
                loading: session.previewLoading,
                navigate: session.navigatePreview,
                rawResult: session.previewRawResult ?? ref(null),
                result: session.previewResult,
                resultCurrent: session.previewResultCurrent ?? computed(() => true),
                resultPresentationKey: session.previewResultPresentationKey ?? computed(() => ''),
                metadataByPage: session.previewMetadataByPage ?? reactive(new Map()),
                retry: session.retryPreview,
                requestDetail: session.requestPreviewDetail,
                totalPages: session.previewTotalPages,
                viewMode: session.previewViewMode,
            },
            run: {
                activePages: session.runActivePages ?? computed(() => new Set()),
                cancel: session.cancel,
                cancelRequested: session.cancelRequested,
                canRun: session.canRun,
                canRunSelection: session.canRunSelection ?? ref(false),
                selectionRunDisabledReason: session.selectionRunDisabledReason ?? ref(''),
                selectionRunLabel: session.selectionRunLabel ?? ref('Clean up selection'),
                runSelection: session.runSelection ?? vi.fn(),
                inlineError: session.inlineError,
                isRunning: session.isRunning,
                ownerId: session.ownerId,
                processedPages: session.processedPages,
                progress: session.jobProgress,
                runLabel: session.runLabel ?? ref('Clean up'),
                runDisabledReason: session.runDisabledReason ?? ref(''),
                run: session.run,
                waitingForDetection: session.waitingForDetection ?? computed(() => false),
            },
            // The real activity model over the mocked jobs, so these tests see the
            // same meter a session would produce from the same job state.
            activity:
                session.activity ??
                computed(() => {
                    const detectionProgress = (
                        session.detectionProgress as {
                            value: {
                                completedUnits: number;
                                totalUnits: number;
                            };
                        }
                    ).value;
                    const running = (session.isRunning as {value: boolean}).value;
                    return resolveScanCleanupActivity({
                        detection: {
                            pending: (session.detectionPending as {value: boolean}).value,
                            progress: (session.detectionJobProgress as {value: TScanCleanupProgress | null} | undefined)?.value ?? null,
                            analyzedPages: detectionProgress.completedUnits,
                            totalPages: detectionProgress.totalUnits,
                            calibrating: false,
                        },
                        run: running
                            ? {
                                  waitingForDetection: (session.waitingForDetection as {value: boolean} | undefined)?.value ?? false,
                                  starting: false,
                                  progress: {
                                      stage: 'rendering',
                                      ...(session.jobProgress as {value: Partial<TScanCleanupProgress>}).value,
                                  } as TScanCleanupProgress,
                                  committing: (session.finishing as {value: boolean} | undefined)?.value ?? false,
                              }
                            : null,
                    });
                }),
            activityTimeline: session.activityTimeline ?? ref(null),
        };
    },
}));

const translations: Record<string, string> = {
    'scanCleanup.pages.title': 'Source pages',
    'scanCleanup.pages.classification.single': 'Single',
    'scanCleanup.pages.classification.spread': 'Spread',
    'scanCleanup.pages.classification.offcut': 'Offcut',
    'scanCleanup.pages.includeInOutput': 'Include in output',
    'scanCleanup.pages.excludedFromOutput': 'Excluded from output',
    'scanCleanup.pages.excludedBadge': 'Excluded',
    'scanCleanup.preview.comparison': 'Preview comparison',
    'scanCleanup.preview.comparisonHint': 'Compare original and cleaned (hold C)',
    'scanCleanup.preview.unavailable': "Preview isn't available. You can still run cleanup.",
    'scanCleanup.preview.detailUnavailable': "Sharper detail for this area couldn't be rendered.",
    'scanCleanup.preview.retry': 'Retry',
    'errors.runtime.copy': 'Copy details',
    'scanCleanup.preview.technicalDetails': 'Technical details',
    'scanCleanup.preview.loadingPage': 'Loading page {page}…',
    'scanCleanup.preview.loading': 'Building cleanup preview…',
    'scanCleanup.preview.cleanedAlt': 'Cleaned scan preview for page {page}, {half}',
    'scanCleanup.preview.originalAlt': 'Original scan preview for page {page}',
    'scanCleanup.preview.cleaningPage': 'Cleaning page {page}… showing the original scan',
    'scanCleanup.preview.cleaningAlt': 'Original scan of page {page}, shown while cleanup is still running',
    'scanCleanup.preview.outputHalf.left': 'left half',
    'scanCleanup.preview.outputHalf.right': 'right half',
    'scanCleanup.preview.outputHalf.full': 'full page',
    'scanCleanup.preview.preview': 'Preview',
    'scanCleanup.preview.zoomControls': 'Preview zoom',
    'scanCleanup.preview.zoomIn': 'Zoom in',
    'scanCleanup.preview.zoomOut': 'Zoom out',
    'scanCleanup.preview.zoomFit': 'Fit',
    'scanCleanup.preview.zoomValue': '{zoom}%',
    'scanCleanup.preview.toggleZoom': 'Zoom {zoom}, toggle fit and 100%',
    'scanCleanup.output.label': 'Output mode',
    'scanCleanup.output.pageLabel': 'Output mode for pages',
    'scanCleanup.output.auto': 'Auto',
    'scanCleanup.output.bw': 'Black and white',
    'scanCleanup.output.grayscale': 'Grayscale',
    'scanCleanup.output.color': 'Color',
    'scanCleanup.output.mixed': 'Text + pictures',
    'scanCleanup.output.preserveOriginalQuality': 'Preserve original quality (no rasterization)',
    'scanCleanup.output.losslessDisabledOptions': 'Raster cleanup options are unavailable in this mode.',
    'scanCleanup.pages.outputModeFollowDocument': 'Follow document setting',
    'scanCleanup.pages.outputModeFollowDocumentWithMode': 'Follow document · {mode}',
    'scanCleanup.pages.outputModeLosslessControlHint':
        'Per-page output mode is unavailable because preserving original quality forces color.',
    'scanCleanup.imageOnly': EN_MESSAGES.scanCleanup.imageOnly,
    'scanCleanup.rasterNotice': EN_MESSAGES.scanCleanup.rasterNotice,
    'scanCleanup.lossNotice': EN_MESSAGES.scanCleanup.lossNotice,
    'common.back': 'Back',
    'scanCleanup.workspaceTitle': 'Scan cleanup',
    'scanCleanup.button': 'Scan cleanup',
    'scanCleanup.description': 'Clean scanned pages.',
    'scanCleanup.settings.title': 'Settings',
    'scanCleanup.settings.scope.label': 'Settings scope',
    'scanCleanup.settings.scope.all': 'All pages',
    'scanCleanup.settings.scope.page': 'Page {page}',
    'scanCleanup.settings.scope.selected': '{count} selected',
    'scanCleanup.settings.scope.customized': '{count} customized',
    'scanCleanup.settings.scope.pageCustomized': 'This page has custom settings',
    'scanCleanup.settings.applyThisPageTo': "Copy this page's settings to…",
    'scanCleanup.settings.applyThisPageToHint': 'Choose “This page” above to copy its settings.',
    'scanCleanup.settings.layoutOverride': 'Page layout override',
    'scanCleanup.settings.rotation': 'Rotation',
    'scanCleanup.settings.rotationDegrees': '{value}°',
    'scanCleanup.settings.inOutput': 'Output inclusion',
    'scanCleanup.settings.mixed': '— Mixed',
    'scanCleanup.settings.override': 'Override',
    'scanCleanup.settings.resetToDocument': 'Reset to document',
    'scanCleanup.settings.overrideCount': '{count} pages override this',
    'scanCleanup.settings.manualSplit': 'Spread cutter',
    'scanCleanup.settings.contentBox': 'Content box',
    'scanCleanup.settings.reset': 'Reset',
    'scanCleanup.settings.automatic': 'Automatic',
    'scanCleanup.preview.page': 'Page {page} of {total}',
    'scanCleanup.settings.manualSkew': 'Deskew angle',
    'scanCleanup.settings.manualSkewRange': '{min}° to {max}°',
    'scanCleanup.advanced.title': EN_MESSAGES.scanCleanup.advanced.title,
    'scanCleanup.settingsBadges.items.thickness': EN_MESSAGES.scanCleanup.settingsBadges.items.thickness,
    ...flattenMessages('scanCleanup.advanced.bwThreshold', EN_MESSAGES.scanCleanup.advanced.bwThreshold),
    'scanCleanup.advanced.autoDewarpDepth': EN_MESSAGES.scanCleanup.advanced.autoDewarpDepth,

    'scanCleanup.settings.manual': 'Manual',
    'scanCleanup.settings.returnToAutomatic': 'Return to automatic',
    'scanCleanup.settings.selectionAlignment': 'Content placement for selected pages',
    'scanCleanup.settings.contentPlacement': 'Content placement',
    'scanCleanup.settings.contentPlacementFixedHint': 'Or pick a fixed position',
    'scanCleanup.settings.enableMatchPageSize': 'Enable match page size',
    'scanCleanup.settings.resetScope.all': 'Reset all overrides…',
    'scanCleanup.settings.resetScope.page': 'Reset this page…',
    'scanCleanup.settings.resetScope.selected': 'Reset selected pages…',
    'scanCleanup.settings.resetScope.confirm': 'Reset matching page overrides?',
    'scanCleanup.settings.resetScope.allBody': 'Clear all overrides',
    'scanCleanup.settings.resetScope.pageBody': 'Clear page {page}',
    'scanCleanup.settings.resetScope.selectedBody': 'Clear {count} selected pages',
    'scanCleanup.settings.applyScopes.allPages': 'All pages',
    'scanCleanup.settings.applyScopes.menuLabel': 'Copy to',
    'scanCleanup.settings.applyScopes.fromHere': 'From this page on',
    'scanCleanup.settings.applyScopes.selectedPages': 'Selected pages',
    'scanCleanup.settings.applyScopes.everyOther': 'Every other page',
    'scanCleanup.groups.pageSettings': 'Page settings',
    'scanCleanup.groups.documentSettings': 'Document settings',
    'scanCleanup.crop.blankDetected': '{count} pages look blank',
    'scanCleanup.layout.label': 'Page layout',
    'scanCleanup.margins.title': 'Margins',
    'scanCleanup.margins.left': 'Left (mm)',
    'scanCleanup.margins.top': 'Top (mm)',
    'scanCleanup.margins.right': 'Right (mm)',
    'scanCleanup.margins.bottom': 'Bottom (mm)',
    'scanCleanup.margins.unit': 'mm',
    'scanCleanup.margins.link': 'Link margins',
    'scanCleanup.margins.linkTooltip': 'Change all four margins together',
    'scanCleanup.margins.resetToDocument': 'Reset to document settings',
    'common.cancel': 'Cancel',
    'menu.file': 'File',
    'menu.edit': 'Edit',
    'menu.view': 'View',
    'toolbar.annotations': 'Tools',
    'toolbar.moreTools': 'More tools',
    'assistant.toggle': 'Assistant',
    'scanCleanup.cleanUp': 'Clean up',
    'scanCleanup.detectAll.action': 'Detect layout for all pages',
    'scanCleanup.detectAll.redetect': 'Re-detect',
    'scanCleanup.detectAll.cancelDetection': 'Stop detecting pages — pages already detected keep their results',
    'scanCleanup.detectAll.canceling': 'Canceling…',
    'scanCleanup.pages.resetAll': 'Reset overrides…',
    'scanCleanup.pages.resetConfirm': 'Reset all page overrides?',
    'scanCleanup.pages.resetConfirmBody': 'Clear overrides',
    'scanCleanup.pages.resetAction': 'Reset',
    'scanCleanup.cancel': 'Cancel cleanup',
    'scanCleanup.canceling': 'Canceling…',
    'scanCleanup.finishing': 'Finishing…',
    'scanCleanup.cancelFinishing': 'Cleanup is finishing and can no longer be canceled.',
    'scanCleanup.cancelRefused': 'Cleanup could not be canceled. Try again.',
    'scanCleanup.zones.toggle': 'Edit picture and fill zones',
    'scanCleanup.zones.useMixedOutput': 'Use mixed output',
    'scanCleanup.runCount': '{completed} of {total} pages',
    'scanCleanup.runStatus': '{phase} — {counter}',
    'common.close': 'Close',
    ...flattenMessages('scanCleanup.pages', EN_MESSAGES.scanCleanup.pages),
    ...flattenMessages('scanCleanup.activity', EN_MESSAGES.scanCleanup.activity),
    ...flattenMessages('scanCleanup.preview.sizeReview', EN_MESSAGES.scanCleanup.preview.sizeReview),
    'scanCleanup.preview.sizeReview.multiple': '{count} pages affect the matched page size.',
    'scanCleanup.preview.sizeReview.reviewPages': 'Review {count} pages',
};

function flattenMessages(prefix: string, messages: object): Record<string, string> {
    return Object.fromEntries(
        Object.entries(messages).flatMap(([key, value]) =>
            typeof value === 'string'
                ? [[`${prefix}.${key}`, value]]
                : Object.entries(flattenMessages(`${prefix}.${key}`, value as object)),
        ),
    );
}

const toastAdd = vi.fn();
const toastRemove = vi.fn();
vi.stubGlobal('useToast', () => ({
    add: toastAdd,
    remove: toastRemove,
}));

vi.mock('@app/composables/useTypedI18n', async (importOriginal) => ({
    ...(await importOriginal<typeof TViMockOriginalModule>()),
    useTypedI18n: () => ({
        t: (key: string, parameters?: Record<string, string | number>) =>
            Object.entries(parameters ?? {}).reduce(
                (value, [parameter, replacement]) => value.replace(`{${parameter}}`, String(replacement)),
                translations[key] ?? key,
            ),
    }),
}));

const ButtonStub = defineComponent({
    inheritAttrs: false,
    props: {
        disabled: Boolean,
        icon: {
            type: String,
            default: '',
        },
        label: {
            type: String,
            default: '',
        },
    },
    setup(props, {attrs, slots}) {
        return () =>
            h(
                'button',
                {
                    ...attrs,
                    disabled: props.disabled,
                    type: 'button',
                },
                [props.icon ? h('span', {'data-icon': props.icon}) : null, ...(slots.default?.() ?? []), props.label],
            );
    },
});
const SelectStub = defineComponent({
    inheritAttrs: false,
    props: {
        items: {
            type: Array,
            default: () => [],
        },
        modelValue: {
            type: [String, Number],
            default: '',
        },
    },
    emits: ['update:modelValue'],
    setup:
        (props, {attrs, emit}) =>
        () =>
            h(
                'select',
                {
                    ...attrs,
                    'data-ui-select': '',
                    value: props.modelValue,
                    onChange: (event: Event) => emit('update:modelValue', (event.target as HTMLSelectElement).value),
                },
                (
                    props.items as Array<{
                        label: string;
                        value: string | number;
                    }>
                ).map((item) => h('option', {value: item.value}, item.label)),
            ),
});
const InputStub = defineComponent({
    inheritAttrs: false,
    props: {
        modelValue: {
            type: [String, Number],
            default: '',
        },
    },
    emits: ['update:modelValue'],
    setup:
        (props, {attrs, emit}) =>
        () =>
            h('input', {
                ...attrs,
                value: props.modelValue,
                onInput: (event: Event) => emit('update:modelValue', (event.target as HTMLInputElement).value),
            }),
});
const InputNumberStub = defineComponent({
    inheritAttrs: false,
    props: {
        modelValue: {
            type: Number,
            default: undefined,
        },
    },
    emits: ['update:modelValue'],
    setup:
        (props, {attrs, emit}) =>
        () =>
            h('input', {
                ...attrs,
                value: props.modelValue ?? '',
                onInput: (event: Event) => {
                    const parsed = Number((event.target as HTMLInputElement).value);
                    emit('update:modelValue', Number.isFinite(parsed) ? parsed : undefined);
                },
            }),
});
const SlotStub = defineComponent({
    setup:
        (_props, {slots}) =>
        () =>
            h('span', slots.default?.()),
});
const TooltipStub = defineComponent({
    inheritAttrs: false,
    props: {
        disabled: Boolean,
        text: {
            type: String,
            default: '',
        },
    },
    setup:
        (props, {attrs, slots}) =>
        () =>
            h(
                'span',
                {
                    ...attrs,
                    'data-tooltip-disabled': String(props.disabled),
                    'data-tooltip-root': '',
                },
                slots.default?.(),
            ),
});
const BadgeStub = defineComponent({
    setup:
        (_props, {slots}) =>
        () =>
            h('span', {'data-ui-badge': ''}, slots.default?.()),
});
const IconStub = defineComponent({setup: () => () => h('span', {'data-ui-icon': ''})});
const SkeletonStub = defineComponent({setup: () => () => h('span', {'data-ui-skeleton': ''})});
const PopoverStub = defineComponent({
    setup:
        (_props, {slots}) =>
        () =>
            h('span', [slots.default?.(), slots.content?.()]),
});
const CheckboxStub = defineComponent({
    inheritAttrs: false,
    props: {
        disabled: Boolean,
        label: {
            type: String,
            default: '',
        },
        modelValue: Boolean,
    },
    emits: ['update:modelValue'],
    setup:
        (props, {attrs, emit}) =>
        () =>
            h('label', [
                h('input', {
                    ...attrs,
                    checked: props.modelValue,
                    disabled: props.disabled,
                    type: 'checkbox',
                    onChange: (event: Event) => emit('update:modelValue', (event.target as HTMLInputElement).checked),
                }),
                props.label,
            ]),
});
const DropdownMenuStub = defineComponent({
    props: {
        items: {
            type: Array,
            default: () => [],
        },
    },
    setup:
        (props, {slots}) =>
        () =>
            h('div', [
                slots.default?.(),
                // Like the real menu, it takes one list of entries or a list of groups.
                h(
                    'div',
                    {role: 'menu'},
                    (
                        props.items.flat() as Array<{
                            class?: string;
                            disabled?: boolean;
                            label: string;
                            onSelect?: () => void;
                            slot?: string;
                        }>
                    ).map((item) =>
                        item.onSelect
                            ? h(
                                  'button',
                                  {
                                      class: item.class,
                                      disabled: item.disabled,
                                      role: 'menuitem',
                                      type: 'button',
                                      onClick: item.onSelect,
                                  },
                                  [...(item.slot ? (slots[`${item.slot}-leading`]?.() ?? []) : []), item.label],
                              )
                            : h('span', item.label),
                    ),
                ),
            ]),
});
// Like `UCollapsible` with `unmount-on-hide` off: its trigger toggles `open`,
// and closed content stays mounted but hidden.
const CollapsibleStub = defineComponent({
    props: {open: Boolean},
    emits: ['update:open'],
    setup:
        (props, {emit, slots}) =>
        () =>
            h('div', [
                h('div', {onClick: () => emit('update:open', !props.open)}, slots.default?.({open: props.open})),
                h('div', {hidden: !props.open}, slots.content?.()),
            ]),
});
const TabsStub = defineComponent({
    props: {
        items: {
            type: Array,
            default: () => [],
        },
        modelValue: {
            type: String,
            default: '',
        },
    },
    emits: ['update:modelValue'],
    setup:
        (props, {emit}) =>
        () =>
            h(
                'div',
                {role: 'tablist'},
                (
                    props.items as Array<{
                        disabled?: boolean;
                        label: string;
                        title?: string;
                        value: string;
                    }>
                ).map((item) =>
                    h(
                        'button',
                        {
                            'aria-selected': item.value === props.modelValue,
                            disabled: item.disabled,
                            role: 'tab',
                            title: item.title,
                            type: 'button',
                            onClick: () => emit('update:modelValue', item.value),
                        },
                        item.label,
                    ),
                ),
            ),
});

const activeUnmounts = new Set<() => void>();

function rawPreviewResult(pageNumber: number): IScanCleanupRawPreviewResult {
    return {
        pageNumber: requirePageNumber(pageNumber),
        totalPages: 3,
        rawImageData: new Uint8Array([1]),
        rawWidthPx: 1000,
        rawHeightPx: 800,
    };
}

function spreadPreviewResult(pageNumber = 1): IScanCleanupPreviewResult {
    const output = (half: 'left' | 'right', x: number) => ({
        imageData: new Uint8Array([1]),
        metadata: {
            canvasScope: 'page' as const,
            half,
            layoutClassification: 'two-page-spread' as const,
            layoutConfidence: 0.82,
            sourceRegion: {
                xPx: x,
                yPx: 0,
                widthPx: 500,
                heightPx: 800,
            },
            contentBox: null,
            cropRect: {
                xPx: x,
                yPx: 0,
                widthPx: 500,
                heightPx: 800,
            },
            appliedMargins: {
                leftPx: 0,
                topPx: 0,
                rightPx: 0,
                bottomPx: 0,
            },
            outputWidthPx: 500,
            outputHeightPx: 800,
            canvasWidthPx: 500,
            canvasHeightPx: 800,
            canvasPolicy: 'strict-maximum' as const,
            canvasOverflow: false,
            matchedCanvasTargetWidthPx: null,
            matchedCanvasTargetHeightPx: null,
            matchedCanvasTargetWidthPoints: null,
            matchedCanvasTargetHeightPoints: null,
            matchedCanvasContentWidthPx: null,
            matchedCanvasContentHeightPx: null,
            matchedCanvasOpticalContentLeftPx: null,
            matchedCanvasOpticalContentRightPx: null,
            placementOffsetXPx: 0,
            placementOffsetYPx: 0,
            forwardTransform: {
                matrix: [
                    [1, 0, -x],
                    [0, 1, 0],
                    [0, 0, 1],
                ] as Affine['matrix'],
            },
            cutterXPx: 500,
            inputWidthPx: 1000,
            inputHeightPx: 800,
            rotationDegrees: 0 as const,
            resamplePasses: 1,
            rasterScaleLimited: false,
            warnings: [],
        },
    });
    return {
        pageNumber: requirePageNumber(pageNumber),
        totalPages: 3,
        rawImageData: new Uint8Array([1]),
        rawWidthPx: 1000,
        rawHeightPx: 800,
        pageMetadata: {
            canvasScope: 'page',
            layoutClassification: 'two-page-spread',
            layoutConfidence: 0.9,
            cutterXPx: 500,
            rotationDegrees: 0,
            excluded: false,
            blankOutputsSkipped: 0,
            tier1Verdict: 'two-page-spread',
            reconciled: false,
            clusterAgreement: 0,
        },
        outputs: [output('left', 0), output('right', 500)],
    };
}

function rotatedSinglePreviewResult(): IScanCleanupPreviewResult {
    const result = spreadPreviewResult();
    const output = result.outputs[0]!;
    output.metadata = {
        ...output.metadata,
        half: 'full',
        sourceRegion: {
            xPx: 0,
            yPx: 0,
            widthPx: 400,
            heightPx: 1000,
        },
        outputWidthPx: 400,
        outputHeightPx: 1000,
        canvasWidthPx: 400,
        canvasHeightPx: 1000,
        inputWidthPx: 1000,
        inputHeightPx: 800,
        rotationDegrees: 90,
        forwardTransform: {
            matrix: [
                [1, 0, 0],
                [0, 1, 0],
                [0, 0, 1],
            ],
        },
    };
    return {
        ...result,
        pageMetadata: {
            ...result.pageMetadata,
            layoutClassification: 'single-uncut-page',
            rotationDegrees: 90,
        },
        outputs: [output],
    };
}

function previewPageSource(widthPoints: number, heightPoints: number): IDocumentPageSource {
    return {
        kind: 'pdf',
        documentRef: requireDocumentRef('/preview.pdf'),
        pageCount: 1,
        getPageMetrics: vi.fn(async () => ({
            widthPoints,
            heightPoints,
            rotation: 0 as const,
        })),
        renderPage: vi.fn(async () => ({
            widthPx: widthPoints,
            heightPx: heightPoints,
            bytes: widthPoints * heightPoints * 4,
            surface: 'data:image/png;base64,',
            release: vi.fn(),
        })),
        dispose: vi.fn(),
    };
}

function mount(component: Parameters<typeof createApp>[0]) {
    const host = document.createElement('div');
    document.body.append(host);
    const app = createApp(component);
    app.component('AppTooltip', TooltipStub);
    app.component(
        'UAlert',
        defineComponent({
            props: {
                title: String,
                description: String,
                actions: {
                    type: Array as PropType<IFailureToastAction[]>,
                    default: () => [],
                },
            },
            setup: (props) => () =>
                h('div', [
                    props.title,
                    props.description,
                    ...props.actions.map((action) => h('button', {onClick: action.onClick}, action.label)),
                ]),
        }),
    );
    app.component('UBadge', BadgeStub);
    app.component('UButton', ButtonStub);
    app.component('UCheckbox', CheckboxStub);
    app.component('UCollapsible', CollapsibleStub);
    app.component('UDropdownMenu', DropdownMenuStub);
    app.component('UFormField', SlotStub);
    app.component('UIcon', IconStub);
    app.component('UInput', InputStub);
    app.component('UInputNumber', InputNumberStub);
    app.component('UPopover', PopoverStub);
    app.component('UProgress', SlotStub);
    app.component('USelect', SelectStub);
    app.component('USkeleton', SkeletonStub);
    app.component('USlider', SlotStub);
    app.component('UTabs', TabsStub);
    app.mount(host);
    const unmount = () => {
        app.unmount();
        host.remove();
        activeUnmounts.delete(unmount);
    };
    activeUnmounts.add(unmount);
    return {
        host,
        unmount,
    };
}

function domRect(left: number, top: number, width: number, height: number): DOMRect {
    return {
        left,
        right: left + width,
        top,
        bottom: top + height,
        width,
        height,
        x: left,
        y: top,
        toJSON: () => ({}),
    };
}

async function loadPendingCleanedFrame(host: HTMLElement) {
    for (const image of host.querySelectorAll('.preview-cleaned-pixel-preload')) {
        image.dispatchEvent(new Event('load'));
    }
    await nextTick();
}

function previewZoomWheel(init: WheelEventInit) {
    const event = new WheelEvent('wheel', init);
    Object.defineProperty(event, 'metaKey', {value: true});
    return event;
}

function mockPointerCapture(element: HTMLElement) {
    const captured = new Set<number>();
    element.setPointerCapture = vi.fn((pointerId) => captured.add(pointerId));
    element.hasPointerCapture = vi.fn((pointerId) => captured.has(pointerId));
    element.releasePointerCapture = vi.fn((pointerId) => captured.delete(pointerId));
    return {
        hasPointerCapture: element.hasPointerCapture,
        releasePointerCapture: element.releasePointerCapture,
        setPointerCapture: element.setPointerCapture,
    };
}

function mockPreviewGeometry(host: HTMLElement, canvasRects: DOMRect[]) {
    vi.spyOn(host.querySelector<HTMLElement>('.preview-surface')!, 'getBoundingClientRect').mockReturnValue(domRect(0, 0, 1000, 800));
    vi.spyOn(host.querySelector<HTMLElement>('.cutter-stage')!, 'getBoundingClientRect').mockReturnValue(domRect(0, 0, 1000, 800));
    host.querySelectorAll<HTMLElement>('.uniform-canvas').forEach((canvas, index) => {
        vi.spyOn(canvas, 'getBoundingClientRect').mockReturnValue(canvasRects[index] ?? domRect(0, 0, 500, 800));
    });
}

const placementAlignments = [
    'top-left',
    'top-center',
    'top-right',
    'center-left',
    'center',
    'center-right',
    'bottom-left',
    'bottom-center',
    'bottom-right',
] as const satisfies readonly TScanCleanupPageAlignment[];

function settingsPanelProps(
    settings: Record<string, unknown>,
    scope: 'all' | 'page' | 'selected',
    overrides: Record<string, unknown> = {},
) {
    const single = <TValue>(value: TValue) => ({
        empty: false,
        mixed: false,
        value,
    });
    return {
        alignmentItems: [],
        applyScopeItems: [],
        blankPageCount: 0,
        changedSettings: [],
        pageFacts: null,
        contentBoxes: single({}),
        customizedCounts: {
            all: 0,
            page: 0,
            selected: 0,
        },
        detectedSkewDegrees: undefined,
        hasScopeOverrides: false,
        highlightedScope: null,
        inlineError: '',
        layout: single('auto'),
        layoutItems: [],
        manualSplit: single(null),
        manualSkew: single(undefined),
        margins: single({
            leftMm: 0,
            topMm: 0,
            rightMm: 0,
            bottomMm: 0,
        }),
        marginsLinked: true,
        outputItems: [],
        outputModeOverride: single(undefined),
        outputModeOverrideItems: [],
        overrideCounts: {
            layout: 0,
            margins: 0,
            outputMode: 0,
            placement: 0,
            rotation: 0,
        },
        pageNumber: 1,
        placementAlignment: single('center'),
        readingOrderItems: [],
        rotation: single(0),
        rotationItems: [],
        tab: scope === 'all' ? 'document' : 'pages',
        canRunSelection: false,
        hasDocumentOverrides: false,
        hasPageOverrides: false,
        selectionRunDisabledReason: '',
        selectionRunLabel: 'Clean up selection',
        showReadingOrder: true,
        selectedCount: 1,
        settings,
        previewOutputMode: 'bw',
        totalPages: 392,
        ...overrides,
    } as never;
}

function mountPreviewZoomHarness(
    options: {
        compareOriginalHeldRef?: Ref<boolean>;
        onInvalidateDetail?: () => void;
        canvasRect?: (index: number, scale: number, panX: number, panY: number) => DOMRect;
        detailResult?: IScanCleanupPreviewResult | null;
        detailResultRef?: Ref<IScanCleanupPreviewResult | null>;
        layoutDetectionCompleteRef?: Ref<boolean>;
        manualZones?: IScanCleanupManualZones;
        manualZonesRef?: Ref<IScanCleanupManualZones | undefined>;
        onUpdateManualZones?: (value: IScanCleanupManualZones) => void;
        onRequestDetail?: (viewports: NonNullable<IScanCleanupPreviewRequest['detail']>['viewports']) => void;
        rawResult?: IScanCleanupRawPreviewResult | null;
        result?: IScanCleanupPreviewResult | null;
        resultCurrentRef?: Ref<boolean>;
        resultPresentationKeyRef?: Ref<string>;
        resultRef?: Ref<IScanCleanupPreviewResult | null>;
        disabled?: boolean;
        viewMode?: 'original' | 'cleaned';
        zoneEditing?: boolean;
        zoneEditingRef?: Ref<boolean>;
    } = {},
) {
    const viewMode = ref<'original' | 'cleaned'>(options.viewMode ?? 'original');
    const pane = ref<{focusContentBox: (half: 'left' | 'right') => void} | null>(null);
    const disabled = ref(options.disabled ?? false);
    const splitUpdates: IScanCleanupNormalizedSplit[] = [];
    const previewResult = options.result === undefined ? spreadPreviewResult() : options.result;
    const harness = mount(
        defineComponent({
            setup: () => () =>
                h(ScanCleanupPreviewPane, {
                    ref: pane,
                    result: options.resultRef ? options.resultRef.value : previewResult,
                    rawResult: options.rawResult ?? null,
                    loading: false,
                    error: '',
                    viewMode: viewMode.value,
                    'onUpdate:viewMode': (value: 'original' | 'cleaned') => {
                        viewMode.value = value;
                    },
                    compareOriginalHeld: options.compareOriginalHeldRef?.value,
                    onInvalidateDetail: options.onInvalidateDetail,
                    matchPageSize: true,
                    alignment: 'top-center',
                    pageNumber: 1,
                    totalPages: 3,
                    manualSplit: null,
                    resultCurrent: options.resultCurrentRef?.value ?? true,
                    manualZones: options.manualZonesRef?.value ?? options.manualZones,
                    disabled: disabled.value,
                    readingOrder: 'ltr',
                    ...(options.zoneEditing === undefined ? {} : {zoneEditing: options.zoneEditing}),
                    ...(options.zoneEditingRef
                        ? {
                              zoneEditing: options.zoneEditingRef.value,
                              'onUpdate:zoneEditing': (value: boolean) => {
                                  options.zoneEditingRef!.value = value;
                              },
                          }
                        : {}),
                    detailResult: options.detailResultRef ? options.detailResultRef.value : (options.detailResult ?? null),
                    ...(options.layoutDetectionCompleteRef ? {layoutDetectionComplete: options.layoutDetectionCompleteRef.value} : {}),
                    ...(options.resultCurrentRef ? {resultCurrent: options.resultCurrentRef.value} : {}),
                    ...(options.resultPresentationKeyRef ? {resultPresentationKey: options.resultPresentationKeyRef.value} : {}),
                    ...(options.onUpdateManualZones ? {'onUpdate:manualZones': options.onUpdateManualZones} : {}),
                    ...(options.onRequestDetail ? {onRequestDetail: options.onRequestDetail} : {}),
                    'onUpdate:manualSplit': (value: IScanCleanupNormalizedSplit | null) => {
                        if (value) {
                            splitUpdates.push(value);
                        }
                    },
                }),
        }),
    );
    const {surface, stage} = mockPreviewLayout(harness.host, previewResult, options.canvasRect);
    const pointerCapture = mockPointerCapture(surface);
    return {
        ...harness,
        pane,
        pointerCapture,
        stage,
        splitUpdates,
        disabled,
        surface,
        viewMode,
    };
}

function mockPreviewLayout(
    host: HTMLElement,
    previewResult: IScanCleanupPreviewResult | null,
    canvasRect?: (index: number, scale: number, panX: number, panY: number) => DOMRect,
) {
    const surface = host.querySelector<HTMLElement>('.preview-surface')!;
    const stage = host.querySelector<HTMLElement>('.cutter-stage')!;
    Object.defineProperties(stage, {
        clientHeight: {
            configurable: true,
            value: 400,
        },
        clientWidth: {
            configurable: true,
            value: 500,
        },
    });
    vi.spyOn(surface, 'getBoundingClientRect').mockReturnValue(domRect(0, 0, 500, 400));
    vi.spyOn(stage, 'getBoundingClientRect').mockImplementation(() => {
        const scale = Number(stage.style.transform.match(/scale\(([^)]+)\)/)?.[1] ?? 1);
        const translation = stage.style.transform.match(/translate3d\(([^p]+)px, ([^p]+)px/);
        const panX = Number(translation?.[1] ?? 0);
        const panY = Number(translation?.[2] ?? 0);
        return domRect(panX - (500 * (scale - 1)) / 2, panY - (400 * (scale - 1)) / 2, 500 * scale, 400 * scale);
    });
    host.querySelectorAll<HTMLElement>('.uniform-canvas').forEach((canvas, index) => {
        vi.spyOn(canvas, 'getBoundingClientRect').mockImplementation(() => {
            const scale = Number(stage.style.transform.match(/scale\(([^)]+)\)/)?.[1] ?? 1);
            const translation = stage.style.transform.match(/translate3d\(([^p]+)px, ([^p]+)px/);
            const panX = Number(translation?.[1] ?? 0);
            const panY = Number(translation?.[2] ?? 0);
            if (canvasRect) {
                return canvasRect(index, scale, panX, panY);
            }
            const single = previewResult?.outputs.length === 1;
            const baseWidth = single ? 160 : 250;
            const baseHeight = 400;
            const baseLeft = single ? 170 : index * 250;
            return domRect(250 + (baseLeft - 250) * scale + panX, 200 + (0 - 200) * scale + panY, baseWidth * scale, baseHeight * scale);
        });
    });
    return {surface, stage};
}

function installResizeObserverHarness() {
    const original = globalThis.ResizeObserver;
    const observers: Array<{
        callback: ResizeObserverCallback;
        observer: ResizeObserver;
    }> = [];
    class ResizeObserverHarness implements ResizeObserver {
        constructor(callback: ResizeObserverCallback) {
            observers.push({
                callback,
                observer: this,
            });
        }

        disconnect() {}

        observe(_target: Element, _options?: ResizeObserverOptions) {}

        unobserve(_target: Element) {}
    }
    Object.defineProperty(globalThis, 'ResizeObserver', {
        configurable: true,
        value: ResizeObserverHarness,
    });
    return {
        restore: () =>
            Object.defineProperty(globalThis, 'ResizeObserver', {
                configurable: true,
                value: original,
            }),
        trigger: () => {
            for (const {callback, observer} of observers) {
                callback([], observer);
            }
        },
    };
}

function contentCropRefresh(result: IScanCleanupPreviewResult, factor: number) {
    return {
        ...result,
        rawImageData: new Uint8Array([2]),
        outputs: result.outputs.map((output) => ({
            ...output,
            imageData: new Uint8Array([2]),
            metadata: {
                ...output.metadata,
                outputWidthPx: output.metadata.outputWidthPx * factor,
                outputHeightPx: output.metadata.outputHeightPx * factor,
                canvasWidthPx: output.metadata.canvasWidthPx * factor,
                canvasHeightPx: output.metadata.canvasHeightPx * factor,
            },
        })),
    };
}

function toolbarProps(overrides: Record<string, unknown> = {}) {
    return {
        canDetectAll: false,
        canRun: true,
        cancelRequested: false,
        detectionCancelRequested: false,
        detectionError: '',
        isDetecting: false,
        isRunning: false,
        outputEstimate: '',
        runLabel: 'Clean up',
        runDisabledReason: '',
        ...overrides,
    };
}

function analysisActivity(analyzedPages: number, totalPages: number, progress: Partial<TScanCleanupProgress> = {}, run = false) {
    return resolveScanCleanupActivity({
        detection: {
            pending: true,
            progress: {
                stage: 'detecting',
                completedUnits: analyzedPages,
                totalUnits: totalPages,
                percent: (analyzedPages / totalPages) * 100,
                ...progress,
            },
            analyzedPages,
            totalPages,
            calibrating: false,
        },
        run: run
            ? {
                  waitingForDetection: true,
                  starting: false,
                  progress: null,
                  committing: false,
              }
            : null,
    })!;
}

function runActivity(
    progress: Partial<TScanCleanupProgress> | null,
    options: {
        starting?: boolean;
        committing?: boolean;
    } = {},
) {
    return resolveScanCleanupActivity({
        detection: {
            pending: false,
            progress: null,
            analyzedPages: 0,
            totalPages: 0,
            calibrating: false,
        },
        run: {
            waitingForDetection: false,
            starting: options.starting ?? false,
            progress:
                progress === null
                    ? null
                    : {
                          stage: 'rendering',
                          completedUnits: 0,
                          totalUnits: 120,
                          percent: 0,
                          ...progress,
                      },
            committing: options.committing ?? false,
        },
    })!;
}

function createWorkspaceEntrySession(overrides: Record<string, unknown> = {}) {
    const previewPage = ref(1);
    return {
        ownerId: 'component-entry-owner',
        alignmentItems: ref([]),
        applyLeaderOverrides: vi.fn(),
        authoritativeLayoutByPage: reactive(new Map()),
        blankPageCount: ref(0),
        cancel: vi.fn(),
        cancelDetection: vi.fn(),
        cancelRequested: ref(false),
        canDetectAll: ref(false),
        canRun: ref(false),
        currentPageOverride: ref({
            layoutOverride: 'auto',
            manualSplit: null,
            manualContentBoxes: {},
            placementOverrides: {},
            rotationDegrees: 0,
        }),
        detectedLayoutConfidenceByPage: reactive(new Map()),
        detectAllPages: vi.fn(),
        detectionCancelRequested: ref(false),
        detectionError: ref(''),
        detectionPending: ref(true),
        detectionProgress: ref({
            completedUnits: 0,
            totalUnits: 2,
        }),
        handleThicknessInput: vi.fn(),
        inlineError: ref(''),
        isRunning: ref(false),
        jobProgress: ref({
            percent: 0,
            completedUnits: 0,
            totalUnits: 2,
        }),
        layoutItems: ref([]),
        navigatePreview: vi.fn(),
        outputEstimate: ref(''),
        outputItems: ref([]),
        previewError: ref(''),
        previewLoading: ref(true),
        previewPage,
        previewResult: shallowRef<IScanCleanupPreviewResult | null>(null),
        previewTotalPages: ref(2),
        previewViewMode: ref<'original' | 'cleaned'>('cleaned'),
        processedPages: ref(new Set<number>()),
        readingOrderItems: ref([]),
        resetPageOverrides: vi.fn(),
        retryPreview: vi.fn(),
        run: vi.fn(),
        runLabel: ref('Clean up'),
        selectedPages: ref<ReadonlySet<number>>(new Set([1])),
        selectionContentBoxes: ref({
            empty: false,
            mixed: false,
            value: {},
        }),
        selectionExcluded: ref({
            empty: false,
            mixed: false,
            value: false,
        }),
        selectionLayoutOverride: ref({
            empty: false,
            mixed: false,
            value: 'auto',
        }),
        selectionLeader: previewPage,
        selectionManualSplit: ref({
            empty: false,
            mixed: false,
            value: null,
        }),
        selectionPlacementAlignment: ref({
            empty: false,
            mixed: false,
            value: 'top-center',
        }),
        selectionRotation: ref({
            empty: false,
            mixed: false,
            value: 0,
        }),
        selectPage: vi.fn(),
        settings: reactive({
            preserveOriginalQuality: false,
            layoutMode: 'auto',
            outputMode: 'color',
            readingOrder: 'ltr',
            thickness: 0,
            crop: false,
            matchPageSize: true,
            pageAlignment: 'top-center',
            marginsMm: {
                leftMm: 0,
                topMm: 0,
                rightMm: 0,
                bottomMm: 0,
            },
            despeckle: false,
            skipBlankPages: false,
            pageOverrides: {},
        }),
        updateCurrentManualContentBox: vi.fn(),
        updateCurrentManualSplit: vi.fn(),
        updateCurrentPlacement: vi.fn(),
        updateCurrentPlacementAll: vi.fn(),
        updatePageOverride: vi.fn(),
        updateSelectionExcluded: vi.fn(),
        updateSelectionLayoutOverride: vi.fn(),
        updateSelectionOutputModeOverride: vi.fn(),
        updateSelectionPlacement: vi.fn(),
        updateSelectionRotation: vi.fn(),
        ...overrides,
    };
}

async function mountRealWorkspace(documentKey: string, ledger?: ReturnType<typeof useWorkspaceCommandLedger>) {
    const {useScanCleanupWorkspaceSession} = await vi.importActual<typeof scanCleanupWorkspaceSessionModule>(
        '@app/modules/scan-cleanup/composables/useScanCleanupWorkspaceSession',
    );
    const sourcePath = requireDocumentRef(`/docs/${documentKey}.pdf`);
    realWorkspaceSession.create = useScanCleanupWorkspaceSession;
    const harness = mount(
        defineComponent({
            setup() {
                if (ledger) {
                    provide(workspaceCommandSinkKey, {
                        register: ledger.registerCommand,
                        reset: ledger.resetSource,
                        forget: ledger.forgetSourceEntries,
                    });
                }
                return () =>
                    h(ScanCleanupWorkspace, {
                        sourcePath,
                        documentKey,
                        currentPage: 1,
                        totalPages: 2,
                        toolbarActive: true,
                    });
            },
        }),
    );
    await nextTick();
    return {
        ...harness,
        session: realWorkspaceSession.value!,
    };
}

afterEach(() => {
    toastAdd.mockClear();
    for (const unmount of activeUnmounts) {
        unmount();
    }
    toastRemove.mockClear();
    document.body.innerHTML = '';
    localStorage.clear();
    resetScanCleanupPreferencesStore();
    realWorkspaceFindings.value = false;
    realWorkspaceSizeFinding.value = false;
    realWorkspaceSession.create = null;
    realWorkspaceSession.value = null;
    vi.useRealTimers();
});

describe('Scan cleanup components', () => {
    it('does not reuse a manually rendered skew as an automatic detection', async () => {
        const session = createWorkspaceEntrySession({
            settingsTab: ref('pages'),
            previewMetadataByPage: reactive(new Map([[1, {manualSkew: true, detectedSkewDegrees: 8}]])),
        });
        session.settings.pageOverrides = {'1': createScanCleanupPageOverride({manualSkewDegrees: 8})};
        Object.assign(session, {
            updateScopeOverrides: () => {
                session.settings.pageOverrides = {};
            },
        });
        workspaceSession.value = session;
        const harness = mount(defineComponent(() => () => h(ScanCleanupWorkspace, {sourcePath: null, totalPages: 2})));
        await nextTick();
        harness.host.querySelector<HTMLButtonElement>('.scan-cleanup-auto-value-reset')?.click();
        await nextTick();
        expect(harness.host.querySelector<HTMLInputElement>('[aria-label="Deskew angle (-15° to 15°)"]')?.value).toBe('0');
    });

    it('offers copying page settings to selected pages with multiple pages selected', async () => {
        workspaceSession.value = createWorkspaceEntrySession({
            settingsTab: ref('pages'),
            selectedPages: ref(new Set([1, 2])),
        });
        const harness = mount(defineComponent(() => () => h(ScanCleanupWorkspace, {sourcePath: null, totalPages: 2})));
        await nextTick();
        expect(harness.host.querySelector('[data-copy-page-settings]')).not.toBeNull();
        expect(harness.host.querySelector('[data-copy-page-settings]')?.parentElement?.textContent).toContain('Selected pages');
    });

    it('hides reading order for forced single pages with bounded detection', async () => {
        const session = createWorkspaceEntrySession({
            detectionResultStoreId: ref('large-document'),
            authoritativeLayoutByPage: reactive(new Map([[1, 'single-uncut-page']])),
            previewTotalPages: ref(500),
        });
        session.settings.layoutMode = 'force-single';
        workspaceSession.value = session;
        const harness = mount(defineComponent(() => () => h(ScanCleanupWorkspace, {sourcePath: null, totalPages: 500})));
        await nextTick();
        expect(harness.host.querySelector('[aria-label="scanCleanup.layout.readingOrder"]')).toBeNull();
        expect(harness.host.textContent).not.toContain('scanCleanup.layout.readingOrder');
    });

    it('shows reading order for an unreported automatic page after copying single layout to a large document', async () => {
        const session = createWorkspaceEntrySession({
            detectionResultStoreId: ref('large-document'),
            authoritativeLayoutByPage: reactive(new Map([[1100, 'single-uncut-page']])),
            previewTotalPages: ref(1200),
        });
        Object.assign(session.settings, {
            pageOverrideDefaults: createScanCleanupPageOverride({layoutOverride: 'single'}),
            pageOverrides: {'1': createScanCleanupPageOverride({layoutOverride: 'auto'})},
        });
        workspaceSession.value = session;
        const harness = mount(defineComponent(() => () => h(ScanCleanupWorkspace, {sourcePath: null, totalPages: 1200})));
        await nextTick();
        expect(harness.host.textContent).toContain('scanCleanup.layout.readingOrder');
    });

    it('follows copied output defaults without showing a page override', async () => {
        const harness = await mountRealWorkspace('copied-output-default');
        const {settings, selection} = harness.session;
        settings.values.outputMode = 'grayscale';
        selection.updatePageOverride(1, createScanCleanupPageOverride({outputModeOverride: 'color'}));
        selection.applyLeaderOverrides('all');
        selection.selectPage(2, 'single', [1, 2]);
        selection.setSettingsTab('pages');
        await nextTick();
        const select = harness.host.querySelector<HTMLSelectElement>('[data-page-output]')!;
        expect(select.value).toBe('auto');
        expect(select.selectedOptions[0]?.textContent).toBe('Follow document · Color');
        expect(harness.host.querySelector('[data-override-marker="output-mode"]')).toBeNull();
        select.value = 'auto';
        select.dispatchEvent(new Event('change', {bubbles: true}));
        await nextTick();
        expect(select.value).toBe('auto');
        expect(select.selectedOptions[0]?.textContent).toBe('Follow document · Color');
        expect(harness.host.querySelector('[data-override-marker="output-mode"]')).toBeNull();
        select.value = 'grayscale';
        select.dispatchEvent(new Event('change', {bubbles: true}));
        await nextTick();
        expect(select.value).toBe('grayscale');
        expect(select.selectedOptions[0]?.textContent).toBe('Grayscale');
        expect(harness.host.querySelector('[data-override-marker="output-mode"]')).not.toBeNull();
        select.value = 'auto';
        select.dispatchEvent(new Event('change', {bubbles: true}));
        await nextTick();
        expect(select.value).toBe('auto');
        expect(select.selectedOptions[0]?.textContent).toBe('Follow document · Color');
        expect(harness.host.querySelector('[data-override-marker="output-mode"]')).toBeNull();
        expect(
            getScanCleanupPageOverride(settings.values.pageOverrides, requirePageNumber(2), settings.values.pageOverrideDefaults)
                .outputModeOverride,
        ).toBe('color');
    });

    it('hides bilevel controls when the only page overrides automatic output to color', async () => {
        const session = createWorkspaceEntrySession({previewTotalPages: ref(1)});
        session.settings.outputMode = 'auto';
        session.settings.pageOverrides = {'1': createScanCleanupPageOverride({outputModeOverride: 'color'})};
        workspaceSession.value = session;
        const harness = mount(defineComponent(() => () => h(ScanCleanupWorkspace, {sourcePath: null, totalPages: 1})));
        await nextTick();
        expect(harness.host.querySelector('[aria-label="B&W threshold"]')).toBeNull();
        expect(harness.host.querySelector('select:has(option[value="cautious"])')).toBeNull();
    });

    it('describes the B&W threshold for the page on screen, both ways around a page override', async () => {
        const session = createWorkspaceEntrySession();
        session.settings.outputMode = 'bw';
        const grayscalePage = createScanCleanupPageOverride({outputModeOverride: 'grayscale'});
        session.settings.pageOverrides = {'1': grayscalePage};
        (session.currentPageOverride as Ref<unknown>).value = grayscalePage;
        workspaceSession.value = session;
        const harness = mount(defineComponent(() => () => h(ScanCleanupWorkspace, {sourcePath: null, totalPages: 2})));
        await nextTick();
        const note = () => harness.host.querySelector('[data-bw-threshold-note]')?.textContent ?? null;

        expect(harness.host.querySelector('[aria-label="B&W threshold"]'), 'page 2 is still black and white').not.toBeNull();
        expect(note()).toBe('This page uses Grayscale. The B&W threshold has no effect on this page.');

        session.settings.outputMode = 'grayscale';
        const bwPage = createScanCleanupPageOverride({outputModeOverride: 'bw'});
        session.settings.pageOverrides = {'1': bwPage};
        (session.currentPageOverride as Ref<unknown>).value = bwPage;
        await nextTick();
        expect(harness.host.querySelector('[aria-label="B&W threshold"]')).not.toBeNull();
        expect(note()).toBeNull();
    });

    it('waits for Auto to decide the page on screen before describing the B&W threshold', async () => {
        const recommendedOutputModeByPage = ref(new Map<number, 'bw' | 'grayscale'>());
        const session = createWorkspaceEntrySession({recommendedOutputModeByPage});
        session.settings.outputMode = 'auto';
        workspaceSession.value = session;
        const harness = mount(defineComponent(() => () => h(ScanCleanupWorkspace, {sourcePath: null, totalPages: 2})));
        await nextTick();
        const note = () => harness.host.querySelector('[data-bw-threshold-note]')?.textContent ?? null;

        expect(note()).toBe('Output mode is undetermined for this page.');
        recommendedOutputModeByPage.value = new Map([[1, 'grayscale']]);
        await nextTick();
        expect(note()).toBe('This page uses Grayscale. The B&W threshold has no effect on this page.');
        recommendedOutputModeByPage.value = new Map([[1, 'bw']]);
        await nextTick();
        expect(note()).toBeNull();
    });

    it('advances the step elapsed clock beside its ETA without new progress for six seconds', async () => {
        vi.useFakeTimers();
        vi.setSystemTime(new Date('2026-10-29T00:00:00Z'));
        const activity = runActivity({
            completedUnits: 20,
            totalUnits: 158,
            percent: 36,
            etaSeconds: 180,
        });
        const harness = mount(
            defineComponent(
                () => () =>
                    h(ScanCleanupActivityMeter, {
                        activity,
                        timeline: {
                            startedAtMs: Date.now() - 20_000,
                            steps: {clean: {startedAtMs: Date.now() - 20_000}},
                        },
                    }),
            ),
        );
        const time = () => harness.host.querySelector('.scan-cleanup-activity-time .scan-cleanup-stable-width-value')?.textContent;
        expect(time()).toBe('0:20 · about 3 min left');
        await vi.advanceTimersByTimeAsync(6_000);
        await nextTick();
        expect(time()).toBe('0:26 · about 3 min left');
    });

    it('opens a rail warning in Page scope with its findings and editing controls', async () => {
        const width = vi.spyOn(HTMLElement.prototype, 'clientWidth', 'get').mockReturnValue(300);
        const height = vi.spyOn(HTMLElement.prototype, 'clientHeight', 'get').mockReturnValue(600);
        try {
            const selectionLeader = ref(1);
            const settingsTab = ref<'document' | 'pages'>('document');
            workspaceSession.value = createWorkspaceEntrySession({
                detectionPending: ref(false),
                selectionLeader,
                settingsTab,
                selectPage: (page: number) => {
                    selectionLeader.value = page;
                },
                setSettingsTab: (tab: 'document' | 'pages') => {
                    settingsTab.value = tab;
                },
                detectedLayoutConfidenceByPage: reactive(new Map([[2, 0.4]])),
                authoritativeLayoutByPage: reactive(new Map([[2, 'two-page-spread']])),
                detectedTextAxisByPage: reactive(
                    new Map([
                        [
                            2,
                            {
                                sideways: true,
                                confidence: 0.98,
                            },
                        ],
                    ]),
                ),
            });
            const harness = mount(
                defineComponent(
                    () => () =>
                        h(ScanCleanupWorkspace, {
                            sourcePath: requireDocumentRef('/docs/inspect.pdf'),
                            totalPages: 2,
                            pageSource: {
                                ...previewPageSource(500, 700),
                                pageCount: 2,
                            },
                        }),
                ),
            );
            await nextTick();
            expect(harness.host.querySelector('[data-page-findings]')).toBeNull();
            await vi.waitFor(() => expect(harness.host.querySelector('.scan-thumbnail-attention')).not.toBeNull());
            const warning = harness.host.querySelector<HTMLButtonElement>('.scan-thumbnail-attention');
            expect(warning).not.toBeNull();
            warning!.click();
            await nextTick();
            expect(harness.host.querySelector('[data-settings-tab="pages"]')?.getAttribute('aria-checked')).toBe('true');
            expect(harness.host.querySelector('[data-settings-tab-panel="pages"]')).not.toBeNull();
            const findings = harness.host.querySelector('[data-settings-tab-panel="pages"]');
            expect(findings?.textContent).toContain('low layout confidence');
            expect(findings?.textContent).toContain('Text appears sideways');
            for (const action of ['rotate-left', 'rotate-right', 'single', 'spread']) {
                expect(findings?.querySelector(`[data-page-finding-action="${action}"]`)).not.toBeNull();
            }
            expect(harness.host.querySelector('[aria-label="Output mode for pages"]')).not.toBeNull();
            harness.unmount();
        } finally {
            width.mockRestore();
            height.mockRestore();
        }
    });

    it.each([
        ['single', 'layoutOverride', 'single', 'low layout confidence'],
        ['spread', 'layoutOverride', 'spread', 'low layout confidence'],
        ['rotate-left', 'rotationDegrees', 270, 'Text appears sideways'],
        ['rotate-right', 'rotationDegrees', 90, 'Text appears sideways'],
    ] as const)('applies and undoes the %s finding action in the workspace', async (action, field, value, finding) => {
        realWorkspaceFindings.value = true;
        const ledger = useWorkspaceCommandLedger();
        const harness = await mountRealWorkspace(`finding-${action}`, ledger);
        harness.session.selection.setSettingsTab('pages');
        await nextTick();
        const findings = () => harness.host.querySelector('[data-settings-tab-panel="pages"]')!;
        const override = () =>
            getScanCleanupPageOverride(
                harness.session.settings.values.pageOverrides,
                requirePageNumber(1),
                harness.session.settings.values.pageOverrideDefaults,
            );
        const prior = override()[field];
        expect(findings().textContent).toContain(finding);
        const button = findings().querySelector<HTMLButtonElement>(`[data-page-finding-action="${action}"]`);
        expect(button).not.toBeNull();
        button!.click();
        await nextTick();
        expect(override()[field]).toBe(value);
        expect(findings().textContent).not.toContain(finding);
        await ledger.undoTimeline();
        await nextTick();
        expect(override()[field]).toBe(prior);
        expect(findings().textContent).toContain(finding);
        await ledger.redoTimeline();
        await nextTick();
        expect(override()[field]).toBe(value);
        expect(findings().textContent).not.toContain(finding);
    });

    it('offers the corresponding action for each finding', () => {
        const onLayout = vi.fn();
        const onRotate = vi.fn();
        const harness = mount(
            defineComponent(
                () => () =>
                    h(ScanCleanupPageFindings, {
                        part: 'hints',
                        pageNumber: 2,
                        onLayout,
                        onRotate,
                        facts: {
                            classification: 'single-uncut-page',
                            layoutConfidence: 0.2,
                            override: createScanCleanupPageOverride(),
                            textAxis: {sideways: true, confidence: 0.9},
                            diagnostics: undefined,
                            recommendedOutputMode: undefined,
                            recommendedOutputModeConfidence: undefined,
                            recommendedOutputModeReason: undefined,
                        },
                    }),
            ),
        );
        for (const action of ['rotate-left', 'rotate-right', 'single', 'spread']) {
            harness.host.querySelector<HTMLButtonElement>(`[data-page-finding-action="${action}"]`)!.click();
        }
        expect(onRotate.mock.calls).toEqual([[270], [90]]);
        expect(onLayout.mock.calls).toEqual([['single'], ['spread']]);
    });

    describe('layout and matched-size findings', () => {
        const wideDriver = {
            pageNumber: requirePageNumber(72),
            half: 'whole' as const,
            axes: 'width' as const,
            role: 'sets-size' as const,
            widthPoints: 890,
            heightPoints: 686,
        };
        function findingFacts(overrides: Partial<IScanCleanupPageFacts> = {}): IScanCleanupPageFacts {
            return {
                classification: 'single-uncut-page',
                layoutConfidence: 0.97,
                override: createScanCleanupPageOverride(),
                textAxis: undefined,
                diagnostics: undefined,
                recommendedOutputMode: undefined,
                recommendedOutputModeConfidence: undefined,
                recommendedOutputModeReason: undefined,
                ...overrides,
            };
        }
        function actionLabels(host: HTMLElement) {
            return [...host.querySelectorAll<HTMLButtonElement>('[data-page-finding-action]')].map((button) => [
                button.dataset.pageFindingAction,
                button.textContent?.trim(),
            ]);
        }

        it('explains a cohort conflict with its size cause and offers the conservative layout answers', () => {
            const onLayout = vi.fn();
            const onKeepHalf = vi.fn();
            const harness = mount(
                defineComponent(
                    () => () =>
                        h(ScanCleanupPageFindings, {
                            part: 'hints',
                            pageNumber: 72,
                            onLayout,
                            onKeepHalf,
                            facts: findingFacts({
                                decisionBasis: 'abstention-fallback',
                                cohortConflict: {
                                    expectedClassification: 'spread',
                                    supportCount: 68,
                                    consideredCount: 72,
                                    reason: 'no-safe-cutter',
                                },
                                suggestedKeepHalf: {side: 'left', cutterRatio: 0.55},
                                sizeReview: wideDriver,
                            }),
                        }),
                ),
            );
            const notices = harness.host.querySelectorAll('[data-page-finding]');
            expect(notices).toHaveLength(1);
            expect(notices[0]?.getAttribute('data-page-finding')).toBe('cohort-conflict');
            expect(notices[0]?.textContent).toContain(
                "Kept as one page, while most sheets of this size are two-page spreads. This page's crop sets the matched width.",
            );
            expect(notices[0]?.textContent).not.toContain('%');
            expect(actionLabels(harness.host)).toEqual([
                ['spread', 'Two-page spread'],
                ['keep-left', 'Keep left half'],
                ['single', 'Keep as single'],
            ]);
            for (const action of ['spread', 'keep-left', 'single']) {
                harness.host.querySelector<HTMLButtonElement>(`[data-page-finding-action="${action}"]`)!.click();
            }
            // The kept half travels with the cut it was verified at.
            expect(onLayout.mock.calls).toEqual([['spread'], ['single']]);
            expect(onKeepHalf.mock.calls).toEqual([[{side: 'left', cutterRatio: 0.55}]]);
        });

        it('offers Keep as spread for an unsure automatic spread', () => {
            const harness = mount(
                defineComponent(
                    () => () =>
                        h(ScanCleanupPageFindings, {
                            part: 'hints',
                            pageNumber: 4,
                            facts: findingFacts({classification: 'two-page-spread', layoutConfidence: 0.3}),
                        }),
                ),
            );
            expect(actionLabels(harness.host)).toEqual([
                ['spread', 'Keep as spread'],
                ['single', 'Single page'],
            ]);
        });

        it('offers Check crop and Keep this size for a chosen layout that still sets the size', () => {
            const onCheckCrop = vi.fn();
            const onKeepSize = vi.fn();
            const harness = mount(
                defineComponent(
                    () => () =>
                        h(ScanCleanupPageFindings, {
                            part: 'hints',
                            pageNumber: 72,
                            onCheckCrop,
                            onKeepSize,
                            facts: findingFacts({
                                override: createScanCleanupPageOverride({layoutOverride: 'single'}),
                                sizeReview: {...wideDriver, half: 'left'},
                            }),
                        }),
                ),
            );
            expect(harness.host.querySelector('[data-page-finding]')?.getAttribute('data-page-finding')).toBe('matched-size');
            expect(harness.host.textContent).toContain("This page's crop sets the matched width.");
            expect(harness.host.textContent).not.toContain('Detected as');
            harness.host.querySelector<HTMLButtonElement>('[data-page-finding-action="check-crop"]')!.click();
            harness.host.querySelector<HTMLButtonElement>('[data-page-finding-action="keep-size"]')!.click();
            expect(onCheckCrop).toHaveBeenCalledExactlyOnceWith('left');
            expect(onKeepSize).toHaveBeenCalledOnce();
        });

        it('moves focus to the page layout control when an answer removes its finding', async () => {
            const facts = ref(findingFacts({layoutConfidence: 0.2}));
            const harness = mount(
                defineComponent(
                    () => () =>
                        h('div', {'data-settings-tab-panel': 'pages'}, [
                            h(ScanCleanupPageFindings, {
                                part: 'hints',
                                pageNumber: 2,
                                facts: facts.value,
                                onLayout: (layoutOverride: 'single' | 'spread' | 'keep-left' | 'keep-right' | 'auto') => {
                                    facts.value = {...facts.value, override: createScanCleanupPageOverride({layoutOverride})};
                                },
                            }),
                            h('button', {'data-page-layout-control': ''}, 'Page layout'),
                        ]),
                ),
            );
            const answer = harness.host.querySelector<HTMLButtonElement>('[data-page-finding-action="single"]')!;
            answer.focus();
            answer.click();
            await vi.waitFor(() => expect(document.activeElement?.hasAttribute('data-page-layout-control')).toBe(true));
            expect(harness.host.querySelector('[data-page-findings]')).toBeNull();
        });

        it('shows one quiet size line in the preview that sends the user to its page, and none on a clean document', async () => {
            const jump = ref<IScanCleanupSizeReviewJump | null>({page: 72, entry: wideDriver, count: 4, uniqueDriver: true});
            const disabled = ref(false);
            const onReviewSize = vi.fn();
            const harness = mount(
                defineComponent(
                    () => () =>
                        h(ScanCleanupPreviewPane, {
                            result: spreadPreviewResult(),
                            loading: false,
                            error: '',
                            matchPageSize: true,
                            alignment: 'top-center',
                            pageNumber: 1,
                            totalPages: 144,
                            manualSplit: null,
                            readingOrder: 'ltr',
                            disabled: disabled.value,
                            sizeReviewJump: jump.value,
                            onReviewSize,
                        }),
                ),
            );
            const notice = () => harness.host.querySelector<HTMLElement>('[data-size-review-notice]');
            expect(notice()?.textContent).toContain('Page 72 sets the matched width.');
            const action = () => notice()!.querySelector<HTMLButtonElement>('[data-size-review-action]')!;
            expect(action().textContent).toBe('Review 4 pages');
            // Above the viewport, never over the page or its caption.
            expect(notice()?.compareDocumentPosition(harness.host.querySelector('.preview-surface')!)).toBe(
                Node.DOCUMENT_POSITION_FOLLOWING,
            );
            action().click();
            expect(onReviewSize).toHaveBeenCalledExactlyOnceWith(72);

            disabled.value = true;
            await nextTick();
            expect(action().disabled).toBe(true);

            jump.value = null;
            await nextTick();
            expect(notice()).toBeNull();
        });

        it('jumps from the preview to the driving page: filters the rail, opens Page N and focuses its finding', async () => {
            const selectionLeader = ref(1);
            const settingsTab = ref<'document' | 'pages'>('document');
            const acknowledgeSizeOutlier = vi.fn();
            const sizeReviewByPage = shallowRef(new Map([[3, {...wideDriver, pageNumber: requirePageNumber(3)}]]));
            workspaceSession.value = createWorkspaceEntrySession({
                detectionPending: ref(false),
                previewLoading: ref(false),
                previewResult: shallowRef(spreadPreviewResult()),
                selectionLeader,
                settingsTab,
                selectPage: (page: number) => {
                    selectionLeader.value = page;
                },
                setSettingsTab: (tab: 'document' | 'pages') => {
                    settingsTab.value = tab;
                },
                authoritativeLayoutByPage: reactive(new Map([[3, 'single-uncut-page']])),
                sizeReviewByPage,
                acknowledgeSizeOutlier,
            });
            const harness = mount(
                defineComponent(
                    () => () =>
                        h(ScanCleanupWorkspace, {
                            sourcePath: requireDocumentRef('/docs/size-jump.pdf'),
                            totalPages: 3,
                            pageSource: {...previewPageSource(500, 700), pageCount: 3},
                        }),
                ),
            );
            await nextTick();
            const notice = harness.host.querySelector<HTMLElement>('[data-size-review-notice]');
            expect(notice?.textContent).toContain('Page 3 sets the matched width.');
            expect(harness.host.querySelector('[data-needs-review-toggle]')?.getAttribute('aria-pressed')).toBe('false');

            notice!.querySelector<HTMLButtonElement>('[data-size-review-action]')!.click();
            await vi.waitFor(() => expect(document.activeElement?.getAttribute('data-page-findings')).toBe('3'));
            expect(selectionLeader.value).toBe(3);
            expect(settingsTab.value).toBe('pages');
            expect(harness.host.querySelector('[data-needs-review-toggle]')?.getAttribute('aria-pressed')).toBe('true');
            // The user is on the only affected page now, so the line steps aside.
            expect(harness.host.querySelector('[data-size-review-notice]')).toBeNull();
            const finding = harness.host.querySelector<HTMLElement>('[data-page-finding="layout-size"]');
            expect(finding?.textContent).toContain("Detected as a single page. This page's crop sets the matched width.");

            sizeReviewByPage.value = new Map();
            await nextTick();
            expect(harness.host.querySelector('[data-page-findings]')).toBeNull();
            harness.unmount();
        });

        it('clears the layout finding with an explicit layout, keeps the size question, and restores both on undo', async () => {
            realWorkspaceSizeFinding.value = true;
            const ledger = useWorkspaceCommandLedger();
            const harness = await mountRealWorkspace('size-finding-undo', ledger);
            harness.session.selection.setSettingsTab('pages');
            await nextTick();
            const finding = () => harness.host.querySelector<HTMLElement>('[data-page-finding]');
            expect(finding()?.dataset.pageFinding).toBe('cohort-conflict');
            expect(finding()?.textContent).toContain("This page's crop sets the matched width.");

            harness.host.querySelector<HTMLButtonElement>('[data-page-finding-action="single"]')!.click();
            await nextTick();
            expect(getScanCleanupPageOverride(harness.session.settings.values.pageOverrides, requirePageNumber(1)).layoutOverride).toBe(
                'single',
            );
            expect(finding()?.dataset.pageFinding).toBe('matched-size');
            expect(finding()?.textContent).not.toContain('two-page spreads');

            await ledger.undoTimeline();
            await nextTick();
            expect(finding()?.dataset.pageFinding).toBe('cohort-conflict');
        });

        it('keeps a suggested half at its verified cut in one undoable edit', async () => {
            realWorkspaceSizeFinding.value = true;
            const ledger = useWorkspaceCommandLedger();
            const harness = await mountRealWorkspace('keep-half-undo', ledger);
            harness.session.selection.setSettingsTab('pages');
            await nextTick();
            const override = () => getScanCleanupPageOverride(harness.session.settings.values.pageOverrides, requirePageNumber(1));
            const kept = () => ({layoutOverride: override().layoutOverride, manualSplit: override().manualSplit});

            harness.host.querySelector<HTMLButtonElement>('[data-page-finding-action="keep-right"]')!.click();
            await nextTick();
            // Keeping the right half at the middle would slice the column
            // that starts before it; the verified cut keeps all of it.
            expect(kept()).toEqual({layoutOverride: 'keep-right', manualSplit: {xNormalized: 0.42, rotationDegrees: 0}});

            await ledger.undoTimeline();
            await nextTick();
            expect(kept()).toEqual({layoutOverride: 'auto', manualSplit: null});
            await ledger.redoTimeline();
            await nextTick();
            expect(kept()).toEqual({layoutOverride: 'keep-right', manualSplit: {xNormalized: 0.42, rotationDegrees: 0}});
        });
    });

    it('omits diagnostic rows the analysis never produced instead of listing them as unavailable', async () => {
        const diagnostics: IScanCleanupPreviewPageMetadata = {
            canvasScope: 'page',
            layoutClassification: 'single-uncut-page',
            layoutConfidence: 0.88,
            cutterXPx: null,
            rotationDegrees: 0,
            excluded: false,
            blankOutputsSkipped: 0,
            tier1Verdict: 'single-uncut-page',
            reconciled: false,
            clusterAgreement: 0.82,
            outputDiagnostics: [],
        };
        const harness = mount(
            defineComponent(
                () => () =>
                    h(ScanCleanupPageFindings, {
                        part: 'details',
                        pageNumber: 2,
                        facts: {
                            classification: diagnostics.layoutClassification,
                            diagnostics,
                            layoutConfidence: diagnostics.layoutConfidence,
                            override: createScanCleanupPageOverride(),
                            recommendedOutputMode: undefined,
                            recommendedOutputModeConfidence: undefined,
                            recommendedOutputModeReason: undefined,
                            textAxis: undefined,
                        },
                    }),
            ),
        );
        const technical = harness.host.querySelector<HTMLElement>('.scan-cleanup-page-findings-technical')!;

        expect(technical.textContent).toContain('Geometry');
        expect(technical.textContent).toContain('Single · 88% layout confidence');
        expect(technical.textContent).not.toContain('Unavailable');
        expect(technical.textContent).not.toContain('Not applicable');
        expect(technical.textContent).not.toContain('Content trim');
        expect(technical.textContent).not.toContain('Deskew');
    });

    it('groups rich scan-cleanup diagnostics into mode, trim, and geometry rows', async () => {
        const diagnostics: IScanCleanupPreviewPageMetadata = {
            canvasScope: 'page',
            layoutClassification: 'single-uncut-page',
            layoutConfidence: 0.88,
            cutterXPx: null,
            rotationDegrees: 0,
            excluded: false,
            blankOutputsSkipped: 0,
            tier1Verdict: 'single-uncut-page',
            reconciled: true,
            clusterAgreement: 0.82,
            detectedSkewDegrees: -0.73,
            skewConfidence: 0.91,
            recommendedOutputMode: 'mixed',
            recommendedOutputModeConfidence: 0.94,
            recommendedOutputModeReason: 'text-with-pictures',
            binarizationMode: 'otsu',
            binarizationDiagnostics: {
                route: 'otsu',
                robustContrast: 52.4,
                illuminationDeviation: 7.1,
                edgeDensity: 0.22,
                estimatedStrokeWidthPx: 2.4,
                darkBorderCoverage: 0.03,
                otsuAdaptiveAgreement: 0.89,
            },
            despeckleFallback: false,
            autoDewarpAttempted: true,
            dewarpApplied: true,
            dewarpConfidence: 0.86,
            outputDiagnostics: [
                {
                    half: 'full',
                    contentDiagnostics: {
                        sideConfidence: {
                            left: 0.91,
                            top: 0.82,
                            right: 0.74,
                            bottom: 0.68,
                        },
                        textMask: {
                            analysisWidthPx: 800,
                            analysisHeightPx: 1100,
                            inkPixels: 28_000,
                            lineCount: 31,
                        },
                        acceptedTrims: [
                            {
                                side: 'left',
                                iteration: 1,
                                score: 0.83,
                                threshold: 0.71,
                                contentDistanceSum: 22,
                                garbageDistanceSum: 4,
                                removedBlocks: [
                                    {
                                        bounds: {
                                            xPx: 0,
                                            yPx: 0,
                                            widthPx: 48,
                                            heightPx: 1100,
                                        },
                                        pictureMaskOverlapPixels: 240,
                                        headingEvidence: false,
                                        grayscaleEvidence: true,
                                        textEvidence: false,
                                    },
                                ],
                            },
                        ],
                        protectedBlocks: [
                            {
                                bounds: {
                                    xPx: 64,
                                    yPx: 90,
                                    widthPx: 320,
                                    heightPx: 180,
                                },
                                pictureMaskOverlapPixels: 1_300,
                                headingEvidence: true,
                                grayscaleEvidence: false,
                                textEvidence: false,
                            },
                        ],
                    },
                },
            ],
        };
        const harness = mount(
            defineComponent(
                () => () =>
                    h(ScanCleanupPageFindings, {
                        part: 'details',
                        pageNumber: 2,
                        facts: {
                            classification: diagnostics.layoutClassification,
                            diagnostics,
                            layoutConfidence: diagnostics.layoutConfidence,
                            override: createScanCleanupPageOverride(),
                            recommendedOutputMode: undefined,
                            recommendedOutputModeConfidence: undefined,
                            recommendedOutputModeReason: undefined,
                            textAxis: undefined,
                        },
                    }),
            ),
        );
        const popover = harness.host.querySelector<HTMLElement>('.scan-cleanup-page-findings-technical')!;
        expect(popover.querySelector('summary')?.textContent).toBe('Technical details');
        expect(popover.textContent).toContain('Mode decision');
        expect(popover.textContent).toContain('Text + pictures · 94% output-mode confidence');
        expect(popover.textContent).toContain('Text with picture regions');
        expect(popover.textContent).toContain('Contrast / light');
        expect(popover.textContent).toContain('Content trim');
        expect(popover.textContent).toContain('Left · 83% ≥ 71%');
        expect(popover.textContent).toContain('48×1100 px · picture, tonal');
        expect(popover.textContent).toContain('Geometry');
        expect(popover.textContent).toContain('Deskew-0.73°Edge confidence');
        expect(popover.textContent).toContain('Edge confidence');
    });

    it('undoes a multi-page exclusion in one step', async () => {
        const ledger = useWorkspaceCommandLedger();
        const harness = await mountRealWorkspace('group-exclusion-undo', ledger);
        const {settings, selection} = harness.session;
        selection.updatePagesExcluded([1, 2], true);
        expect(settings.values.pageOverrides['1']?.excluded).toBe(true);
        expect(settings.values.pageOverrides['2']?.excluded).toBe(true);
        await ledger.undoTimeline();
        expect(settings.values.pageOverrides['1']?.excluded ?? false).toBe(false);
        expect(settings.values.pageOverrides['2']?.excluded ?? false).toBe(false);
        await ledger.redoTimeline();
        expect(settings.values.pageOverrides['1']?.excluded).toBe(true);
        expect(settings.values.pageOverrides['2']?.excluded).toBe(true);
    });

    it('undoes an All margin edit through the workspace control without losing inherited margins', async () => {
        const ledger = useWorkspaceCommandLedger();
        const harness = await mountRealWorkspace('all-margin-undo', ledger);
        const {settings, selection} = harness.session;
        const originalMargins = {...settings.values.marginsMm};
        const inherited = {
            leftMm: 13,
            topMm: 13,
            rightMm: 13,
            bottomMm: 13,
        };
        settings.editDocumentSettings([], () => {
            settings.values.pageOverrideDefaults = createScanCleanupPageOverride({marginsMm: inherited});
        });
        settings.values.pageOverrides['2'] = createScanCleanupPageOverride({rotationDegrees: 90});
        selection.setSettingsTab('document');
        settings.setMarginsLinked(true);
        await nextTick();
        const margin = harness.host.querySelector<HTMLInputElement>('[data-margin-side="all"]')!;
        expect(margin.value).toBe('13');
        margin.value = '20';
        margin.dispatchEvent(new Event('input', {bubbles: true}));
        margin.dispatchEvent(new Event('change', {bubbles: true}));
        await nextTick();
        expect(settings.values.marginsMm.topMm).toBe(20);
        await ledger.undoTimeline();
        await nextTick();
        expect(settings.values.pageOverrideDefaults?.marginsMm).toEqual(inherited);
        expect(settings.values.marginsMm).toEqual(originalMargins);
        expect(settings.values.pageOverrides['2']?.rotationDegrees).toBe(90);
        expect(harness.host.querySelector<HTMLInputElement>('[data-margin-side="all"]')?.value).toBe('13');
        await ledger.redoTimeline();
        expect(settings.values.marginsMm.topMm).toBe(20);
        expect(settings.values.pageOverrideDefaults?.marginsMm).toBeUndefined();
    });

    it('links page margins without changing the document or other pages', async () => {
        const harness = await mountRealWorkspace('page-margin-link');
        const {settings, selection} = harness.session;
        settings.setMarginsLinked(false);
        Object.assign(settings.values.marginsMm, {
            leftMm: 2,
            topMm: 4,
            rightMm: 6,
            bottomMm: 8,
        });
        settings.values.pageOverrides['1'] = createScanCleanupPageOverride({
            marginsMm: {
                leftMm: 11,
                topMm: 12,
                rightMm: 13,
                bottomMm: 14,
            },
        });
        selection.setSettingsTab('pages');
        await nextTick();
        const link = harness.host.querySelector<HTMLButtonElement>('[data-margins-link]')!;
        expect(link.getAttribute('aria-checked')).toBe('false');
        link.click();
        await nextTick();

        expect.soft(settings.values.marginsMm).toEqual({
            leftMm: 2,
            topMm: 4,
            rightMm: 6,
            bottomMm: 8,
        });
        expect(settings.values.pageOverrides['1']?.marginsMm).toEqual({
            leftMm: 12,
            topMm: 12,
            rightMm: 12,
            bottomMm: 12,
        });
        expect(settings.values.pageOverrides['2']?.marginsMm).toBeUndefined();
    });

    it.each(['all', 'selected'] as const)('shows mixed deskew for automatic followed by manual in %s scope', async (scope) => {
        const harness = await mountRealWorkspace(`mixed-deskew-${scope}`);
        harness.session.settings.values.pageOverrides['2'] = createScanCleanupPageOverride({manualSkewDegrees: 3});
        if (scope === 'selected') {
            harness.session.selection.selectPage(2, 'toggle', [1, 2]);
        }
        harness.session.selection.setSettingsTab(scope === 'all' ? 'document' : 'pages');
        await nextTick();
        const row = Array.from(harness.host.querySelectorAll('.scan-cleanup-auto-value-row')).find((element) =>
            element.textContent?.includes('Deskew angle'),
        )!;

        expect(row.querySelector('[data-auto-value-state="mixed"]')?.textContent?.trim()).toBe('Mixed');
        expect(row.querySelector('[data-auto-value-state="auto"]')).toBeNull();
    });

    it('describes conditional source text and annotation preservation in compact output Details', async () => {
        const harness = await mountRealWorkspace('compact-preservation-details');
        harness.session.settings.values.preserveOriginalQuality = false;
        await nextTick();
        const details = harness.host.querySelector('.scan-cleanup-details-popover')!;
        const text = details.textContent?.replace(/\s+/g, ' ') ?? '';

        // sourceTextLayer.ts maps source text through affine geometry, and
        // assembleCompactScanCleanupPages.ts overlays text and annotations.
        // Non-affine dewarping cannot safely reuse those positioned objects.
        expect.soft(harness.host.querySelector('.scan-cleanup-footnote')?.textContent).not.toMatch(/image-only/i);
        expect.soft(text).toMatch(/(?:retain|preserv)[^.]*text|text[^.]*\b(?:retained|preserved)\b/i);
        expect.soft(text).toMatch(/annotation/i);
        expect(text).toMatch(/dewarp|non.affine/i);
    });

    it('retires the captured run when the workspace source changes during final preview preparation', async () => {
        vi.useFakeTimers();
        const capabilityModule = await import('@app/utils/getScanCleanupCapability');
        const finalPreview = Promise.withResolvers<IScanCleanupPreviewResult>();
        const finalRequested = Promise.withResolvers<undefined>();
        let emitDetection: (state: TScanCleanupDetectionJobState) => void = () => undefined;
        let job = 0;
        const queued = (jobId: TJobId): TScanCleanupDetectionJobState => ({
            jobId,
            status: 'queued',
            results: [],
            progress: {
                stage: 'detecting',
                completedUnits: 0,
                totalUnits: 2,
                percent: 0,
            },
            updatedAtMs: requireEpochMs(Date.now()),
        });
        const requests: Array<Parameters<IScanCleanupCapability['start']>[0]> = [];
        const capability: IScanCleanupCapability = {
            getSupport: () => FULL_SCAN_CLEANUP_SUPPORT,
            preview: vi.fn(async (request) => {
                if (request.visible && request.layoutDetectionComplete) {
                    finalRequested.resolve(undefined);
                    return finalPreview.promise;
                }
                return spreadPreviewResult(request.pageNumber);
            }),
            cancelPreview: vi.fn(async () => true),
            detectAll: vi.fn<IScanCleanupCapability['detectAll']>(async () => ({
                started: true,
                jobId: requireJobId(`identity-detect-${++job}`),
            })),
            subscribeDetectionJob: vi.fn(async (id) => queued(id)),
            getDetectionJobState: vi.fn(async () => null),
            cancelDetection: vi.fn(async () => true),
            onDetectionJobState: vi.fn((listener) => {
                emitDetection = listener;
                return () => undefined;
            }),
            onPreviewRaw: vi.fn(() => () => undefined),
            onJobState: vi.fn(() => () => undefined),
            onSettingsChanged: vi.fn(() => () => undefined),
            start: vi.fn<IScanCleanupCapability['start']>(async (request) => {
                requests.push(request);
                return {
                    started: false,
                    jobId: requireJobId('identity-rejected-job'),
                    errorCode: 'internal',
                    error: 'probe boundary',
                };
            }),
            cancel: vi.fn(async () => true),
            getJobState: vi.fn(async () => null),
            subscribeJob: vi.fn(async () => null),
            reconnectJob: vi.fn(async () => null),
            pruneGeneratedOutputs: vi.fn(async () => 0),
        };
        const capabilitySpy = vi.spyOn(capabilityModule, 'getScanCleanupCapability').mockReturnValue(capability);
        const actual = await vi.importActual<typeof scanCleanupWorkspaceSessionModule>(
            '@app/modules/scan-cleanup/composables/useScanCleanupWorkspaceSession',
        );
        realWorkspaceSession.create = actual.useScanCleanupWorkspaceSession;
        const source = ref(requireDocumentRef('/docs/identity-A.pdf'));
        const revision = ref('identity-A');
        const harness = mount(
            defineComponent({
                setup: () => () =>
                    h(ScanCleanupWorkspace, {
                        sourcePath: source.value,
                        documentKey: revision.value,
                        documentRevision: revision.value,
                        currentPage: 1,
                        totalPages: 2,
                        toolbarActive: true,
                    }),
            }),
        );
        const session = realWorkspaceSession.value!;
        let running: Promise<void> | undefined;
        try {
            session.settings.values.outputMode = 'grayscale';
            await nextTick();
            await vi.advanceTimersByTimeAsync(250);
            expect(session.preview.resultCurrent.value).toBe(true);
            running = session.run.run();
            await vi.advanceTimersByTimeAsync(0);
            source.value = requireDocumentRef('/docs/identity-B.pdf');
            revision.value = 'identity-B';
            await nextTick();
            emitDetection({
                ...queued(requireJobId('identity-detect-1')),
                status: 'completed',
                results: [1, 2].map((pageNumber) => ({
                    pageNumber: requirePageNumber(pageNumber),
                    classification: 'single-uncut-page',
                    confidence: 0.9,
                    cutterXPx: null,
                    tier1Verdict: 'single-uncut-page',
                    reconciled: false,
                    clusterAgreement: 0,
                    documentPrior: null,
                    pagePlanEvidence: {
                        pageNumber: requirePageNumber(pageNumber),
                        rotationDegrees: 0,
                        layoutClassification: 'single-uncut-page',
                        outputs: {},
                    },
                })),
                progress: {
                    stage: 'detecting',
                    completedUnits: 2,
                    totalUnits: 2,
                    percent: 100,
                    completedPageNumbers: [1, 2],
                },
            });
            await nextTick();
            await vi.advanceTimersByTimeAsync(0);
            expect(requests).toEqual([]);
        } finally {
            finalPreview.resolve(spreadPreviewResult());
            await vi.advanceTimersByTimeAsync(0);
            await running;
            harness.unmount();
            capabilitySpy.mockRestore();
            vi.useRealTimers();
        }
    });

    it('publishes matched-canvas point dimensions for spread and mixed-scale outputs', () => {
        const renderOutput = (output: IScanCleanupPreviewResult['outputs'][number]) => ({
            canvasStyle: {},
            contentRect: output.metadata.contentBox,
            contentStyle: null,
            imageStyle: {},
            marginBoundaryStyle: {},
            metadata: output.metadata,
            pixelSwap: {
                currentUrl: '',
                entering: false,
                incomingUrl: '',
                outgoingUrl: '',
            },
            placement: {
                canvasWidthPx: output.metadata.canvasWidthPx,
                canvasHeightPx: output.metadata.canvasHeightPx,
                contentWidthPx: output.metadata.outputWidthPx,
                contentHeightPx: output.metadata.outputHeightPx,
                left: 0,
                top: 0,
                scaleX: 1,
                scaleY: 1,
            },
            sourceCropStyle: {},
        });
        const spread = spreadPreviewResult();
        spread.outputs = spread.outputs.map((output) => ({
            ...output,
            metadata: {
                ...output.metadata,
                matchedCanvasTargetWidthPoints: 612,
                matchedCanvasTargetHeightPoints: 792,
            },
        }));
        const mixedScale = spreadPreviewResult();
        mixedScale.outputs = [
            {
                ...mixedScale.outputs[0]!,
                metadata: {
                    ...mixedScale.outputs[0]!.metadata,
                    half: 'full',
                    renderDpi: 300,
                    matchedCanvasTargetWidthPoints: 612,
                    matchedCanvasTargetHeightPoints: 792,
                },
            },
        ];

        for (const outputs of [spread.outputs, mixedScale.outputs]) {
            const harness = mount(
                defineComponent(
                    () => () =>
                        h(CleanedCanvas, {
                            activePlacementHalf: null,
                            altByHalf: {},
                            detailUrls: {},
                            matchPageSize: true,
                            outputs: outputs.map(renderOutput),
                        }),
                ),
            );

            expect(
                [...harness.host.querySelectorAll<HTMLElement>('.uniform-canvas')].map((element) => [
                    element.getAttribute('data-matched-canvas-width-points'),
                    element.getAttribute('data-matched-canvas-height-points'),
                ]),
            ).toEqual(outputs.map(() => ['612', '792']));
            harness.unmount();
        }
    });

    it('holds C for original preview and clears the hold on release, blur, and deactivation', async () => {
        const active = ref(true);
        const session = createWorkspaceEntrySession();
        workspaceSession.value = session;
        const harness = mount(
            defineComponent(
                () => () =>
                    h(ScanCleanupWorkspace, {
                        sourcePath: requireDocumentRef('/docs/compare.pdf'),
                        toolbarActive: active.value,
                    }),
            ),
        );
        const original = () => harness.host.querySelector('[role="radio"][aria-label="scanCleanup.preview.original"]');
        const press = (options: KeyboardEventInit = {}, target: EventTarget = window) =>
            target.dispatchEvent(new KeyboardEvent('keydown', {code: 'KeyC', bubbles: true, ...options}));
        const checked = () => original()?.getAttribute('aria-checked');
        expect(checked()).toBe('false');
        for (const options of [{ctrlKey: true}, {metaKey: true}, {altKey: true}, {shiftKey: true}, {repeat: true}, {isComposing: true}]) {
            press(options);
            await nextTick();
            expect(checked()).toBe('false');
        }
        for (const tag of ['input', 'textarea', 'select']) {
            const target = document.createElement(tag);
            harness.host.append(target);
            press({}, target);
            await nextTick();
            expect(checked()).toBe('false');
        }
        for (const role of ['listbox', 'menu', 'combobox', 'dialog']) {
            const container = document.createElement('div');
            container.setAttribute('role', role);
            const target = document.createElement('span');
            container.append(target);
            harness.host.append(container);
            press({}, target);
            await nextTick();
            expect(checked()).toBe('false');
            container.remove();
        }
        press();
        await nextTick();
        expect(checked()).toBe('true');
        expect(session.previewViewMode.value).toBe('cleaned');
        window.dispatchEvent(new KeyboardEvent('keyup', {code: 'KeyC'}));
        await nextTick();
        expect(checked()).toBe('false');
        press();
        window.dispatchEvent(new Event('blur'));
        await nextTick();
        expect(checked()).toBe('false');
        press();
        await nextTick();
        active.value = false;
        await nextTick();
        expect(checked()).toBe('false');
        active.value = true;
        session.settings.preserveOriginalQuality = true;
        await nextTick();
        expect(original()).toBeNull();
        press();
        await nextTick();
        session.settings.preserveOriginalQuality = false;
        await nextTick();
        expect(checked()).toBe('false');
    });

    it('places zone controls outside the surface only while editing', () => {
        const inactive = mountPreviewZoomHarness();
        expect(inactive.host.querySelector('.zone-editor-controls')).toBeNull();
        const active = mountPreviewZoomHarness({zoneEditing: true});
        const controls = active.host.querySelector('.zone-editor-controls');
        expect(controls).not.toBeNull();
        expect(controls?.closest('.preview-surface')).toBeNull();
    });

    it('closes the Zone Editor for Check crop and focuses the content box once it appears', async () => {
        const result = spreadPreviewResult();
        for (const output of result.outputs) {
            output.metadata.contentBox = {xPx: 10, yPx: 20, widthPx: 400, heightPx: 700};
        }
        const zoneEditing = ref(true);
        const harness = mountPreviewZoomHarness({result, viewMode: 'original', zoneEditingRef: zoneEditing});
        await nextTick();
        await nextTick();
        expect(harness.host.querySelector('.content-overlay')).toBeNull();

        harness.pane.value?.focusContentBox('right');
        await nextTick();
        await nextTick();

        expect(zoneEditing.value).toBe(false);
        expect(harness.viewMode.value).toBe('cleaned');
        expect(document.activeElement?.classList.contains('content-overlay')).toBe(true);
    });

    it('prioritizes the mixed-output notice and shows the selected layer inline', async () => {
        const outputMode = ref<'color' | 'mixed'>('color');
        const layer = ref<'painter2' | null>(null);
        const harness = mount(
            defineComponent(
                () => () =>
                    h(ZoneEditorControls, {
                        outputMode: outputMode.value,
                        selectedLayer: layer.value,
                        zoneCount: 0,
                        zoneKind: 'picture',
                    }),
            ),
        );
        expect(harness.host.textContent).toContain('scanCleanup.zones.mixedNote');
        expect(harness.host.textContent).not.toContain('scanCleanup.zones.emptyHint');
        outputMode.value = 'mixed';
        layer.value = 'painter2';
        await nextTick();
        expect(harness.host.textContent).toContain('scanCleanup.zones.emptyHint');
        expect(harness.host.querySelector('.zone-editor-controls .zone-editor-layer')).not.toBeNull();
    });

    it('drives workspace activity from tab visibility without changing source identity', async () => {
        const toolbarActive = ref(true);
        const sourceSha256 = 'a'.repeat(64);
        workspaceSession.value = createWorkspaceEntrySession();
        mount(
            defineComponent(
                () => () =>
                    h(ScanCleanupWorkspace, {
                        sourcePath: requireDocumentRef('/docs/visible-scan.pdf'),
                        documentRevision: 'revision-7',
                        sourceSha256,
                        toolbarActive: toolbarActive.value,
                    }),
            ),
        );

        expect(workspaceSessionOptions.value?.active?.()).toBe(true);
        expect(workspaceSessionOptions.value?.sourcePath?.()).toBe('/docs/visible-scan.pdf');
        expect(workspaceSessionOptions.value?.documentRevision?.()).toBe('revision-7');
        expect(workspaceSessionOptions.value?.sourceSha256?.()).toBe(sourceSha256);

        toolbarActive.value = false;
        await nextTick();

        expect(workspaceSessionOptions.value?.active?.()).toBe(false);
        expect(workspaceSessionOptions.value?.sourcePath?.()).toBe('/docs/visible-scan.pdf');
        expect(workspaceSessionOptions.value?.documentRevision?.()).toBe('revision-7');
        expect(workspaceSessionOptions.value?.sourceSha256?.()).toBe(sourceSha256);

        toolbarActive.value = true;
        await nextTick();
        expect(workspaceSessionOptions.value?.active?.()).toBe(true);
        expect(workspaceSessionOptions.value?.sourceSha256?.()).toBe(sourceSha256);
    });

    it('tells a failed settings load in a toast whose Retry reaches the document settings owner', async () => {
        const retry = vi.fn();
        const failure = {
            ...captureFailureForPresentation({
                code: 'RENDERER_SCAN_CLEANUP_OPERATION_FAILED',
                local: {
                    source: 'scan-cleanup',
                    message: 'Settings read failed',
                },
            }),
            title: 'Settings read failed',
            actions: [
                {
                    label: 'Retry',
                    onClick: retry,
                },
            ],
        };
        workspaceSession.value = createWorkspaceEntrySession({documentSettingsLoadFailure: ref(failure)});
        const toolbarActive = ref(false);
        const harness = mount(
            defineComponent(
                () => () =>
                    h(ScanCleanupWorkspace, {
                        sourcePath: requireDocumentRef('/docs/settings-failure.pdf'),
                        totalPages: 3,
                        toolbarActive: toolbarActive.value,
                    }),
            ),
        );
        await nextTick();
        // A workspace in a background tab waits until it is on screen.
        expect(toastAdd).not.toHaveBeenCalled();
        toolbarActive.value = true;
        await nextTick();
        expect(harness.host.textContent).not.toContain('Settings read failed');
        expect(toastAdd).toHaveBeenCalledOnce();
        const toast = toastAdd.mock.calls[0]?.[0] as {
            title: string;
            actions: IFailureToastAction[];
        };
        expect(toast.title).toBe('Settings read failed');
        toast.actions.find((action) => action.label === 'Retry')?.onClick();
        expect(retry).toHaveBeenCalledOnce();
    });

    it('renders automatic, manual, and mixed auto-value states and emits reset only from the manual chip', async () => {
        const state = ref<'auto' | 'manual' | 'mixed'>('auto');
        const reset = vi.fn();
        const harness = mount(
            defineComponent(
                () => () =>
                    h(ScanCleanupAutoValueRow, {
                        label: 'Deskew angle',
                        state: state.value,
                        valueText: '+1.4°',
                        hint: 'Detected angle: 1.2°',
                        onReset: reset,
                    }),
            ),
        );

        expect(harness.host.querySelector('[data-auto-value-state="auto"]')?.textContent?.trim()).toBe('Automatic');
        expect(harness.host.querySelector('.scan-cleanup-auto-value-reset')).toBeNull();
        expect(harness.host.textContent).not.toContain('Detected angle: 1.2°');

        state.value = 'manual';
        await nextTick();
        expect(harness.host.querySelector('[data-auto-value-state="manual"]')?.textContent).toContain('+1.4°');
        harness.host.querySelector<HTMLButtonElement>('.scan-cleanup-auto-value-reset')?.click();
        expect(reset).toHaveBeenCalledOnce();

        state.value = 'mixed';
        await nextTick();
        expect(harness.host.querySelector('[data-auto-value-state="mixed"]')?.textContent?.trim()).toBe('Mixed');
        expect(harness.host.querySelector('.scan-cleanup-auto-value-reset')).toBeNull();
    });

    it('shows persisted document mixed output as Auto without writing and exposes Auto/B&W/Gray/Color labels', async () => {
        const previousIndexedDb = globalThis.indexedDB;
        onTestFinished(() => {
            vi.stubGlobal('indexedDB', previousIndexedDb);
        });
        localStorage.setItem(
            'evb.scanCleanup.documentOverrides.v1',
            JSON.stringify({
                'document-mixed': {
                    outputMode: 'mixed',
                    updatedAt: 1,
                },
            }),
        );
        const original = localStorage.getItem('evb.scanCleanup.documentOverrides.v1');
        const setItem = vi.spyOn(Storage.prototype, 'setItem');
        let documentSettings: ReturnType<typeof useScanCleanupDocumentSettings> | undefined;
        mount(
            defineComponent({
                setup: () => {
                    documentSettings = useScanCleanupDocumentSettings({
                        documentLifecycleKey: computed(() => 'lifecycle-mixed'),
                        preferenceDocumentKey: computed(() => 'document-mixed'),
                    });
                    return () => h('div');
                },
            }),
        );

        expect(documentSettings?.values.outputMode).toBe('auto');
        expect(documentSettings?.outputItems.value.map((item) => [item.value, item.label, item.fullLabel])).toEqual([
            ['auto', 'scanCleanup.output.autoShort', 'scanCleanup.output.autoDescription'],
            ['bw', 'scanCleanup.output.bwShort', 'Black and white'],
            ['grayscale', 'scanCleanup.output.grayscaleShort', 'Grayscale'],
            ['color', 'scanCleanup.output.colorShort', 'Color'],
        ]);
        await expect.poll(() => documentSettings?.documentSettingsReady.value).toBe(true);
        expect(documentSettings?.values.outputMode).toBe('auto');
        await flushScanCleanupDocumentPreferencesStore();
        expect(setItem.mock.calls.filter(([key]) => key === 'evb.scanCleanup.documentOverrides.v1')).toEqual([]);
        expect(localStorage.getItem('evb.scanCleanup.documentOverrides.v1')).toBe(original);
    });

    it('applies mixed output only to the current page from the zone editor', async () => {
        const updatePageOverride = vi.fn();
        const settings = reactive({
            preserveOriginalQuality: true,
            layoutMode: 'auto' as const,
            outputMode: 'color' as const,
            readingOrder: 'ltr' as const,
            thickness: 0,
            crop: false,
            matchPageSize: true,
            pageAlignment: 'top-center' as const,
            marginsMm: {
                leftMm: 0,
                topMm: 0,
                rightMm: 0,
                bottomMm: 0,
            },
            despeckle: false,
            skipBlankPages: false,
            pageOverrides: {},
        });
        workspaceSession.value = createWorkspaceEntrySession({
            currentPageOverride: ref(createScanCleanupPageOverride()),
            detectionPending: ref(false),
            previewLoading: ref(false),
            previewResult: shallowRef(spreadPreviewResult(2)),
            previewTotalPages: ref(3),
            selectionLeader: ref(2),
            selectedPages: ref(new Set([2])),
            settings,
            updatePageOverride,
        });
        const harness = mount(
            defineComponent(
                () => () =>
                    h(ScanCleanupWorkspace, {
                        sourcePath: null,
                        totalPages: 3,
                    }),
            ),
        );

        harness.host.querySelector<HTMLButtonElement>('.preview-header [aria-label="Edit picture and fill zones"]')?.click();
        await nextTick();
        const useMixed = Array.from(harness.host.querySelectorAll<HTMLButtonElement>('button')).find(
            (button) => button.textContent?.trim() === 'Use mixed output',
        );
        expect(useMixed).not.toBeUndefined();
        useMixed?.click();

        expect(settings.preserveOriginalQuality).toBe(false);
        expect(settings.outputMode).toBe('color');
        expect(updatePageOverride).toHaveBeenCalledWith(2, expect.objectContaining({outputModeOverride: 'mixed'}));
    });

    it('reserves only the counter width in the run meter while a run waits for detection', () => {
        // Regression: the meter's count slot was sized to the whole pre-analysis
        // sentence, which overflowed the meter and ellipsized the step name
        // although the visible line is short.
        workspaceSession.value = createWorkspaceEntrySession({
            detectionPending: ref(true),
            detectionProgress: ref({
                completedUnits: 1,
                totalUnits: 158,
            }),
            detectionJobProgress: ref({
                stage: 'detecting',
                completedUnits: 1,
                totalUnits: 158,
                percent: 1,
            }),
            isRunning: ref(true),
            waitingForDetection: computed(() => true),
        });
        const harness = mount(
            defineComponent(
                () => () =>
                    h(ScanCleanupWorkspace, {
                        sourcePath: null,
                        totalPages: 158,
                    }),
            ),
        );
        const meter = harness.host.querySelector(SCAN_CLEANUP_RUN_METER_SELECTOR);
        const count = meter?.querySelector('.scan-cleanup-activity-count');

        expect(meter?.querySelector('.scan-cleanup-activity-detail')?.textContent).toBe('Detecting page layout');
        expect(meter?.querySelector('.scan-cleanup-activity-queued')?.textContent).toContain('Cleanup queued');
        expect(count?.querySelector('.scan-cleanup-stable-width-value')?.textContent).toBe('1 of 158 pages');
        expect(count?.querySelector('.scan-cleanup-stable-width-sizer')?.textContent).toBe('158 of 158 pages');
    });

    it('shows detected blank pages under the sidebar setting without changing the default', async () => {
        const blankPageCount = ref(2);
        const settings = reactive({
            preserveOriginalQuality: false,
            layoutMode: 'auto',
            outputMode: 'color',
            readingOrder: 'ltr',
            thickness: 0,
            crop: false,
            matchPageSize: true,
            pageAlignment: 'top-center',
            marginsMm: {
                leftMm: 0,
                topMm: 0,
                rightMm: 0,
                bottomMm: 0,
            },
            despeckle: false,
            skipBlankPages: false,
            pageOverrides: {},
        });
        workspaceSession.value = createWorkspaceEntrySession({
            blankPageCount,
            detectionPending: ref(false),
            settings,
        });

        const harness = mount(
            defineComponent(
                () => () =>
                    h(ScanCleanupWorkspace, {
                        sourcePath: requireDocumentRef('/docs/scanned.pdf'),
                        documentKey: 'document-a',
                        currentPage: 1,
                        totalPages: 2,
                    }),
            ),
        );
        await nextTick();

        const hint = harness.host.querySelector('.scan-cleanup-inline-note');
        expect(hint?.textContent).toContain('2 pages look blank');
        expect(harness.host.querySelector('.scan-cleanup-blank-hint')).toBeNull();
        expect(settings.skipBlankPages).toBe(false);

        settings.skipBlankPages = true;
        await nextTick();
        expect(settings.skipBlankPages).toBe(true);
        expect(harness.host.querySelector('.scan-cleanup-inline-note')?.textContent).toContain('2 pages look blank');
    });

    it('keeps a native page frame visible through the real workspace debounce state while metrics resolve', async () => {
        const source: IDocumentPageSource = {
            ...previewPageSource(1000, 800),
            pageCount: 2,
            getPageMetrics: vi.fn(() => new Promise<never>(() => undefined)),
        };
        workspaceSession.value = createWorkspaceEntrySession();

        const harness = mount(
            defineComponent(
                () => () =>
                    h(ScanCleanupWorkspace, {
                        sourcePath: requireDocumentRef('/docs/scanned.pdf'),
                        currentPage: 1,
                        totalPages: 2,
                        pageSource: source,
                        pageSourcePending: false,
                    }),
            ),
        );
        await nextTick();

        const skeleton = harness.host.querySelector<HTMLElement>('.preview-skeleton-page');
        expect(skeleton?.tagName).toBe('DIV');
        expect(skeleton?.style.height).toContain('--app-scan-preview-skeleton-height');
        expect(skeleton?.style.aspectRatio).not.toBe('');
        expect(harness.host.querySelector('.preview-viewport-caption')?.textContent).toBe('Building cleanup preview…');
    });

    it('relocates the collapsed scan-cleanup and OCR actions into overflow and activates them', async () => {
        const workspaceOpen = ref(false);
        const ocrOpen = ref(false);
        const assistantOpen = ref(false);
        const collapseTier = ref(1);
        const scanCleanupDisabled = ref(false);
        const scanCleanupRunning = ref(false);
        const harness = mount(
            defineComponent(
                () => () =>
                    h('div', [
                        h(ToolbarOverflowMenu, {
                            open: true,
                            collapseTier: collapseTier.value,
                            hasPdf: true,
                            canToggleSidebar: true,
                            scanCleanupDisabled: scanCleanupDisabled.value,
                            scanCleanupRunning: scanCleanupRunning.value,
                            scanCleanupLabel: scanCleanupRunning.value ? 'Scan cleanup running, 0 of 2' : 'Scan cleanup',
                            canUseAssistant: true,
                            assistantAvailable: true,
                            assistantOpen: assistantOpen.value,
                            assistantLabel: 'Assistant',
                            showSidebar: false,
                            dragMode: false,
                            continuousScroll: false,
                            viewMode: 'single',
                            isDjvuMode: false,
                            isFitWidthActive: false,
                            isFitHeightActive: false,
                            isCapturingRegion: false,
                            isCropSelecting: false,
                            isPlacingPageNote: false,
                            documentBusy: false,
                            triggerIcon: 'i-ph-dots-three',
                            onOpenScanCleanup: () => {
                                workspaceOpen.value = true;
                            },
                            onOpenOcr: () => {
                                ocrOpen.value = true;
                            },
                            onToggleAssistant: () => {
                                assistantOpen.value = !assistantOpen.value;
                            },
                        }),
                        workspaceOpen.value ? h('div', {'data-scan-cleanup-workspace': ''}) : null,
                        ocrOpen.value ? h('div', {'data-ocr-popup': ''}) : null,
                    ]),
            ),
        );

        const menuItems = () => Array.from(harness.host.querySelectorAll<HTMLButtonElement>('[role="menuitem"]'));
        const scanCleanupItem = menuItems().find((item) => item.textContent?.includes('Scan cleanup'));
        const ocrItem = menuItems().find((item) => item.textContent?.includes('ocr.button'));
        expect(scanCleanupItem).not.toBeUndefined();
        expect(scanCleanupItem?.querySelector('.overflow-menu-scan-cleanup-icon')).not.toBeNull();
        expect(ocrItem).not.toBeUndefined();

        scanCleanupItem?.click();
        await nextTick();
        expect(harness.host.querySelector('[data-scan-cleanup-workspace]')).not.toBeNull();

        scanCleanupRunning.value = true;
        scanCleanupDisabled.value = true;
        await nextTick();
        const runningItem = menuItems().find((item) => item.textContent?.includes('Scan cleanup running'));
        expect(runningItem?.classList.contains('is-active')).toBe(true);
        expect(runningItem?.disabled).toBe(true);
        expect(runningItem?.querySelector('.overflow-menu-running-dot')).not.toBeNull();

        menuItems()
            .find((item) => item.textContent?.includes('ocr.button'))
            ?.click();
        await nextTick();
        expect(harness.host.querySelector('[data-ocr-popup]')).not.toBeNull();

        collapseTier.value = 8;
        scanCleanupDisabled.value = false;
        await nextTick();
        const assistantItem = menuItems().find((item) => item.textContent?.includes('Assistant'));
        expect(assistantItem).not.toBeUndefined();
        assistantItem?.click();
        await nextTick();
        expect(assistantOpen.value).toBe(true);
    });

    it('restores the saved cleanup page and Original mode when the reader is on another page', async () => {
        const {useScanCleanupWorkspaceSession} = await vi.importActual<typeof scanCleanupWorkspaceSessionModule>(
            '@app/modules/scan-cleanup/composables/useScanCleanupWorkspaceSession',
        );
        realWorkspaceSession.create = useScanCleanupWorkspaceSession;
        const restoredState = ref<IScanCleanupTabSessionState>({
            ownerId: 'restored-cleanup-owner',
            previewPage: 31,
            previewViewMode: 'original',
        });
        let emittedState: IScanCleanupTabSessionState | undefined;
        mount(
            defineComponent(
                () => () =>
                    h(ScanCleanupWorkspace, {
                        sourcePath: requireDocumentRef('/docs/restored-cleanup-page.pdf'),
                        documentKey: 'restored-cleanup-page',
                        currentPage: 37,
                        totalPages: 100,
                        sessionState: restoredState.value,
                        'onUpdate:sessionState': (state: IScanCleanupTabSessionState) => {
                            emittedState = state;
                            restoredState.value = state;
                        },
                    }),
            ),
        );
        await nextTick();

        expect(emittedState).toMatchObject({
            previewPage: 31,
            previewViewMode: 'original',
        });
    });

    it('round-trips the toolbar surface command through Done while Escape keeps the workspace open', async () => {
        const updateScopePlacement = vi.fn();
        const detectAllPages = vi.fn();
        const cancelDetection = vi.fn();
        const isDetecting = ref(false);
        const detectionProgress = ref({
            completedUnits: 0,
            totalUnits: 12,
        });
        const detectionJobProgress = ref<TScanCleanupProgress>({
            stage: 'detecting',
            completedUnits: 0,
            totalUnits: 12,
            percent: 0,
        });
        const selectedPages = ref<ReadonlySet<number>>(new Set([7]));
        const previewPage = ref(7);
        const viewMode = ref<'original' | 'cleaned'>('cleaned');
        const saveViewState = () =>
            workspaceSessionOptions.value?.saveViewState?.({
                ownerId: 'component-test-owner',
                previewPage: previewPage.value,
                previewViewMode: viewMode.value,
            });
        const previewViewMode = computed({
            get: () => viewMode.value,
            set: (mode: 'original' | 'cleaned') => {
                viewMode.value = mode;
                saveViewState();
            },
        });
        const isRunning = ref(false);
        const jobProgress = ref({
            percent: 0,
            completedUnits: 0,
            totalUnits: 12,
        });
        workspaceSession.value = {
            ownerId: 'component-test-owner',
            alignmentItems: ref([
                {
                    value: 'bottom-right',
                    icon: 'i-ph-arrow-down-right',
                    label: 'Place at bottom right',
                },
            ]),
            cancel: vi.fn(),
            cancelDetection,
            cancelRequested: ref(false),
            canDetectAll: ref(true),
            canRun: ref(false),
            currentPageOverride: ref({
                manualSplit: null,
                manualContentBoxes: {},
                placementOverrides: {},
            }),
            currentPlacementAlignment: ref('top-center'),
            handleThicknessInput: vi.fn(),
            detectAllPages,
            detectionCancelRequested: ref(false),
            detectionError: ref(''),
            detectionPending: isDetecting,
            detectionProgress,
            detectionJobProgress,
            inlineError: ref(''),
            isDetecting,
            isRunning,
            jobProgress,
            layoutItems: ref([
                {
                    value: 'auto',
                    label: 'Detect automatically',
                },
                {
                    value: 'force-single',
                    label: 'Force single pages',
                },
                {
                    value: 'force-two-page',
                    label: 'Force two-page spreads',
                },
            ]),
            navigatePreview: (delta: number) => {
                previewPage.value += delta;
                selectedPages.value = new Set([previewPage.value]);
                saveViewState();
            },
            outputEstimate: ref(''),
            outputItems: ref([
                {
                    value: 'auto',
                    label: 'Auto',
                    fullLabel: 'Auto — recommended per page',
                },
                {
                    value: 'bw',
                    label: 'B&W',
                    fullLabel: 'Black and white',
                },
                {
                    value: 'grayscale',
                    label: 'Gray',
                    fullLabel: 'Grayscale',
                },
                {
                    value: 'color',
                    label: 'Color',
                    fullLabel: 'Color',
                },
            ]),
            authoritativeLayoutByPage: reactive(new Map()),
            detectedLayoutConfidenceByPage: reactive(new Map()),
            previewError: ref(''),
            previewLoading: ref(false),
            previewPage,
            processedPages: ref(new Set()),
            previewResult: ref(null),
            previewTotalPages: ref(12),
            previewViewMode,
            readingOrderItems: ref([]),
            resetPageOverrides: vi.fn(),
            retryPreview: vi.fn(),
            run: vi.fn(),
            runLabel: ref('Clean up'),
            selectedPages,
            selectionLeader: previewPage,
            selectPage: vi.fn(),
            settings: reactive({
                preserveOriginalQuality: false,
                layoutMode: 'auto',
                outputMode: 'color',
                readingOrder: 'ltr',
                thickness: 0,
                crop: false,
                matchPageSize: true,
                pageAlignment: 'top-center',
                marginsMm: {
                    leftMm: 0,
                    topMm: 0,
                    rightMm: 0,
                    bottomMm: 0,
                },
                despeckle: false,
                skipBlankPages: false,
                pageOverrides: {},
            }),
            updateCurrentManualSplit: vi.fn(),
            updateCurrentManualContentBox: vi.fn(),
            updateCurrentPlacement: vi.fn(),
            updateScopePlacement,
            updatePageOverride: vi.fn(),
        };
        const readerState = {
            surfaceMode: ref<'reader' | 'scan-cleanup'>('reader'),
            viewport: {
                page: 37,
                zoom: 1.75,
            },
        };
        const retainedViewport = readerState.viewport;
        const cleanupSession = ref<IScanCleanupTabSessionState>({
            ownerId: 'cleanup-owner',
            previewPage: 31,
            previewViewMode: 'original',
        });
        const harness = mount(
            defineComponent(
                () => () =>
                    h('div', [
                        h('button', {
                            'data-toolbar-scan-cleanup': '',
                            onClick: () => {
                                readerState.surfaceMode.value = 'scan-cleanup';
                            },
                        }),
                        h('div', {
                            'data-reader': '',
                            style: {display: readerState.surfaceMode.value === 'reader' ? '' : 'none'},
                        }),
                        readerState.surfaceMode.value === 'scan-cleanup'
                            ? h(ScanCleanupWorkspace, {
                                  sourcePath: requireDocumentRef('/docs/book.pdf'),
                                  currentPage: readerState.viewport.page,
                                  totalPages: 100,
                                  sessionState: cleanupSession.value,
                                  'onUpdate:sessionState': (state: IScanCleanupTabSessionState) => {
                                      cleanupSession.value = state;
                                  },
                                  onDone: () => {
                                      readerState.surfaceMode.value = 'reader';
                                  },
                              })
                            : null,
                    ]),
            ),
        );

        harness.host.querySelector<HTMLButtonElement>('[data-toolbar-scan-cleanup]')?.click();
        await nextTick();
        expect(readerState.surfaceMode.value).toBe('scan-cleanup');
        expect(harness.host.querySelector('.scan-cleanup-surface')).not.toBeNull();
        expect(harness.host.querySelector<HTMLElement>('[data-reader]')?.style.display).toBe('none');
        const outputSelect = harness.host.querySelector<HTMLSelectElement>('[data-document-output]')!;
        expect(outputSelect).not.toBeNull();
        outputSelect.value = 'original';
        outputSelect.dispatchEvent(new Event('change', {bubbles: true}));
        await nextTick();
        expect(harness.host.textContent).toContain('Raster cleanup options are unavailable in this mode.');
        outputSelect.value = 'auto';
        outputSelect.dispatchEvent(new Event('change', {bubbles: true}));
        await nextTick();
        expect(workspaceSessionInitial.value).toEqual({
            page: 31,
            viewMode: 'original',
        });

        const nextPage = harness.host.querySelector<HTMLElement>('.preview-pane')!;
        nextPage.dispatchEvent(new KeyboardEvent('keydown', {key: 'ArrowRight', bubbles: true}));
        await nextTick();
        expect(cleanupSession.value).toEqual({
            ownerId: 'component-test-owner',
            previewPage: 8,
            previewViewMode: 'cleaned',
        });
        nextPage.dispatchEvent(new KeyboardEvent('keydown', {key: 'ArrowRight', bubbles: true}));
        previewViewMode.value = 'original';
        await nextTick();
        expect(cleanupSession.value).toEqual({
            ownerId: 'component-test-owner',
            previewPage: 9,
            previewViewMode: 'original',
        });

        const detectButton = harness.host.querySelector<HTMLButtonElement>('.scan-thumbnail-redetect');
        expect(detectButton?.disabled).toBe(false);
        detectButton?.click();
        expect(detectAllPages).toHaveBeenCalledOnce();
        isDetecting.value = true;
        detectionProgress.value = {
            completedUnits: 2,
            totalUnits: 12,
        };
        await nextTick();
        expect(harness.host.querySelector('.scan-cleanup-toolbar')?.textContent).toContain('2 of 12 pages');
        const cancelDetectionButton = Array.from(harness.host.querySelectorAll<HTMLButtonElement>('button')).find(
            (button) => button.getAttribute('aria-label') === 'Stop detecting pages — pages already detected keep their results',
        );
        cancelDetectionButton?.click();
        expect(cancelDetection).toHaveBeenCalledOnce();
        isDetecting.value = false;
        await nextTick();

        harness.host.querySelector<HTMLButtonElement>('[aria-label="Place at bottom right"]')?.click();
        expect(updateScopePlacement).toHaveBeenCalledWith('bottom-right');

        isRunning.value = true;
        jobProgress.value = {
            percent: 25,
            completedUnits: 3,
            totalUnits: 12,
        };
        await nextTick();
        expect(harness.host.querySelector('.scan-cleanup-toolbar')?.textContent).toContain('Cleaning pages');
        expect(harness.host.querySelector('.scan-cleanup-toolbar')?.textContent).toContain('3 of 12 pages');
        expect(harness.host.querySelector(SCAN_CLEANUP_RUN_METER_SELECTOR)).not.toBeNull();
        expect(harness.host.querySelector('.scan-cleanup-header')).toBeNull();
        expect(harness.host.querySelector('.scan-cleanup-footer')).toBeNull();
        expect(harness.host.querySelector('.scan-cleanup-progress-overlay')).toBeNull();
        expect(harness.host.querySelector('.scan-cleanup-preview-hero')).not.toBeNull();

        const doneButton = Array.from(harness.host.querySelectorAll('button')).find((button) => button.textContent?.trim() === 'Back');
        doneButton?.click();
        await nextTick();
        expect(readerState.surfaceMode.value).toBe('reader');
        expect(harness.host.querySelector('.scan-cleanup-surface')).toBeNull();
        expect(readerState.viewport).toBe(retainedViewport);
        expect(readerState.viewport).toEqual({
            page: 37,
            zoom: 1.75,
        });

        selectedPages.value = new Set();
        harness.host.querySelector<HTMLButtonElement>('[data-toolbar-scan-cleanup]')?.click();
        await nextTick();
        expect(workspaceSessionInitial.value).toEqual({
            page: 9,
            viewMode: 'original',
        });
        expect(harness.host.querySelector('[role="tablist"]')).toBeNull();
        expect(harness.host.querySelector('[role="radiogroup"][aria-label="Settings"]')).not.toBeNull();
        expect(harness.host.querySelector('[data-settings-scope="selected"]')).toBeNull();
        window.dispatchEvent(
            new KeyboardEvent('keydown', {
                key: 'Escape',
                cancelable: true,
            }),
        );
        await nextTick();
        expect(readerState.surfaceMode.value).toBe('scan-cleanup');
        expect(harness.host.querySelector('.scan-cleanup-surface')).not.toBeNull();
        expect(readerState.viewport).toBe(retainedViewport);

        const reopenedDoneButton = Array.from(harness.host.querySelectorAll('button')).find(
            (button) => button.textContent?.trim() === 'Back',
        );
        reopenedDoneButton?.click();
        await nextTick();
        expect(readerState.surfaceMode.value).toBe('reader');
    });

    it('renders review, detection, and cleanup activity in the toolbar', async () => {
        const state = reactive({
            detecting: false,
            running: false,
        });
        const cleaning = shallowRef(
            runActivity({
                completedUnits: 51,
                percent: 42,
            }),
        );
        const harness = mount(
            defineComponent(
                () => () =>
                    h(
                        ScanCleanupToolbar,
                        toolbarProps({
                            activity: state.running ? cleaning.value : state.detecting ? analysisActivity(17, 120) : null,
                            canDetectAll: !state.detecting,
                            isDetecting: state.detecting,
                            isRunning: state.running,
                            outputEstimate: '120 source pages → about 145 output pages',
                        }),
                    ),
            ),
        );
        expect(harness.host.querySelector('.scan-cleanup-toolbar-status-slot')?.textContent).toContain(
            '120 source pages → about 145 output pages',
        );

        state.detecting = true;
        await nextTick();
        const analysis = harness.host.querySelector('.scan-cleanup-activity');
        expect(analysis?.textContent).toContain('Detecting page layout');
        expect(analysis?.querySelector(SCAN_CLEANUP_TOOLBAR_COUNT_SELECTOR)?.textContent).toContain('17 of 120 pages');
        // Analysis on its own is not a run.
        expect(harness.host.querySelector(SCAN_CLEANUP_RUN_METER_SELECTOR)).toBeNull();

        state.detecting = false;
        state.running = true;
        await nextTick();
        const meter = harness.host.querySelector(SCAN_CLEANUP_RUN_METER_SELECTOR);
        expect(meter?.querySelector('.scan-cleanup-activity-detail')?.textContent).toBe('Cleaning pages');
        expect(meter?.querySelector('.scan-cleanup-activity-queued')).toBeNull();
        expect(meter?.textContent).toContain('51 of 120 pages');
        expect(meter?.textContent).not.toContain('42%');
        const progressbar = meter?.querySelector('[role="progressbar"]');
        expect(progressbar?.getAttribute('aria-valuenow')).toBe('43');
        expect(progressbar?.getAttribute('aria-valuetext')).toContain('Cleaning pages');
        // One bar for the run, filled with the pages the count names.
        expect(meter?.querySelectorAll('.scan-cleanup-activity-fill')).toHaveLength(1);
        expect(meter?.querySelector<HTMLElement>('.scan-cleanup-activity-fill')?.style.width).toBe('42.5%');
        expect(meter?.querySelector('.scan-cleanup-activity-count .scan-cleanup-stable-width-sizer')?.textContent).toBe('120 of 120 pages');
        expect(harness.host.querySelector('.scan-cleanup-toolbar-status-slot')).toBeNull();
        expect(harness.host.querySelectorAll(SCAN_CLEANUP_TOOLBAR_PRIMARY_ACTION_SELECTOR)).toHaveLength(1);
        cleaning.value = runActivity({
            completedUnits: 60,
            percent: 50,
            etaSeconds: 200,
        });
        await nextTick();
        expect(meter?.textContent).toContain('about 4 min left');
    });

    it('disables cancellation during the commit window and explains why', () => {
        const harness = mount(
            defineComponent(
                () => () =>
                    h(
                        ScanCleanupToolbar,
                        toolbarProps({
                            activity: runActivity(
                                {
                                    stage: 'assembling',
                                    completedUnits: 120,
                                    percent: 100,
                                },
                                {committing: true},
                            ),
                            canDetectAll: true,
                            canRun: false,
                            cancelStatusText: 'Cleanup is finishing and can no longer be canceled.',
                            finishing: true,
                            isRunning: true,
                        }),
                    ),
            ),
        );

        const button = harness.host.querySelector<HTMLButtonElement>('.scan-cleanup-toolbar-primary-action');
        expect(button?.textContent).toContain('Finishing…');
        expect(button?.disabled).toBe(true);
        expect(harness.host.querySelector(SCAN_CLEANUP_RUN_METER_SELECTOR)?.textContent).toContain(
            'Cleanup is finishing and can no longer be canceled.',
        );
    });

    it('explains a disabled Clean up action in the toolbar status line', async () => {
        const reason = 'Include at least one page to clean up.';
        const canRun = ref(false);
        const harness = mount(
            defineComponent(
                () => () =>
                    h(
                        ScanCleanupToolbar,
                        toolbarProps({
                            canRun: canRun.value,
                            runDisabledReason: reason,
                            outputEstimate: '6 source pages → about 6 output pages',
                        }),
                    ),
            ),
        );

        expect(harness.host.querySelector<HTMLButtonElement>(SCAN_CLEANUP_TOOLBAR_PRIMARY_ACTION_SELECTOR)?.disabled).toBe(true);
        expect(harness.host.querySelector('.scan-cleanup-toolbar-status-slot')?.textContent).toContain(reason);
        expect(harness.host.querySelector('.scan-cleanup-toolbar-status-slot')?.textContent).not.toContain('6 source pages');

        canRun.value = true;
        await nextTick();
        expect(harness.host.querySelector('.scan-cleanup-toolbar-status-slot')?.textContent).not.toContain(reason);
        expect(harness.host.querySelector('.scan-cleanup-toolbar-status-slot')?.textContent).toContain('6 source pages');
    });

    it('prioritizes and dismisses a persisted cleanup failure while detection restarts', () => {
        const dismiss = vi.fn();
        const harness = mount(
            defineComponent(
                () => () =>
                    h(
                        ScanCleanupToolbar,
                        toolbarProps({
                            activity: analysisActivity(1, 392),
                            canDetectAll: true,
                            isDetecting: true,
                            runError: 'Native cleanup failed',
                            onDismissRunError: dismiss,
                        }),
                    ),
            ),
        );

        expect(harness.host.querySelector('[role="alert"]')?.textContent).toContain('Native cleanup failed');
        expect(harness.host.querySelector(SCAN_CLEANUP_TOOLBAR_COUNT_SELECTOR)).toBeNull();
        expect(harness.host.querySelector(SCAN_CLEANUP_TOOLBAR_CANCEL_DETECTION_SELECTOR)).toBeNull();
        harness.host.querySelector<HTMLButtonElement>('.scan-cleanup-toolbar-dismiss-error')?.click();
        expect(dismiss).toHaveBeenCalledOnce();
    });

    it('renders one scope-aware panel and routes all, page, and selected writes to their visible targets', async () => {
        const pageOverrides = reactive<TScanCleanupPageOverrides>({
            '1': createScanCleanupPageOverride({
                layoutOverride: 'single',
                outputModeOverride: 'bw',
                marginsMm: {
                    leftMm: 8,
                    topMm: 8,
                    rightMm: 8,
                    bottomMm: 8,
                },
            }),
            '2': createScanCleanupPageOverride({
                layoutOverride: 'spread',
                outputModeOverride: 'color',
            }),
        });
        const settings = reactive({
            preserveOriginalQuality: false,
            layoutMode: 'force-single' as 'auto' | 'force-single' | 'force-two-page',
            outputMode: 'color' as const,
            readingOrder: 'ltr' as const,
            thickness: 0,
            crop: true,
            matchPageSize: true,
            pageAlignment: 'top-left' as const,
            marginsMm: {
                leftMm: 5,
                topMm: 5,
                rightMm: 5,
                bottomMm: 5,
            },
            despeckle: false,
            skipBlankPages: false,
            pageOverrides,
            pageOverrideDefaults: createScanCleanupPageOverride({rotationDegrees: 90}),
        });
        const resetPageOverrides = vi.fn();
        const documentMarginsLinked = ref(true);
        const selection = useScanCleanupSelection({
            initialPage: 1,
            previewTotalPages: () => 3,
            marginsLinked: documentMarginsLinked,
            settings,
            editDocumentSettings: (_pages, change) => change(),
        });
        selection.selectPage(2, 'toggle', [1, 2, 3]);
        selection.setSettingsTab('document');
        const applyLeaderOverrides = vi.fn(selection.applyLeaderOverrides);
        const updateScopeMargins = vi.fn(selection.updateScopeMargins);
        const resetScopeOverrides = vi.fn(selection.resetPageTabOverrides);
        workspaceSession.value = {
            ownerId: 'component-test-owner',
            documentMarginsLinked,
            setSelectionMarginsLinked: selection.setMarginsLinked,
            alignmentItems: ref([]),
            applyLeaderOverrides,
            cancel: vi.fn(),
            cancelDetection: vi.fn(),
            cancelRequested: ref(false),
            canDetectAll: ref(false),
            canRun: ref(false),
            currentPageOverride: selection.currentPageOverride,
            detectionCancelRequested: ref(false),
            detectionError: ref(''),
            detectionPending: ref(false),
            detectionProgress: ref({
                completedUnits: 0,
                totalUnits: 3,
            }),
            handleThicknessInput: vi.fn(),
            inlineError: ref(''),
            isDetecting: ref(false),
            isRunning: ref(false),
            jobProgress: ref({
                percent: 0,
                completedUnits: 0,
                totalUnits: 3,
            }),
            layoutItems: ref([
                {
                    value: 'auto',
                    label: 'Detect automatically',
                },
                {
                    value: 'force-single',
                    label: 'Force single pages',
                },
                {
                    value: 'force-two-page',
                    label: 'Force two-page spreads',
                },
            ]),
            navigatePreview: vi.fn(),
            outputEstimate: ref(''),
            outputItems: ref([]),
            authoritativeLayoutByPage: reactive(new Map()),
            detectedLayoutConfidenceByPage: reactive(new Map()),
            previewError: ref(''),
            previewLoading: ref(false),
            previewPage: selection.leader,
            previewResult: ref(null),
            previewTotalPages: ref(3),
            previewViewMode: ref('cleaned'),
            readingOrderItems: ref([]),
            resetControlOverride: selection.resetControlOverride,
            resetPageOverrides,
            retryPreview: vi.fn(),
            run: vi.fn(),
            runLabel: ref('Clean up'),
            selectedPages: selection.selectedPages,
            selectionLeader: selection.leader,
            selectPage: selection.selectPage,
            setSettingsTab: selection.setSettingsTab,
            settingsTab: selection.settingsTab,
            resetPageTabOverrides: resetScopeOverrides,
            settings,
            updateCurrentManualContentBox: selection.updateCurrentManualContentBox,
            updateCurrentManualSplit: selection.updateCurrentManualSplit,
            updateCurrentPlacement: selection.updateCurrentPlacement,
            updatePageOverride: selection.updatePageOverride,
            updateScopeLayout: selection.updateScopeLayout,
            updateScopeMargins,
            updateScopePlacement: selection.updateScopePlacement,
            updateScopeOverrides: selection.updateScopeOverrides,
        };
        const harness = mount(
            defineComponent(
                () => () =>
                    h(ScanCleanupWorkspace, {
                        sourcePath: null,
                        totalPages: 3,
                    }),
            ),
        );

        const scopeGroup = harness.host.querySelector('[role="radiogroup"][aria-label="Settings"]');
        expect(scopeGroup).not.toBeNull();
        expect(harness.host.querySelector('[role="tablist"]')).toBeNull();
        expect(harness.host.querySelectorAll('[aria-label="Page layout"]')).toHaveLength(1);
        expect(harness.host.querySelector('[aria-label="Output mode for pages"]')).toBeNull();
        expect(harness.host.querySelector('[data-override-marker]')).toBeNull();
        expect(harness.host.querySelector('.scan-cleanup-apply-page')).toBeNull();

        const layout = harness.host.querySelector<HTMLSelectElement>('[aria-label="Page layout"]')!;
        layout.value = 'force-two-page';
        layout.dispatchEvent(new Event('change', {bubbles: true}));
        await nextTick();
        expect(settings.layoutMode).toBe('force-two-page');
        const documentDefaults = {
            layoutMode: settings.layoutMode,
            outputMode: settings.outputMode,
            pageAlignment: settings.pageAlignment,
        };

        harness.host.querySelector<HTMLButtonElement>('[data-settings-tab="pages"]')?.click();
        await nextTick();
        expect(selection.settingsTab.value).toBe('pages');
        expect(harness.host.textContent).toContain('— Mixed');
        const outputMode = harness.host.querySelector<HTMLSelectElement>('[aria-label="Output mode for pages"]')!;
        const placement = harness.host.querySelector<HTMLElement>('[role="radiogroup"][aria-label="Content placement"]')!;
        expect(outputMode).not.toBeNull();
        expect(placement).not.toBeNull();
        expect(Array.from(outputMode.options).map((option) => option.value)).toEqual([
            'mixed-values',
            'auto',
            'bw',
            'grayscale',
            'color',
            'mixed',
        ]);
        expect(new Set(Array.from(outputMode.options).map((option) => option.value)).size).toBe(outputMode.options.length);
        expect(harness.host.querySelector('[data-override-marker="layout"]')).not.toBeNull();
        expect(harness.host.querySelector('[data-reset-override="layout"]')?.getAttribute('aria-label')).toBe('Reset to document');

        layout.value = 'keep-right';
        layout.dispatchEvent(new Event('change', {bubbles: true}));
        await nextTick();
        expect(getScanCleanupPageOverride(pageOverrides, requirePageNumber(1), undefined).layoutOverride).toBe('keep-right');
        expect(getScanCleanupPageOverride(pageOverrides, requirePageNumber(2), undefined).layoutOverride).toBe('keep-right');
        expect({
            layoutMode: settings.layoutMode,
            outputMode: settings.outputMode,
            pageAlignment: settings.pageAlignment,
        }).toEqual(documentDefaults);
        expect(
            harness.host.querySelector('[aria-label="Page layout"]')?.closest('.scan-cleanup-selection-field')?.textContent,
        ).not.toContain('— Mixed');

        selection.selectPage(2, 'single', [1, 2, 3]);
        await nextTick();
        expect(selection.settingsTab.value).toBe('pages');
        expect(harness.host.querySelector('[data-override-marker="rotation"]')).not.toBeNull();
        harness.host.querySelector<HTMLButtonElement>('[data-reset-override="rotation"]')?.click();
        await nextTick();
        expect(getScanCleanupPageOverride(pageOverrides, requirePageNumber(2), settings.pageOverrideDefaults).rotationDegrees).toBe(90);
        expect(harness.host.querySelector('[data-override-marker="rotation"]')).toBeNull();
        expect(harness.host.querySelector('[aria-label="Output mode for pages"]')).not.toBeNull();
        layout.value = 'keep-left';
        layout.dispatchEvent(new Event('change', {bubbles: true}));
        await nextTick();
        expect(getScanCleanupPageOverride(pageOverrides, requirePageNumber(1), undefined).layoutOverride).toBe('keep-right');
        expect(getScanCleanupPageOverride(pageOverrides, requirePageNumber(2), undefined).layoutOverride).toBe('keep-left');
        settings.preserveOriginalQuality = true;
        await nextTick();
        expect(harness.host.querySelector('[aria-label="Output mode for pages"]')).toBeNull();
        settings.preserveOriginalQuality = false;
        await nextTick();

        harness.host.querySelector<HTMLButtonElement>('[data-margins-link]')!.click();
        await nextTick();
        expect(harness.host.querySelectorAll('[data-margin-side]')).toHaveLength(4);
        const leftMarginField = harness.host.querySelector<HTMLInputElement>('[data-margin-side="leftMm"]')!;
        expect(harness.host.querySelector('[data-override-marker="margins"]')).toBeNull();
        leftMarginField.value = '11';
        leftMarginField.dispatchEvent(new Event('input', {bubbles: true}));
        leftMarginField.dispatchEvent(new Event('change', {bubbles: true}));
        await nextTick();
        expect(updateScopeMargins).toHaveBeenCalledWith('leftMm', 11);
        expect(harness.host.querySelector('[data-override-marker="margins"]')).not.toBeNull();
        const resetMarginsButton = harness.host.querySelector<HTMLButtonElement>('[data-reset-override="margins"]');
        expect(resetMarginsButton?.getAttribute('aria-label')).toBe('Reset to document');
        resetMarginsButton?.click();
        await nextTick();
        expect(getScanCleanupPageOverride(pageOverrides, requirePageNumber(2)).marginsMm).toBeUndefined();
        expect(harness.host.querySelector('[data-override-marker="margins"]')).toBeNull();
        expect(harness.host.querySelector('[data-reset-override="margins"]')).toBeNull();
        expect(harness.host.querySelector<HTMLInputElement>('[data-margin-side="leftMm"]')?.value).toBe('5');

        expect(harness.host.textContent).toContain("Copy this page's settings to…");
        expect(harness.host.querySelector('[role="menu"]')?.textContent).toContain('Copy to');
        Array.from(harness.host.querySelectorAll<HTMLButtonElement>('[role="menuitem"]'))
            .find((item) => item.textContent === 'Every other page')
            ?.click();
        expect(applyLeaderOverrides).toHaveBeenCalledWith('every-other');
        const resetOverridesButton = harness.host.querySelector<HTMLButtonElement>('[data-reset-pages]');
        expect(resetOverridesButton).not.toBeNull();
        resetOverridesButton?.click();
        expect(resetScopeOverrides).toHaveBeenCalledOnce();
        expect(resetPageOverrides).not.toHaveBeenCalled();
        expect(getScanCleanupPageOverride(pageOverrides, requirePageNumber(1), undefined).layoutOverride).toBe('keep-right');
        expect(getScanCleanupPageOverride(pageOverrides, requirePageNumber(2), undefined).layoutOverride).toBe('auto');
        await nextTick();
        expect(harness.host.querySelector('[data-reset-pages]')).toBeNull();
    });

    it('keeps a canceled detection provisional until a later re-detection completes', async () => {
        const terminalStatus = ref<'running' | 'cancelled' | 'completed'>('running');
        const transitionKey = ref('session-1:page-1:user-0');
        const result = shallowRef(spreadPreviewResult());
        const harness = mount(
            defineComponent({
                setup: () => () =>
                    h(ScanCleanupPreviewPane, {
                        result: result.value,
                        resultCurrent: true,
                        resultPresentationKey: transitionKey.value,
                        loading: false,
                        error: '',
                        viewMode: 'cleaned',
                        matchPageSize: true,
                        layoutDetectionComplete: terminalStatus.value === 'completed',
                        alignment: 'top-center',
                        pageNumber: requirePageNumber(1),
                        totalPages: 3,
                        manualSplit: null,
                        readingOrder: 'ltr',
                    }),
            }),
        );
        const caption = () => harness.host.querySelector<HTMLElement>('.preview-viewport-caption');

        // Detection is still running, so the rectangle every page is drawn on
        // can still change — the preview says so instead of relaying out later
        // with no explanation.
        expect(caption()?.dataset.canvasNotice).toBe('provisional');
        expect(caption()?.textContent).toContain('scanCleanup.preview.matchedCanvasProvisional');

        // Cancellation is terminal for the worker but is not completion of the
        // document plan, so it cannot cross the presentation phase edge.
        terminalStatus.value = 'cancelled';
        await nextTick();
        expect(caption()?.dataset.canvasNotice).toBe('provisional');

        // A settings change and its current preview still remain provisional
        // after cancellation.
        transitionKey.value = 'session-1:page-1:user-1';
        const cancelledReplan = structuredClone(result.value);
        cancelledReplan.outputs = cancelledReplan.outputs.map((output) => ({
            ...output,
            metadata: {
                ...output.metadata,
                canvasPolicy: 'intrinsic',
            },
        }));
        result.value = cancelledReplan;
        await nextTick();
        await loadPendingCleanedFrame(harness.host);
        expect(caption()?.dataset.canvasNotice).toBe('provisional');

        // A later genuine re-detection completion can still commit the first
        // settled candidate on that same user transition.
        terminalStatus.value = 'running';
        await nextTick();
        const settledResult = structuredClone(cancelledReplan);
        settledResult.outputs = settledResult.outputs.map((output) => ({
            ...output,
            imageData: new Uint8Array([9]),
        }));
        terminalStatus.value = 'completed';
        result.value = settledResult;
        await nextTick();
        expect(caption()?.dataset.canvasNotice).toBe('provisional');
        await loadPendingCleanedFrame(harness.host);
        expect(caption()?.dataset.canvasNotice).toBe('unavailable');
        expect(caption()?.textContent).toContain('scanCleanup.preview.matchedCanvasUnavailable');

        // Detection settled and the canvas held: nothing to explain, and the
        // caption line stays where it was.
        const userResult = structuredClone(result.value);
        userResult.outputs = userResult.outputs.map((output) => ({
            ...output,
            metadata: {
                ...output.metadata,
                canvasPolicy: 'strict-maximum',
            },
        }));
        result.value = userResult;
        transitionKey.value = 'session-1:page-1:user-2';
        await nextTick();
        await loadPendingCleanedFrame(harness.host);
        expect(caption()?.dataset.canvasNotice).toBe('');
        expect(caption()?.textContent?.trim()).toBe('');
        expect(caption()).not.toBeNull();
    });

    it('shows the delivered margin boundary only while the margin control is active', async () => {
        const showMarginBoundary = ref(false);
        const result = spreadPreviewResult();
        result.outputs = result.outputs.map((output) => ({
            ...output,
            metadata: {
                ...output.metadata,
                appliedMargins: {
                    leftPx: 20,
                    topPx: 30,
                    rightPx: 40,
                    bottomPx: 50,
                },
            },
        }));
        const harness = mount(
            defineComponent({
                setup: () => () =>
                    h(ScanCleanupPreviewPane, {
                        result,
                        loading: false,
                        error: '',
                        viewMode: 'cleaned',
                        matchPageSize: true,
                        alignment: 'top-center',
                        pageNumber: requirePageNumber(1),
                        totalPages: 3,
                        manualSplit: null,
                        readingOrder: 'ltr',
                        showMarginBoundary: showMarginBoundary.value,
                    }),
            }),
        );

        expect(harness.host.querySelector('.margin-boundary-overlay')).toBeNull();
        showMarginBoundary.value = true;
        await nextTick();

        const boundary = harness.host.querySelector<HTMLElement>('.margin-boundary-overlay');
        expect(boundary?.style.left).toBe('4%');
        expect(boundary?.style.top).toBe('3.75%');
        expect(boundary?.style.right).toBe('8%');
        expect(boundary?.style.bottom).toBe('6.25%');
    });

    it('reports when focus enters and leaves the margin controls', () => {
        const marginInteraction = vi.fn();
        const settings = reactive({
            preserveOriginalQuality: false,
            layoutMode: 'auto' as const,
            outputMode: 'bw' as const,
            readingOrder: 'ltr' as const,
            thickness: 0,
            crop: true,
            matchPageSize: true,
            pageAlignment: 'center' as const,
            marginsMm: {
                leftMm: 5,
                topMm: 5,
                rightMm: 5,
                bottomMm: 5,
            },
            despeckle: true,
            skipBlankPages: false,
            pageOverrides: {},
        });
        const harness = mount(
            defineComponent({
                setup: () => () =>
                    h(
                        ScanCleanupSettingsPanel,
                        Object.assign({}, settingsPanelProps(settings, 'all'), {onMarginInteraction: marginInteraction}),
                    ),
            }),
        );
        const control = harness.host.querySelector('.scan-cleanup-margins-control');

        control?.dispatchEvent(new FocusEvent('focusin', {bubbles: true}));
        control?.dispatchEvent(new FocusEvent('focusout', {bubbles: true}));

        expect(marginInteraction).toHaveBeenNthCalledWith(1, true);
        expect(marginInteraction).toHaveBeenNthCalledWith(2, false);
    });

    it('shows a friendly retry state with raw details collapsed', () => {
        const rawError = 'Error: An object could not be cloned.';
        const harness = mount(
            defineComponent({
                setup: () => () =>
                    h(ScanCleanupPreviewPane, {
                        result: null,
                        loading: false,
                        error: rawError,
                        viewMode: 'cleaned',
                        matchPageSize: true,
                        alignment: 'top-center',
                        pageNumber: requirePageNumber(1),
                        totalPages: 3,
                        manualSplit: null,
                        readingOrder: 'ltr',
                    }),
            }),
        );

        const errorState = harness.host.querySelector('.preview-message.is-error');
        expect(harness.host.querySelector('.preview-skeleton-page')).toBeNull();
        expect(errorState?.textContent).toContain("Preview isn't available. You can still run cleanup.");
        expect(errorState?.querySelector('button')?.textContent).toContain('Retry');
        const details = errorState?.querySelector('details');
        expect(details?.hasAttribute('open')).toBe(false);
        expect(details?.querySelector('.preview-error-detail')?.textContent).toBe(rawError);
        expect(
            Array.from(errorState?.children ?? [])
                .filter((child) => child.tagName !== 'DETAILS')
                .some((child) => child.textContent?.includes(rawError)),
        ).toBe(false);
    });

    it('keeps Original renderable and confines a cleaned-preview failure to Cleaned', async () => {
        const viewMode = ref<'original' | 'cleaned'>('original');
        const harness = mount(
            defineComponent({
                setup: () => () =>
                    h(ScanCleanupPreviewPane, {
                        result: null,
                        rawResult: {
                            pageNumber: requirePageNumber(1),
                            totalPages: 3,
                            rawImageData: new Uint8Array([1]),
                            rawWidthPx: 100,
                            rawHeightPx: 150,
                        },
                        loading: false,
                        error: 'invalid cleaned preview metadata',
                        viewMode: viewMode.value,
                        matchPageSize: true,
                        alignment: 'top-center',
                        pageNumber: 1,
                        totalPages: 3,
                        manualSplit: null,
                        readingOrder: 'ltr',
                    }),
            }),
        );

        expect(harness.host.querySelector('[data-testid="scan-cleanup-original-only"]')).not.toBeNull();
        expect(harness.host.querySelector('[role="alert"]')).toBeNull();

        viewMode.value = 'cleaned';
        await nextTick();

        expect(harness.host.querySelector('[data-testid="scan-cleanup-original-only"]')).toBeNull();
        expect(harness.host.querySelector('[role="alert"]')?.textContent).toContain("Preview isn't available. You can still run cleanup.");
    });

    it('replaces a previous page with the requested page topology while navigating', () => {
        const harness = mount(
            defineComponent({
                setup: () => () =>
                    h(ScanCleanupPreviewPane, {
                        result: spreadPreviewResult(1),
                        loading: true,
                        error: '',
                        viewMode: 'cleaned',
                        matchPageSize: true,
                        alignment: 'top-center',
                        pageNumber: 2,
                        totalPages: 3,
                        manualSplit: null,
                        readingOrder: 'ltr',
                    }),
            }),
        );

        expect(harness.host.querySelector('.preview-surface')?.classList.contains('is-stale-page')).toBe(true);
        expect(harness.host.querySelector('.cutter-stage')?.classList.contains('is-stale-content')).toBe(false);
        expect(harness.host.querySelector('.page-loading-overlay')).toBeNull();
        expect(harness.host.querySelector('.preview-viewport-caption')?.textContent).toBe('Building cleanup preview…');
        expect(harness.host.querySelector('.refresh-indicator')).toBeNull();
    });

    it('keeps a pending navigated frame out of geometry edits', async () => {
        const pageNumber = ref(1);
        const result = shallowRef(spreadPreviewResult(1));
        const rawResult = shallowRef(rawPreviewResult(1));
        const resultPresentationKey = ref('document-a:page-1');
        const commit = vi.fn();
        const harness = mount(
            defineComponent({
                setup: () => () =>
                    h(ScanCleanupPreviewPane, {
                        result: result.value,
                        rawResult: rawResult.value,
                        resultCurrent: true,
                        resultPresentationKey: resultPresentationKey.value,
                        loading: false,
                        error: '',
                        viewMode: 'cleaned',
                        matchPageSize: true,
                        alignment: 'top-center',
                        pageNumber: pageNumber.value,
                        totalPages: 3,
                        manualSplit: null,
                        readingOrder: 'ltr',
                        'onUpdate:manualSplit': commit,
                    }),
            }),
        );
        mockPreviewGeometry(harness.host, [domRect(0, 0, 500, 800), domRect(500, 0, 500, 800)]);
        const cutter = harness.host.querySelector<HTMLButtonElement>('.cutter-control')!;
        const capture = mockPointerCapture(cutter);
        cutter.dispatchEvent(
            new PointerEvent('pointerdown', {
                bubbles: true,
                clientX: 600,
                clientY: 400,
                pointerId: 31,
            }),
        );
        expect(capture.hasPointerCapture(31)).toBe(true);

        pageNumber.value = 2;
        result.value = spreadPreviewResult(2);
        rawResult.value = rawPreviewResult(2);
        resultPresentationKey.value = 'document-a:page-2';
        await nextTick();

        expect(harness.host.querySelector('.preview-loading')).not.toBeNull();
        expect(harness.host.querySelector('.drag-overlay-layer')).toBeNull();
        expect(capture.hasPointerCapture(31)).toBe(false);
        expect(harness.host.querySelectorAll('.preview-cleaned-pixel-preload')).toHaveLength(2);

        cutter.dispatchEvent(
            new PointerEvent('pointerup', {
                bubbles: true,
                clientX: 700,
                clientY: 400,
                pointerId: 31,
            }),
        );
        cutter.dispatchEvent(
            new KeyboardEvent('keydown', {
                bubbles: true,
                key: 'ArrowRight',
            }),
        );
        expect(commit).not.toHaveBeenCalled();

        await loadPendingCleanedFrame(harness.host);
        expect(harness.host.querySelector('.drag-overlay-layer')).not.toBeNull();
    });

    it('does not place old geometry controls over a newly displayed raw page', async () => {
        const pageNumber = ref(1);
        const result = shallowRef(spreadPreviewResult(1));
        const rawResult = shallowRef(rawPreviewResult(1));
        const resultPresentationKey = ref('document-a:page-1');
        const viewMode = ref<'original' | 'cleaned'>('original');
        const harness = mount(
            defineComponent({
                setup: () => () =>
                    h(ScanCleanupPreviewPane, {
                        result: result.value,
                        rawResult: rawResult.value,
                        resultCurrent: true,
                        resultPresentationKey: resultPresentationKey.value,
                        loading: false,
                        error: '',
                        viewMode: viewMode.value,
                        matchPageSize: true,
                        alignment: 'top-center',
                        pageNumber: pageNumber.value,
                        totalPages: 3,
                        manualSplit: null,
                        readingOrder: 'ltr',
                    }),
            }),
        );

        pageNumber.value = 2;
        result.value = spreadPreviewResult(2);
        rawResult.value = rawPreviewResult(2);
        resultPresentationKey.value = 'document-a:page-2';
        await nextTick();

        expect(harness.host.querySelector('.raw-preview')).not.toBeNull();
        expect(harness.host.querySelector('.drag-overlay-layer')).toBeNull();
    });

    it('shows a navigated-frame decode error without enabling the old page overlay', async () => {
        const pageNumber = ref(1);
        const result = shallowRef(spreadPreviewResult(1));
        const resultPresentationKey = ref('document-a:page-1');
        const harness = mount(
            defineComponent({
                setup: () => () =>
                    h(ScanCleanupPreviewPane, {
                        result: result.value,
                        resultCurrent: true,
                        resultPresentationKey: resultPresentationKey.value,
                        loading: false,
                        error: '',
                        viewMode: 'cleaned',
                        matchPageSize: true,
                        alignment: 'top-center',
                        pageNumber: pageNumber.value,
                        totalPages: 3,
                        manualSplit: null,
                        readingOrder: 'ltr',
                    }),
            }),
        );

        pageNumber.value = 2;
        result.value = spreadPreviewResult(2);
        resultPresentationKey.value = 'document-a:page-2';
        await nextTick();
        harness.host.querySelector<HTMLImageElement>('.preview-cleaned-pixel-preload')?.dispatchEvent(new Event('error'));
        await nextTick();

        expect(harness.host.querySelector('.preview-empty-layer .preview-message.is-error')).not.toBeNull();
        expect(harness.host.querySelector('.drag-overlay-layer')).toBeNull();
    });

    it('keeps the last rendered frame while the current page topology refreshes', () => {
        const harness = mount(
            defineComponent({
                setup: () => () =>
                    h(ScanCleanupPreviewPane, {
                        result: spreadPreviewResult(1),
                        loading: true,
                        error: '',
                        viewMode: 'cleaned',
                        matchPageSize: true,
                        alignment: 'top-center',
                        pageNumber: 1,
                        totalPages: 3,
                        layoutClassification: 'single-uncut-page',
                        manualSplit: null,
                        readingOrder: 'ltr',
                    }),
            }),
        );

        expect(harness.host.querySelector('.preview-result-layer')).not.toBeNull();
        expect(harness.host.querySelector('.preview-skeleton-page')).toBeNull();
        expect(harness.host.querySelector('.refresh-indicator')).not.toBeNull();
    });

    it('publishes cleaned pixels, canvas geometry, and content overlays as one loaded frame', async () => {
        const initial = spreadPreviewResult(1);
        for (const output of initial.outputs) {
            output.metadata.contentBox = {
                xPx: 10,
                yPx: 20,
                widthPx: 400,
                heightPx: 700,
            };
        }
        const fresh = structuredClone(initial);
        for (const output of fresh.outputs) {
            output.imageData = new Uint8Array([2]);
            output.metadata.canvasWidthPx = 640;
            output.metadata.canvasHeightPx = 900;
            output.metadata.contentBox = {
                xPx: 80,
                yPx: 100,
                widthPx: 300,
                heightPx: 500,
            };
        }
        const result = ref(initial);
        const harness = mount(
            defineComponent({
                setup: () => () =>
                    h(ScanCleanupPreviewPane, {
                        result: result.value,
                        resultCurrent: true,
                        loading: true,
                        error: '',
                        viewMode: 'cleaned',
                        matchPageSize: true,
                        alignment: 'top-center',
                        pageNumber: 1,
                        totalPages: 3,
                        manualSplit: null,
                        readingOrder: 'ltr',
                    }),
            }),
        );
        const frameWidths = () =>
            [...harness.host.querySelectorAll('.uniform-canvas')].map((element) => element.getAttribute('data-frame-width'));
        const contentStyle = () => harness.host.querySelector<HTMLElement>('.content-overlay')?.getAttribute('style');
        const initialContentStyle = contentStyle();

        expect(frameWidths()).toEqual(['500', '500']);
        result.value = fresh;
        await nextTick();

        const pending = [...harness.host.querySelectorAll<HTMLImageElement>('.preview-cleaned-pixel-preload')];
        expect(pending).toHaveLength(2);
        expect(frameWidths()).toEqual(['500', '500']);
        expect(contentStyle()).toBe(initialContentStyle);

        pending[0]?.dispatchEvent(new Event('load'));
        await nextTick();
        expect(frameWidths()).toEqual(['500', '500']);

        pending[1]?.dispatchEvent(new Event('load'));
        await nextTick();
        expect(frameWidths()).toEqual(['640', '640']);
        expect(contentStyle()).not.toBe(initialContentStyle);
        expect(harness.host.querySelector('.preview-cleaned-pixel-preload')).toBeNull();
    });

    it('keeps native placement pinned to the displayed generation while its blob URL is unchanged', async () => {
        const result = spreadPreviewResult(1);
        for (const output of result.outputs) {
            Object.assign(output.metadata, {
                canvasHeightPx: 1_000,
                outputHeightPx: 500,
                placementOffsetYPx: 20,
            });
        }
        const resultCurrent = ref(true);
        const harness = mount(
            defineComponent({
                setup: () => () =>
                    h(ScanCleanupPreviewPane, {
                        result,
                        resultCurrent: resultCurrent.value,
                        resultPresentationKey: 'session-1:page-1:user-0',
                        loading: false,
                        error: '',
                        viewMode: 'cleaned',
                        matchPageSize: true,
                        alignment: 'bottom-center',
                        pageNumber: 1,
                        totalPages: 3,
                        manualSplit: null,
                        readingOrder: 'ltr',
                    }),
            }),
        );
        const image = () => harness.host.querySelector<HTMLElement>('.placed-image')!;
        const initialUrl = image().querySelector<HTMLImageElement>('.cleaned-image')!.src;
        const initialTop = image().style.top;

        resultCurrent.value = false;
        await nextTick();

        expect(image().querySelector<HTMLImageElement>('.cleaned-image')!.src).toBe(initialUrl);
        expect(image().style.top).toBe(initialTop);
        expect(Number.parseFloat(initialTop)).toBeCloseTo(2);
    });

    it('keeps native placement while live changes label the displayed raster stale', async () => {
        const result = shallowRef(spreadPreviewResult(1));
        for (const output of result.value.outputs) {
            Object.assign(output.metadata, {
                canvasHeightPx: 1_000,
                canvasWidthPx: 1_000,
                outputHeightPx: 500,
                outputWidthPx: 500,
            });
        }
        const alignment = ref<TScanCleanupPageAlignment>('top-left');
        const matchPageSize = ref(true);
        const resultCurrent = ref(true);
        const readingOrder = ref<'ltr' | 'rtl'>('ltr');
        const manualContentBoxes = ref<Partial<Record<TScanCleanupOutputHalf, IScanCleanupNormalizedRect>>>({
            left: {
                xNormalized: 0.1,
                yNormalized: 0.1,
                widthNormalized: 0.7,
                heightNormalized: 0.7,
                rotationDegrees: 0,
            },
        });
        const harness = mount(
            defineComponent({
                setup: () => () =>
                    h(ScanCleanupPreviewPane, {
                        result: result.value,
                        resultCurrent: resultCurrent.value,
                        resultPresentationKey: 'session-1:page-1:user-0',
                        layoutDetectionComplete: true,
                        loading: false,
                        error: '',
                        viewMode: 'cleaned',
                        matchPageSize: matchPageSize.value,
                        alignment: alignment.value,
                        pageNumber: 1,
                        totalPages: 3,
                        manualSplit: null,
                        manualContentBoxes: manualContentBoxes.value,
                        readingOrder: readingOrder.value,
                    }),
            }),
        );
        const outputOrder = () =>
            [...harness.host.querySelectorAll('.output-fit-area')].map((element) => element.getAttribute('data-output-half'));
        const initialImageStyle = harness.host.querySelector<HTMLElement>('.placed-image')!.getAttribute('style');
        const canvasNotice = () => harness.host.querySelector<HTMLElement>('.preview-viewport-caption')?.dataset.canvasNotice;
        expect(canvasNotice()).toBe('');

        alignment.value = 'bottom-right';
        resultCurrent.value = false;
        readingOrder.value = 'rtl';
        manualContentBoxes.value = {
            left: {
                xNormalized: 0.2,
                yNormalized: 0.2,
                widthNormalized: 0.5,
                heightNormalized: 0.5,
                rotationDegrees: 0,
            },
        };
        await nextTick();

        expect(outputOrder()).toEqual(['right', 'left']);
        expect(harness.host.querySelector('.uniform-canvas')?.classList).toContain('has-uniform-canvas');
        expect(harness.host.querySelector<HTMLElement>('.placed-image')!.getAttribute('style')).toBe(initialImageStyle);
        expect(harness.host.querySelector<HTMLElement>('.content-overlay')).toBeNull();
        expect(canvasNotice()).toBe('updating');
        expect(harness.host.querySelector('.preview-viewport-caption')?.textContent).toContain(
            'scanCleanup.preview.updatingPreviousPlacement',
        );

        matchPageSize.value = false;
        await nextTick();
        expect(harness.host.querySelector('.uniform-canvas')?.classList).not.toContain('has-uniform-canvas');
        expect(canvasNotice()).toBe('updating');
    });

    it('coalesces provisional churn, commits the first settled frame, and pins later replans', async () => {
        vi.useFakeTimers();
        try {
            const result = shallowRef(spreadPreviewResult(1));
            const detectionComplete = ref(false);
            const transitionKey = ref('session-1:page-1:user-0');
            const harness = mount(
                defineComponent({
                    setup: () => () =>
                        h(ScanCleanupPreviewPane, {
                            result: result.value,
                            resultCurrent: true,
                            resultPresentationKey: transitionKey.value,
                            layoutDetectionComplete: detectionComplete.value,
                            loading: false,
                            error: '',
                            viewMode: 'cleaned',
                            matchPageSize: true,
                            alignment: 'top-center',
                            pageNumber: 1,
                            totalPages: 3,
                            manualSplit: null,
                            readingOrder: 'ltr',
                        }),
                }),
            );
            const frameWidth = () => harness.host.querySelector<HTMLElement>('.uniform-canvas')!.dataset.frameWidth;
            const displayedUrl = () => harness.host.querySelector<HTMLImageElement>('.cleaned-image')!.src;
            const canvasNotice = () => harness.host.querySelector<HTMLElement>('.preview-viewport-caption')?.dataset.canvasNotice;
            const initialUrl = displayedUrl();
            expect(canvasNotice()).toBe('provisional');

            const firstProvisionalReplan = structuredClone(result.value);
            for (const output of firstProvisionalReplan.outputs) {
                output.imageData = new Uint8Array([2]);
                output.metadata.canvasWidthPx = 600;
            }
            result.value = firstProvisionalReplan;
            await nextTick();
            await loadPendingCleanedFrame(harness.host);
            expect(frameWidth()).toBe('500');
            expect(displayedUrl()).toBe(initialUrl);

            const latestProvisionalReplan = structuredClone(firstProvisionalReplan);
            for (const output of latestProvisionalReplan.outputs) {
                output.imageData = new Uint8Array([3]);
                output.metadata.canvasWidthPx = 700;
            }
            result.value = latestProvisionalReplan;
            await nextTick();
            await loadPendingCleanedFrame(harness.host);
            expect(frameWidth()).toBe('500');
            expect(displayedUrl()).toBe(initialUrl);

            // Elapsed wall time cannot consume the settle allowance.
            await vi.advanceTimersByTimeAsync(10_000);
            await nextTick();
            expect(frameWidth()).toBe('500');

            const firstSettledResult = structuredClone(latestProvisionalReplan);
            for (const output of firstSettledResult.outputs) {
                output.imageData = new Uint8Array([4]);
                output.metadata.canvasWidthPx = 800;
            }
            detectionComplete.value = true;
            result.value = firstSettledResult;
            await nextTick();
            expect(frameWidth()).toBe('500');
            await loadPendingCleanedFrame(harness.host);
            expect(frameWidth()).toBe('800');
            expect(canvasNotice()).toBe('');
            const settledUrl = displayedUrl();
            expect(settledUrl).not.toBe(initialUrl);

            const secondSettledReplan = structuredClone(firstSettledResult);
            for (const output of secondSettledReplan.outputs) {
                output.imageData = new Uint8Array([5]);
                output.metadata.canvasWidthPx = 900;
            }
            result.value = secondSettledReplan;
            await nextTick();
            await loadPendingCleanedFrame(harness.host);
            expect(harness.host.querySelector('.preview-cleaned-pixel-preload')).toBeNull();
            expect(frameWidth()).toBe('800');
            expect(displayedUrl()).toBe(settledUrl);
            expect(canvasNotice()).toBe('');

            // The pinned frame is intentionally stale while the later
            // replan is rejected. Geometry controls stay on screen but take no
            // input until a new presentation identity is committed.
            expect(harness.host.querySelector('.drag-overlay-layer')?.hasAttribute('inert')).toBe(true);
            expect(frameWidth()).toBe('800');
            expect(displayedUrl()).toBe(settledUrl);

            const laterAutomatic = structuredClone(secondSettledReplan);
            for (const output of laterAutomatic.outputs) {
                output.imageData = new Uint8Array([6]);
                output.metadata.canvasWidthPx = 1_000;
            }
            result.value = laterAutomatic;
            await nextTick();
            await loadPendingCleanedFrame(harness.host);
            expect(frameWidth()).toBe('800');
            expect(displayedUrl()).toBe(settledUrl);

            transitionKey.value = 'session-1:page-1:user-1';
            await nextTick();
            await loadPendingCleanedFrame(harness.host);
            expect(frameWidth()).toBe('1000');
            expect(displayedUrl()).not.toBe(settledUrl);
        } finally {
            vi.useRealTimers();
        }
    });

    it('derives displayed-frame currentness from publication identity after rejecting a replan', async () => {
        const result = shallowRef(spreadPreviewResult(1));
        const detailResult = shallowRef(structuredClone(result.value));
        const detectionComplete = ref(false);
        const harness = mount(
            defineComponent({
                setup: () => () =>
                    h(ScanCleanupPreviewPane, {
                        result: result.value,
                        detailResult: detailResult.value,
                        resultCurrent: true,
                        resultPresentationKey: 'session-1:page-1:user-0',
                        layoutDetectionComplete: detectionComplete.value,
                        loading: false,
                        error: '',
                        viewMode: 'cleaned',
                        matchPageSize: true,
                        alignment: 'top-center',
                        pageNumber: 1,
                        totalPages: 3,
                        manualSplit: null,
                        readingOrder: 'ltr',
                    }),
            }),
        );
        const surface = harness.host.querySelector<HTMLElement>('.preview-surface')!;
        surface.dispatchEvent(
            previewZoomWheel({
                bubbles: true,
                cancelable: true,
                clientX: 250,
                clientY: 200,
                deltaY: -1_200,
                metaKey: true,
            }),
        );
        await nextTick();
        expect(harness.host.querySelectorAll('.preview-detail-pixel')).toHaveLength(2);

        const settledLoading = structuredClone(result.value);
        for (const output of settledLoading.outputs) {
            output.imageData = new Uint8Array([2]);
            output.metadata.canvasWidthPx = 800;
        }
        detectionComplete.value = true;
        result.value = settledLoading;
        detailResult.value = structuredClone(settledLoading);
        await nextTick();

        const rejectedReplan = structuredClone(settledLoading);
        for (const output of rejectedReplan.outputs) {
            output.imageData = new Uint8Array([3]);
            output.metadata.canvasWidthPx = 900;
        }
        result.value = rejectedReplan;
        detailResult.value = structuredClone(rejectedReplan);
        await nextTick();
        await loadPendingCleanedFrame(harness.host);

        expect(harness.host.querySelector<HTMLElement>('.uniform-canvas')?.dataset.frameWidth).toBe('800');
        expect(harness.host.querySelectorAll('.preview-detail-pixel')).toHaveLength(0);
    });

    it('reopens the settled phase after preload decode failure and accepts the next result', async () => {
        const result = shallowRef(spreadPreviewResult(1));
        const detectionComplete = ref(false);
        const harness = mount(
            defineComponent({
                setup: () => () =>
                    h(ScanCleanupPreviewPane, {
                        result: result.value,
                        resultCurrent: true,
                        resultPresentationKey: 'session-1:page-1:user-0',
                        layoutDetectionComplete: detectionComplete.value,
                        loading: false,
                        error: '',
                        viewMode: 'cleaned',
                        matchPageSize: true,
                        alignment: 'top-center',
                        pageNumber: 1,
                        totalPages: 3,
                        manualSplit: null,
                        readingOrder: 'ltr',
                    }),
            }),
        );
        const frameWidth = () => harness.host.querySelector<HTMLElement>('.uniform-canvas')?.dataset.frameWidth;

        const failingSettled = structuredClone(result.value);
        for (const output of failingSettled.outputs) {
            output.imageData = new Uint8Array([2]);
            output.metadata.canvasWidthPx = 800;
        }
        detectionComplete.value = true;
        result.value = failingSettled;
        await nextTick();
        const failingPreload = harness.host.querySelector<HTMLImageElement>('.preview-cleaned-pixel-preload')!;

        const competingSettled = structuredClone(failingSettled);
        for (const output of competingSettled.outputs) {
            output.imageData = new Uint8Array([3]);
            output.metadata.canvasWidthPx = 900;
        }
        result.value = competingSettled;
        await nextTick();
        expect(harness.host.querySelector<HTMLImageElement>('.preview-cleaned-pixel-preload')?.src).toBe(failingPreload.src);

        failingPreload.dispatchEvent(new Event('error'));
        await nextTick();
        expect(frameWidth()).toBe('500');
        expect(harness.host.querySelector('.preview-refresh-error')?.textContent).toContain('scanCleanup.preview.cleanedImageDecodeFailed');
        expect(harness.host.querySelector('.preview-cleaned-pixel-preload')).toBeNull();

        const recoveredSettled = structuredClone(competingSettled);
        for (const output of recoveredSettled.outputs) {
            output.imageData = new Uint8Array([4]);
            output.metadata.canvasWidthPx = 1_000;
        }
        result.value = recoveredSettled;
        await nextTick();
        expect(harness.host.querySelector('.preview-refresh-error')).toBeNull();
        await loadPendingCleanedFrame(harness.host);
        expect(frameWidth()).toBe('1000');
    });

    it('reveals the latest pinned frame atomically through the run gate', async () => {
        const result = shallowRef(spreadPreviewResult(1));
        const previewPane = ref<{revealLatestFrame: (signal?: AbortSignal) => Promise<'published' | 'dropped'>} | null>(null);
        const harness = mount(
            defineComponent({
                setup: () => () =>
                    h(ScanCleanupPreviewPane, {
                        ref: previewPane,
                        result: result.value,
                        resultCurrent: true,
                        resultPresentationKey: 'session-1:page-1:user-0',
                        layoutDetectionComplete: true,
                        loading: false,
                        error: '',
                        viewMode: 'cleaned',
                        matchPageSize: true,
                        alignment: 'top-center',
                        pageNumber: 1,
                        totalPages: 3,
                        manualSplit: null,
                        readingOrder: 'ltr',
                    }),
            }),
        );
        const frameWidth = () => harness.host.querySelector<HTMLElement>('.uniform-canvas')!.dataset.frameWidth;
        const displayedUrl = () => harness.host.querySelector<HTMLImageElement>('.cleaned-image')!.src;
        const initialUrl = displayedUrl();

        const latest = structuredClone(result.value);
        for (const output of latest.outputs) {
            output.imageData = new Uint8Array([8]);
            output.metadata.canvasWidthPx = 800;
        }
        result.value = latest;
        await nextTick();

        expect(frameWidth()).toBe('500');
        expect(displayedUrl()).toBe(initialUrl);
        expect(harness.host.querySelector('.preview-cleaned-pixel-preload')).toBeNull();
        expect(harness.host.querySelector<HTMLElement>('.preview-viewport-caption')?.dataset.canvasNotice).toBe('');

        const revealed = previewPane.value!.revealLatestFrame();
        await nextTick();
        expect(harness.host.querySelector('.preview-cleaned-pixel-preload')).not.toBeNull();
        await loadPendingCleanedFrame(harness.host);
        await expect(revealed).resolves.toBe('published');

        expect(frameWidth()).toBe('800');
        expect(displayedUrl()).not.toBe(initialUrl);
        expect(harness.host.querySelector<HTMLElement>('.preview-viewport-caption')?.dataset.canvasNotice).toBe('');
    });

    it('settles a forced reveal when its cleaned frame is dropped during preload', async () => {
        const result = shallowRef(spreadPreviewResult(1));
        const previewPane = ref<{revealLatestFrame: (signal?: AbortSignal) => Promise<'published' | 'dropped'>} | null>(null);
        const harness = mount(
            defineComponent({
                setup: () => () =>
                    h(ScanCleanupPreviewPane, {
                        ref: previewPane,
                        result: result.value,
                        resultCurrent: true,
                        resultPresentationKey: 'session-1:page-1:user-0',
                        layoutDetectionComplete: true,
                        loading: false,
                        error: '',
                        viewMode: 'cleaned',
                        matchPageSize: true,
                        alignment: 'top-center',
                        pageNumber: 1,
                        totalPages: 3,
                        manualSplit: null,
                        readingOrder: 'ltr',
                    }),
            }),
        );
        const latest = structuredClone(result.value);
        for (const output of latest.outputs) {
            output.imageData = new Uint8Array([9]);
            output.metadata.canvasWidthPx = 800;
        }
        result.value = latest;
        await nextTick();

        const revealed = previewPane.value!.revealLatestFrame();
        await nextTick();
        const preload = harness.host.querySelector<HTMLImageElement>('.preview-cleaned-pixel-preload')!;
        preload.dispatchEvent(new Event('error'));

        await expect(revealed).resolves.toBe('dropped');
    });

    it('never presents the requested raw sheet as a cleaned output while its result is pending', () => {
        const harness = mount(
            defineComponent({
                setup: () => () =>
                    h(ScanCleanupPreviewPane, {
                        result: spreadPreviewResult(1),
                        rawResult: rawPreviewResult(2),
                        loading: true,
                        error: '',
                        viewMode: 'cleaned',
                        matchPageSize: true,
                        alignment: 'top-center',
                        pageNumber: 2,
                        totalPages: 3,
                        layoutClassification: 'two-page-spread',
                        manualSplit: null,
                        readingOrder: 'ltr',
                    }),
            }),
        );

        expect(harness.host.querySelector('.raw-preview')).toBeNull();
        const loadingOutputs = harness.host.querySelector('.preview-skeleton-outputs');
        expect(loadingOutputs?.classList).toContain('is-spread');
        expect(loadingOutputs?.querySelectorAll('.preview-skeleton-page')).toHaveLength(2);
        expect(harness.host.querySelector('.page-loading-overlay')).toBeNull();
        expect(harness.host.querySelector('.preview-surface')?.classList.contains('is-stale-page')).toBe(true);
        expect(harness.host.querySelector('.cutter-stage')?.classList.contains('is-stale-content')).toBe(false);
        const caption = harness.host.querySelector('.preview-viewport-caption');
        expect(caption?.textContent).toBe('Building cleanup preview…');
        expect(harness.host.querySelector('.drag-overlay-layer')).toBeNull();
    });

    it('does not keep the previous page ghost while the requested page is pending', () => {
        const harness = mount(
            defineComponent({
                setup: () => () =>
                    h(ScanCleanupPreviewPane, {
                        result: spreadPreviewResult(1),
                        rawResult: rawPreviewResult(1),
                        loading: true,
                        error: '',
                        viewMode: 'cleaned',
                        matchPageSize: true,
                        alignment: 'top-center',
                        pageNumber: 2,
                        totalPages: 3,
                        manualSplit: null,
                        readingOrder: 'ltr',
                    }),
            }),
        );

        expect(harness.host.querySelector('.raw-preview')).toBeNull();
        expect(harness.host.querySelector('.cutter-stage')?.classList.contains('is-stale-content')).toBe(false);
        expect(harness.host.querySelector('.page-loading-overlay')).toBeNull();
        expect(harness.host.querySelector('.preview-viewport-caption')?.textContent).toBe('Building cleanup preview…');
    });

    it('never shows a previous page raw raster in Original view', () => {
        const harness = mount(
            defineComponent({
                setup: () => () =>
                    h(ScanCleanupPreviewPane, {
                        result: spreadPreviewResult(1),
                        rawResult: rawPreviewResult(1),
                        loading: true,
                        error: '',
                        viewMode: 'original',
                        matchPageSize: true,
                        alignment: 'top-center',
                        pageNumber: 2,
                        totalPages: 3,
                        manualSplit: null,
                        readingOrder: 'ltr',
                    }),
            }),
        );

        expect(harness.host.querySelector('.raw-preview')).toBeNull();
        expect(harness.host.querySelector('.page-loading-overlay')?.textContent).toContain('Loading page 2…');
        harness.unmount();
    });

    it('replaces the topology-aware loading shell with the requested cleaned result', async () => {
        const result = shallowRef<IScanCleanupPreviewResult | null>(spreadPreviewResult(1));
        const loading = ref(true);
        const harness = mount(
            defineComponent({
                setup: () => () =>
                    h(ScanCleanupPreviewPane, {
                        result: result.value,
                        rawResult: rawPreviewResult(2),
                        loading: loading.value,
                        error: '',
                        viewMode: 'cleaned',
                        matchPageSize: true,
                        alignment: 'top-center',
                        pageNumber: 2,
                        totalPages: 3,
                        manualSplit: null,
                        readingOrder: 'ltr',
                    }),
            }),
        );

        const loadingStage = harness.host.querySelector('.cutter-stage');
        expect(harness.host.querySelector('.raw-preview')).toBeNull();
        expect(harness.host.querySelector('.preview-skeleton-outputs')).not.toBeNull();

        result.value = spreadPreviewResult(2);
        loading.value = false;
        await nextTick();
        await loadPendingCleanedFrame(harness.host);

        expect(harness.host.querySelector('.cutter-stage')).not.toBe(loadingStage);
        const previousRaw = harness.host.querySelector('.raw-preview');
        expect(previousRaw?.getAttribute('aria-hidden')).toBe('true');
        expect(previousRaw?.classList).not.toContain('is-visible');
        expect(harness.host.querySelector('.cleaned-outputs')).not.toBeNull();
        expect(harness.host.querySelector('.preview-viewport-caption')?.textContent?.trim()).toBe('');
    });

    it('announces the displayed original page while its cleaned preview is still loading', async () => {
        const viewMode = ref<'original' | 'cleaned'>('original');
        const error = ref('');
        const result = spreadPreviewResult(1);
        const harness = mount(
            defineComponent({
                setup: () => () =>
                    h(ScanCleanupPreviewPane, {
                        result,
                        rawResult: rawPreviewResult(2),
                        loading: true,
                        error: error.value,
                        viewMode: viewMode.value,
                        matchPageSize: true,
                        alignment: 'top-center',
                        pageNumber: 2,
                        totalPages: 3,
                        manualSplit: null,
                        readingOrder: 'ltr',
                    }),
            }),
        );

        // The visible raw frame is page 2, so its alternative names page 2.
        expect(harness.host.querySelector<HTMLImageElement>('.raw-preview .preview-pixel')?.alt).toBe('Original scan preview for page 2');
        expect(harness.host.querySelector('.preview-viewport-caption')?.getAttribute('aria-hidden')).toBe('true');
        expect(harness.host.querySelector('.page-loading-overlay')?.textContent).toContain('Loading page 2…');

        viewMode.value = 'cleaned';
        error.value = 'cleaned preview failed';
        await nextTick();

        expect(harness.host.querySelector('.raw-preview')).toBeNull();
        expect(harness.host.querySelector('.preview-refresh-error')?.textContent).toContain(
            "Preview isn't available. You can still run cleanup.",
        );
    });

    it('shows the active processing sub-stage and ticking elapsed timer in the viewport caption during cleanup', async () => {
        vi.useFakeTimers();
        vi.setSystemTime(new Date('2026-01-01T00:00:10.000Z'));
        try {
            const activity = shallowRef(
                resolveScanCleanupActivity({
                    detection: {
                        pending: false,
                        progress: null,
                        analyzedPages: 3,
                        totalPages: 3,
                        calibrating: false,
                    },
                    run: {
                        waitingForDetection: false,
                        starting: false,
                        progress: {
                            stage: 'rendering',
                            completedUnits: 1,
                            totalUnits: 3,
                            percent: 40,
                            activeSubPageStage: 'deskew',
                        },
                        committing: false,
                    },
                }),
            );
            const activityTimeline = shallowRef<{
                startedAtMs: number | null;
                steps: Partial<Record<'clean', {startedAtMs: number}>>;
            }>({
                startedAtMs: Date.parse('2026-01-01T00:00:08.000Z'),
                steps: {clean: {startedAtMs: Date.parse('2026-01-01T00:00:10.000Z')}},
            });
            const harness = mount(
                defineComponent({
                    setup: () => () =>
                        h(ScanCleanupPreviewPane, {
                            result: spreadPreviewResult(1),
                            loading: false,
                            error: '',
                            viewMode: 'cleaned',
                            matchPageSize: true,
                            alignment: 'top-center',
                            pageNumber: 1,
                            totalPages: 3,
                            manualSplit: null,
                            readingOrder: 'ltr',
                            activity: activity.value,
                            activityTimeline: activityTimeline.value,
                        }),
                }),
            );
            await nextTick();

            const caption = harness.host.querySelector<HTMLElement>('.preview-viewport-caption');
            expect(caption?.classList.contains('is-cleaning')).toBe(true);
            expect(caption?.dataset.canvasNotice).toBe('cleaning');
            expect(caption?.dataset.processingStage).toBe('deskew');
            expect(caption?.querySelector('.preview-viewport-stage')?.textContent).toBe('Straightening page');
            expect(caption?.querySelector('.preview-viewport-elapsed')?.textContent).toBe('0:00');
            expect(caption?.querySelector('.preview-viewport-elapsed-slot .scan-cleanup-stable-width-sizer')?.textContent).toBe('8:88:88');
            expect(
                caption?.querySelector('.preview-viewport-stage-slot .scan-cleanup-stable-width-sizer')?.textContent?.length,
            ).toBeGreaterThanOrEqual('Normalizing background'.length);

            await vi.advanceTimersByTimeAsync(5_000);
            await nextTick();
            expect(caption?.querySelector('.preview-viewport-elapsed')?.textContent).toBe('0:05');

            await vi.advanceTimersByTimeAsync(3_595_000);
            await nextTick();
            expect(caption?.querySelector('.preview-viewport-elapsed')?.textContent).toBe('1:00:00');
            expect(caption?.querySelector('.preview-viewport-elapsed-slot .scan-cleanup-stable-width-sizer')?.textContent).toBe('8:88:88');

            // Keep the provisional notice separated in its own element while cleaning during detection.
            activity.value = resolveScanCleanupActivity({
                detection: {
                    pending: true,
                    progress: {
                        stage: 'detecting',
                        completedUnits: 1,
                        totalUnits: 3,
                        percent: 33,
                        activeSubPageStage: 'background',
                    },
                    analyzedPages: 1,
                    totalPages: 3,
                    calibrating: false,
                },
                run: {
                    waitingForDetection: true,
                    starting: false,
                    progress: null,
                    committing: false,
                },
            });
            await nextTick();
            expect(caption?.querySelector('.preview-viewport-stage')?.textContent).toBe('Normalizing background');

            activity.value = null;
            activityTimeline.value = {
                startedAtMs: null,
                steps: {},
            };
            await nextTick();
            expect(caption?.classList.contains('is-cleaning')).toBe(false);
            expect(caption?.querySelector('.preview-viewport-stage')).toBeNull();
        } finally {
            vi.useRealTimers();
        }
    });

    it('holds rapid sub-page stage changes for a calm dwell before settling on the latest stage', async () => {
        vi.useFakeTimers();
        vi.setSystemTime(new Date('2026-12-01T10:00:00.000Z'));
        try {
            const makeRunActivity = (
                activeSubPageStage: 'decode' | 'analyze' | 'background' | 'render' | undefined,
                stage: 'rendering' | 'assembling' = 'rendering',
            ) =>
                resolveScanCleanupActivity({
                    detection: {
                        pending: false,
                        progress: null,
                        analyzedPages: 10,
                        totalPages: 10,
                        calibrating: false,
                    },
                    run: {
                        waitingForDetection: false,
                        starting: false,
                        progress: {
                            stage,
                            completedUnits: 4,
                            totalUnits: 10,
                            percent: 40,
                            ...(activeSubPageStage === undefined ? {} : {activeSubPageStage}),
                        },
                        committing: false,
                    },
                });
            const activity = ref<ReturnType<typeof resolveScanCleanupActivity> | null>(makeRunActivity('decode'));
            const activityTimeline = ref({
                startedAtMs: Date.now(),
                steps: {
                    clean: {
                        startedAtMs: Date.now(),
                    },
                },
            });
            const harness = mount(
                defineComponent({
                    setup: () => () =>
                        h(ScanCleanupPreviewPane, {
                            result: spreadPreviewResult(1),
                            loading: false,
                            error: '',
                            viewMode: 'cleaned',
                            matchPageSize: true,
                            alignment: 'top-center',
                            pageNumber: 1,
                            totalPages: 10,
                            manualSplit: null,
                            readingOrder: 'ltr',
                            activity: activity.value,
                            activityTimeline: activityTimeline.value,
                        }),
                }),
            );
            await nextTick();

            const caption = harness.host.querySelector<HTMLElement>('.preview-viewport-caption');
            expect(caption?.querySelector('.preview-viewport-stage')?.textContent).toBe('Decoding page');

            // Rapid sub-page churn from parallel worker threads does not flash intermediate labels.
            await vi.advanceTimersByTimeAsync(200);
            activity.value = makeRunActivity('analyze');
            await nextTick();
            expect(caption?.querySelector('.preview-viewport-stage')?.textContent).toBe('Decoding page');

            await vi.advanceTimersByTimeAsync(300);
            activity.value = makeRunActivity('background');
            await nextTick();
            expect(caption?.querySelector('.preview-viewport-stage')?.textContent).toBe('Decoding page');

            await vi.advanceTimersByTimeAsync(400);
            activity.value = makeRunActivity('render');
            await nextTick();
            expect(caption?.querySelector('.preview-viewport-stage')?.textContent).toBe('Decoding page');

            // Clearing the sub-page stage momentarily inside the same `clean` step also respects dwell.
            await vi.advanceTimersByTimeAsync(100);
            activity.value = makeRunActivity(undefined, 'rendering');
            await nextTick();
            expect(caption?.querySelector('.preview-viewport-stage')?.textContent).toBe('Decoding page');

            // Re-entering a sub-page stage before dwell expires settles cleanly once 1.2 s elapses.
            activity.value = makeRunActivity('render');
            await nextTick();
            await vi.advanceTimersByTimeAsync(250);
            await nextTick();
            expect(caption?.querySelector('.preview-viewport-stage')?.textContent).toBe('Rendering cleaned page');

            // A major step transition (`clean` -> `build`) updates immediately without waiting for dwell.
            await vi.advanceTimersByTimeAsync(100);
            activity.value = makeRunActivity(undefined, 'assembling');
            await nextTick();
            expect(caption?.querySelector('.preview-viewport-stage')?.textContent).toBe('Building PDF');

            // Background detection holds the caption through a brief same-step gap and clears when detection finishes.
            activity.value = resolveScanCleanupActivity({
                detection: {
                    pending: true,
                    progress: {
                        stage: 'detecting',
                        completedUnits: 1,
                        totalUnits: 10,
                        percent: 10,
                        activeSubPageStage: 'analyze',
                    },
                    analyzedPages: 1,
                    totalPages: 10,
                    calibrating: false,
                },
                run: null,
            });
            await nextTick();
            expect(caption?.querySelector('.preview-viewport-stage')?.textContent).toBe('Analyzing page layout');

            await vi.advanceTimersByTimeAsync(150);
            activity.value = resolveScanCleanupActivity({
                detection: {
                    pending: true,
                    progress: {
                        stage: 'detecting',
                        completedUnits: 2,
                        totalUnits: 10,
                        percent: 20,
                    },
                    analyzedPages: 2,
                    totalPages: 10,
                    calibrating: false,
                },
                run: null,
            });
            await nextTick();
            expect(caption?.querySelector('.preview-viewport-stage')?.textContent).toBe('Analyzing page layout');

            // Finishing detection clears the held background caption immediately.
            activity.value = null;
            await nextTick();
            expect(caption?.querySelector('.preview-viewport-stage')).toBeNull();
        } finally {
            vi.useRealTimers();
        }
    });

    it('keeps the preview skeleton loading caption while background detection reports sub-page stages', () => {
        const detectionActivity = resolveScanCleanupActivity({
            detection: {
                pending: true,
                progress: {
                    stage: 'detecting',
                    completedUnits: 1,
                    totalUnits: 4,
                    percent: 25,
                    activeSubPageStage: 'background',
                },
                analyzedPages: 1,
                totalPages: 4,
                calibrating: false,
            },
            run: null,
        });
        const harness = mount(
            defineComponent({
                setup: () => () =>
                    h(ScanCleanupPreviewPane, {
                        result: null,
                        loading: true,
                        error: '',
                        viewMode: 'cleaned',
                        matchPageSize: true,
                        alignment: 'top-center',
                        pageNumber: 1,
                        totalPages: 4,
                        manualSplit: null,
                        readingOrder: 'ltr',
                        activity: detectionActivity,
                    }),
            }),
        );

        const caption = harness.host.querySelector<HTMLElement>('.preview-viewport-caption');
        expect(caption?.textContent?.trim()).toBe('Building cleanup preview…');
        expect(caption?.classList.contains('is-cleaning')).toBe(false);
    });

    it('removes visual half labels while preserving each output half in image alternatives', () => {
        const harness = mount(
            defineComponent({
                setup: () => () =>
                    h(ScanCleanupPreviewPane, {
                        result: spreadPreviewResult(2),
                        loading: false,
                        error: '',
                        viewMode: 'cleaned',
                        matchPageSize: true,
                        alignment: 'top-center',
                        pageNumber: 2,
                        totalPages: 3,
                        manualSplit: null,
                        readingOrder: 'ltr',
                    }),
            }),
        );
        const images = Array.from(harness.host.querySelectorAll<HTMLImageElement>('.cleaned-image'));

        expect(harness.host.querySelector('.half-label')).toBeNull();
        expect(images.map((image) => image.alt)).toEqual([
            'Cleaned scan preview for page 2, left half',
            'Cleaned scan preview for page 2, right half',
        ]);
    });

    it('shows the original page with crop overlays and a single Preview state in lossless mode', async () => {
        const rect = vi.spyOn(HTMLElement.prototype, 'getBoundingClientRect').mockReturnValue({
            left: 0,
            right: 1000,
            top: 0,
            bottom: 800,
            width: 1000,
            height: 800,
            x: 0,
            y: 0,
            toJSON: () => ({}),
        });
        try {
            const harness = mount(
                defineComponent({
                    setup: () => () =>
                        h(ScanCleanupPreviewPane, {
                            result: spreadPreviewResult(2),
                            loading: false,
                            error: '',
                            viewMode: 'cleaned',
                            matchPageSize: true,
                            alignment: 'top-center',
                            pageNumber: 2,
                            totalPages: 3,
                            manualSplit: null,
                            readingOrder: 'ltr',
                            lossless: true,
                        }),
                }),
            );
            await nextTick();

            expect(harness.host.querySelector('[role="radiogroup"]')).toBeNull();
            expect(harness.host.querySelector('.raw-preview')).not.toBeNull();
            expect(harness.host.querySelector('.cleaned-outputs')).toBeNull();
            expect(harness.host.querySelectorAll('.lossless-crop-overlay')).toHaveLength(2);
        } finally {
            rect.mockRestore();
        }
    });

    it.each([
        {
            x: 120,
            y: 90,
        },
        {
            x: 400,
            y: 200,
        },
        {
            x: 470,
            y: 330,
        },
    ])('keeps the source point under wheel cursor at ($x, $y)', async ({x, y}) => {
        const harness = mountPreviewZoomHarness();
        expect(harness.host.querySelector('.preview-zoom-value')?.getAttribute('aria-label')).toBe('Zoom Fit, toggle fit and 100%');
        const wheel = previewZoomWheel({
            bubbles: true,
            cancelable: true,
            clientX: x,
            clientY: y,
            deltaY: -240,
            metaKey: true,
        });
        Object.defineProperties(wheel, {
            clientX: {value: x},
            clientY: {value: y},
        });

        harness.surface.dispatchEvent(wheel);
        await nextTick();

        expect(wheel.defaultPrevented).toBe(true);
        expect(harness.surface.dataset.previewZoomMode).toBe('custom');
        expect(Number(harness.surface.dataset.previewZoomPercent)).toBeGreaterThan(50);
        const transform = harness.stage.style.transform.match(/translate3d\(([-\d.]+)px, ([-\d.]+)px.*scale\(([\d.]+)/u);
        expect(transform).not.toBeNull();
        const [, translateX, translateY, scale] = transform!;
        const centerX = 250;
        const centerY = 200;
        const project = (tx: number, ty: number) => ({
            x: centerX + (x - centerX) * Number(scale) + tx,
            y: centerY + (y - centerY) * Number(scale) + ty,
        });
        const actual = project(Number(translateX), Number(translateY));
        const epsilon = 1e-6;
        expect(Math.abs(actual.x - x)).toBeLessThanOrEqual(epsilon);
        expect(Math.abs(actual.y - y)).toBeLessThanOrEqual(epsilon);
        const zoomPastActualSize = previewZoomWheel({
            bubbles: true,
            cancelable: true,
            clientX: x,
            clientY: y,
            deltaY: -400,
            metaKey: true,
        });
        Object.defineProperties(zoomPastActualSize, {
            clientX: {value: x},
            clientY: {value: y},
        });
        harness.surface.dispatchEvent(zoomPastActualSize);
        await nextTick();
        expect(Number(harness.surface.dataset.previewZoomPercent)).toBeGreaterThan(100);
    });

    it('removes preview hover and gesture affordances while cleanup is running', async () => {
        const harness = mountPreviewZoomHarness({disabled: true});
        const wheel = previewZoomWheel({
            bubbles: true,
            cancelable: true,
            clientX: 250,
            clientY: 200,
            deltaY: -240,
            metaKey: true,
        });
        const doubleClick = new MouseEvent('dblclick', {
            bubbles: true,
            cancelable: true,
            clientX: 250,
            clientY: 200,
        });

        harness.surface.dispatchEvent(wheel);
        harness.surface.dispatchEvent(doubleClick);
        await nextTick();

        expect(harness.surface.classList).toContain('is-disabled');
        expect(harness.surface.classList).not.toContain('can-pan-preview');
        expect(harness.surface.getAttribute('aria-disabled')).toBe('true');
        expect(harness.surface.dataset.previewZoomMode).toBe('fit');
        expect(wheel.defaultPrevented).toBe(false);
        expect(doubleClick.defaultPrevented).toBe(false);
        expect(harness.host.querySelector<HTMLElement>('.preview-pane')?.getAttribute('tabindex')).toBe('-1');
        expect(
            Array.from(harness.host.querySelectorAll<HTMLButtonElement>('.preview-zoom-button, .preview-zoom-value')).every(
                (button) => button.disabled,
            ),
        ).toBe(true);
        const tooltipRoots = Array.from(harness.host.querySelectorAll<HTMLElement>('[data-tooltip-root]'));
        expect(tooltipRoots.length).toBeGreaterThan(0);
        expect(tooltipRoots.every((root) => root.dataset.tooltipDisabled === 'true')).toBe(true);
    });

    it('cancels an active preview pan when cleanup becomes disabled', async () => {
        const harness = mountPreviewZoomHarness();
        harness.surface.dispatchEvent(
            new MouseEvent('dblclick', {
                bubbles: true,
                cancelable: true,
                clientX: 250,
                clientY: 200,
            }),
        );
        await nextTick();
        harness.surface.dispatchEvent(
            new PointerEvent('pointerdown', {
                bubbles: true,
                cancelable: true,
                button: 0,
                clientX: 250,
                clientY: 200,
                pointerId: 61,
            }),
        );
        harness.surface.dispatchEvent(
            new PointerEvent('pointermove', {
                bubbles: true,
                cancelable: true,
                clientX: 300,
                clientY: 225,
                pointerId: 61,
            }),
        );
        await nextTick();
        expect(harness.surface.classList).toContain('is-panning-preview');

        harness.disabled.value = true;
        await nextTick();
        const transformAfterDisable = harness.stage.style.transform;
        expect(harness.pointerCapture.releasePointerCapture).toHaveBeenCalledWith(61);
        expect(harness.surface.classList).not.toContain('is-panning-preview');

        harness.surface.dispatchEvent(
            new PointerEvent('pointermove', {
                bubbles: true,
                cancelable: true,
                clientX: 350,
                clientY: 250,
                pointerId: 61,
            }),
        );
        expect(harness.stage.style.transform).toBe(transformAfterDisable);
    });

    it('cancels active cutter, content-box, and placement drags when cleanup becomes disabled', async () => {
        const cutterHarness = mountPreviewZoomHarness();
        const cutter = cutterHarness.host.querySelector<HTMLButtonElement>('.cutter-control')!;
        const cutterCapture = mockPointerCapture(cutter);
        cutter.dispatchEvent(
            new PointerEvent('pointerdown', {
                bubbles: true,
                button: 0,
                clientX: 300,
                clientY: 200,
                pointerId: 62,
            }),
        );
        cutterHarness.disabled.value = true;
        await nextTick();
        expect(cutterCapture.releasePointerCapture).toHaveBeenCalledWith(62);

        const contentResult = spreadPreviewResult();
        contentResult.outputs[0]!.metadata = {
            ...contentResult.outputs[0]!.metadata,
            contentBox: {
                heightPx: 600,
                widthPx: 350,
                xPx: 50,
                yPx: 100,
            },
        };
        const contentHarness = mountPreviewZoomHarness({
            result: contentResult,
            viewMode: 'cleaned',
        });
        const contentHandle = contentHarness.host.querySelector<HTMLButtonElement>('.content-handle')!;
        const contentCapture = mockPointerCapture(contentHandle);
        contentHandle.dispatchEvent(
            new PointerEvent('pointerdown', {
                bubbles: true,
                button: 0,
                clientX: 200,
                clientY: 200,
                pointerId: 63,
            }),
        );
        contentHarness.disabled.value = true;
        await nextTick();
        expect(contentCapture.releasePointerCapture).toHaveBeenCalledWith(63);

        const placementHarness = mountPreviewZoomHarness({viewMode: 'cleaned'});
        const placement = placementHarness.host.querySelector<HTMLElement>('.placement-control')!;
        const placementCapture = mockPointerCapture(placement);
        placement.dispatchEvent(
            new PointerEvent('pointerdown', {
                bubbles: true,
                button: 0,
                clientX: 100,
                clientY: 100,
                pointerId: 64,
            }),
        );
        placementHarness.disabled.value = true;
        await nextTick();
        expect(placementCapture.releasePointerCapture).toHaveBeenCalledWith(64);
    });

    it('keeps both step controls enabled at Fit and lets minus enter a smaller manual zoom', async () => {
        const harness = mountPreviewZoomHarness();
        await nextTick();
        const zoomOut = harness.host.querySelector<HTMLButtonElement>('[aria-label="Zoom out"]');
        const zoomIn = harness.host.querySelector<HTMLButtonElement>('[aria-label="Zoom in"]');

        expect(harness.surface.dataset.previewZoomMode).toBe('fit');
        expect(harness.surface.dataset.previewZoomPercent).toBe('50');
        expect(zoomOut?.disabled).toBe(false);
        expect(zoomIn?.disabled).toBe(false);

        zoomOut?.click();
        await nextTick();

        expect(harness.surface.dataset.previewZoomMode).toBe('custom');
        expect(harness.surface.dataset.previewZoomPercent).toBe('25');
        expect(zoomOut?.disabled).toBe(true);
        expect(zoomIn?.disabled).toBe(false);
    });

    it('leaves plain and macOS platform-scroll wheel gestures to the shared viewer policy', async () => {
        const platformDescriptor = Object.getOwnPropertyDescriptor(navigator, 'platform');
        Object.defineProperty(navigator, 'platform', {
            configurable: true,
            value: 'MacIntel',
        });
        try {
            const harness = mountPreviewZoomHarness();
            const plainWheel = new WheelEvent('wheel', {
                bubbles: true,
                cancelable: true,
                deltaY: -240,
            });
            const platformScroll = new WheelEvent('wheel', {
                bubbles: true,
                cancelable: true,
                ctrlKey: true,
                deltaY: -240,
            });

            harness.surface.dispatchEvent(plainWheel);
            harness.surface.dispatchEvent(platformScroll);
            await nextTick();

            expect(plainWheel.defaultPrevented).toBe(false);
            expect(platformScroll.defaultPrevented).toBe(false);
            expect(harness.surface.dataset.previewZoomMode).toBe('fit');
        } finally {
            if (platformDescriptor) {
                Object.defineProperty(navigator, 'platform', platformDescriptor);
            } else {
                Reflect.deleteProperty(navigator, 'platform');
            }
        }
    });

    it('accumulates fine wheel packets below fit without a zoom dead zone', async () => {
        const harness = mountPreviewZoomHarness();
        const firstPacket = previewZoomWheel({
            bubbles: true,
            cancelable: true,
            clientX: 250,
            clientY: 200,
            deltaY: -1,
            metaKey: true,
        });
        const secondPacket = previewZoomWheel({
            bubbles: true,
            cancelable: true,
            clientX: 250,
            clientY: 200,
            deltaY: -1,
            metaKey: true,
        });

        harness.surface.dispatchEvent(firstPacket);
        harness.surface.dispatchEvent(secondPacket);
        await nextTick();

        expect(firstPacket.defaultPrevented).toBe(true);
        expect(secondPacket.defaultPrevented).toBe(true);
        expect(harness.surface.dataset.previewZoomMode).toBe('custom');
        expect(Number(harness.surface.dataset.previewZoomPercent)).toBeGreaterThan(50);
    });

    it('keeps trailing packets in the shared modifier-wheel gesture', async () => {
        const harness = mountPreviewZoomHarness();
        const start = previewZoomWheel({
            bubbles: true,
            cancelable: true,
            clientX: 250,
            clientY: 200,
            deltaY: -240,
            metaKey: true,
        });
        const continuation = new WheelEvent('wheel', {
            bubbles: true,
            cancelable: true,
            clientX: 250,
            clientY: 200,
            deltaY: -240,
        });

        harness.surface.dispatchEvent(start);
        const firstZoom = Number(harness.surface.dataset.previewZoomPercent);
        harness.surface.dispatchEvent(continuation);
        await nextTick();

        expect(continuation.defaultPrevented).toBe(true);
        expect(Number(harness.surface.dataset.previewZoomPercent)).toBeGreaterThan(firstZoom);
    });

    it('keeps wheel and double-click zoom available while only the original raster is ready', async () => {
        const rawResult: IScanCleanupRawPreviewResult = {
            pageNumber: requirePageNumber(1),
            totalPages: 3,
            rawImageData: new Uint8Array([1]),
            rawWidthPx: 1_000,
            rawHeightPx: 800,
        };
        const wheelHarness = mountPreviewZoomHarness({
            rawResult,
            result: null,
        });
        const wheel = previewZoomWheel({
            bubbles: true,
            cancelable: true,
            clientX: 250,
            clientY: 200,
            deltaY: -240,
            metaKey: true,
        });
        wheelHarness.surface.dispatchEvent(wheel);
        await nextTick();

        expect(wheelHarness.host.querySelector('[data-testid="scan-cleanup-original-only"]')).not.toBeNull();
        expect(wheel.defaultPrevented).toBe(true);
        expect(wheelHarness.surface.dataset.previewZoomMode).toBe('custom');
        expect(Number(wheelHarness.surface.dataset.previewZoomPercent)).toBeGreaterThan(50);

        const doubleClickHarness = mountPreviewZoomHarness({
            rawResult,
            result: null,
        });
        doubleClickHarness.surface.dispatchEvent(
            new MouseEvent('dblclick', {
                bubbles: true,
                cancelable: true,
                clientX: 250,
                clientY: 200,
            }),
        );
        await nextTick();

        expect(doubleClickHarness.surface.dataset.previewZoomMode).toBe('custom');
        expect(doubleClickHarness.surface.dataset.previewZoomPercent).toBe('100');
        expect(doubleClickHarness.stage.style.transform).toContain('scale(2)');
    });

    it('tracks display-density changes with a re-registered resolution media query', async () => {
        const originalMatchMedia = window.matchMedia;
        const originalDevicePixelRatio = window.devicePixelRatio;
        const queries: Array<{
            listener: ((event: MediaQueryListEvent) => void) | null;
            media: string;
            remove: ReturnType<typeof vi.fn>;
        }> = [];
        Object.defineProperty(window, 'devicePixelRatio', {
            configurable: true,
            value: 1,
        });
        Object.defineProperty(window, 'matchMedia', {
            configurable: true,
            value: vi.fn((media: string) => {
                const query = {
                    listener: null as ((event: MediaQueryListEvent) => void) | null,
                    media,
                    remove: vi.fn(),
                };
                queries.push(query);
                return {
                    matches: true,
                    media,
                    onchange: null,
                    addEventListener: (_type: string, listener: EventListenerOrEventListenerObject) => {
                        if (typeof listener === 'function') {
                            query.listener = listener as (event: MediaQueryListEvent) => void;
                        }
                    },
                    removeEventListener: (_type: string, listener: EventListenerOrEventListenerObject) => {
                        query.remove(listener);
                        if (typeof listener === 'function' && query.listener === listener) {
                            query.listener = null;
                        }
                    },
                    addListener: vi.fn(),
                    removeListener: vi.fn(),
                    dispatchEvent: vi.fn(),
                } satisfies MediaQueryList;
            }),
        });
        try {
            const harness = mountPreviewZoomHarness();
            await nextTick();
            expect(queries.map((query) => query.media)).toEqual(['(resolution: 1dppx)']);

            Object.defineProperty(window, 'devicePixelRatio', {
                configurable: true,
                value: 2,
            });
            queries[0]?.listener?.({} as MediaQueryListEvent);
            await nextTick();

            expect(queries.map((query) => query.media)).toEqual(['(resolution: 1dppx)', '(resolution: 2dppx)']);
            expect(queries[0]?.remove).toHaveBeenCalledOnce();

            harness.unmount();
            expect(queries[1]?.remove).toHaveBeenCalledOnce();
        } finally {
            Object.defineProperty(window, 'devicePixelRatio', {
                configurable: true,
                value: originalDevicePixelRatio,
            });
            Object.defineProperty(window, 'matchMedia', {
                configurable: true,
                value: originalMatchMedia,
            });
        }
    });

    it('debounces a non-blocking high-detail viewport request while keeping the base preview visible', async () => {
        vi.useFakeTimers();
        try {
            const requestDetail = vi.fn<(viewports: NonNullable<IScanCleanupPreviewRequest['detail']>['viewports']) => void>();
            const harness = mountPreviewZoomHarness({
                onRequestDetail: requestDetail,
                result: rotatedSinglePreviewResult(),
                viewMode: 'cleaned',
            });
            const zoom = previewZoomWheel({
                bubbles: true,
                cancelable: true,
                clientX: 250,
                clientY: 200,
                deltaY: -1_200,
                metaKey: true,
            });
            Object.defineProperties(zoom, {
                clientX: {value: 250},
                clientY: {value: 200},
            });

            harness.surface.dispatchEvent(zoom);
            await nextTick();
            expect(Number(harness.surface.dataset.previewZoomPercent)).toBeGreaterThanOrEqual(150);
            expect(harness.host.querySelectorAll('.preview-detail-shimmer')).toHaveLength(0);
            expect(harness.host.querySelectorAll('.cleaned-image')).toHaveLength(1);
            expect(requestDetail).not.toHaveBeenCalled();

            vi.advanceTimersByTime(299);
            expect(requestDetail).not.toHaveBeenCalled();
            vi.advanceTimersByTime(1);
            await nextTick();

            expect(requestDetail).toHaveBeenCalledOnce();
            expect(requestDetail).toHaveBeenCalledWith({full: expect.objectContaining({rotationDegrees: 90})});
            const viewport = requestDetail.mock.calls[0]![0].full!;
            expect(viewport.xNormalized).toBeGreaterThanOrEqual(0);
            expect(viewport.yNormalized).toBeGreaterThanOrEqual(0);
            expect(viewport.xNormalized + viewport.widthNormalized).toBeLessThanOrEqual(1);
            expect(viewport.yNormalized + viewport.heightNormalized).toBeLessThanOrEqual(1);
            expect(viewport.widthNormalized).toBeGreaterThan(0.2);
        } finally {
            vi.useRealTimers();
        }
    });

    it('keeps the cleaned base visible and lets the user retry failed detail for the current viewport', async () => {
        vi.useFakeTimers();
        const detailError = ref<IScanCleanupPreviewFailure | null>(null);
        const result = rotatedSinglePreviewResult();
        const clearDetail = () => {
            detailError.value = null;
        };
        const requestDetail = vi.fn<(viewports: NonNullable<IScanCleanupPreviewRequest['detail']>['viewports']) => void>();
        workspaceSession.value = createWorkspaceEntrySession({
            clearPreviewDetail: clearDetail,
            previewDetailError: detailError,
            previewLoading: ref(false),
            previewResult: shallowRef(result),
            requestPreviewDetail: requestDetail,
        });
        const harness = mount(
            defineComponent(
                () => () =>
                    h(ScanCleanupWorkspace, {
                        sourcePath: requireDocumentRef('/docs/detail-failure.pdf'),
                        totalPages: 2,
                        toolbarActive: true,
                    }),
            ),
        );
        const {surface} = mockPreviewLayout(harness.host, result);
        try {
            surface.dispatchEvent(
                previewZoomWheel({
                    bubbles: true,
                    cancelable: true,
                    clientX: 250,
                    clientY: 200,
                    deltaY: -1_200,
                    metaKey: true,
                }),
            );
            await vi.advanceTimersByTimeAsync(300);
            const viewport = requestDetail.mock.lastCall?.[0];
            expect(viewport?.full).toBeDefined();
            requestDetail.mockClear();

            const message = 'Detail render failed';
            detailError.value = {message, code: 'internal'};
            await nextTick();

            expect(toastAdd).toHaveBeenCalledOnce();
            const [toast] = toastAdd.mock.calls[0]!;
            const description = mount(defineComponent(() => () => toast.description()));
            expect(toast.title).toBe(translations['scanCleanup.preview.detailUnavailable']);
            expect(toast.color).toBe('error');
            expect(description.host.textContent).toContain(message);
            expect(toast.actions.map((action: IFailureToastAction) => action.label)).toEqual(['Retry', 'Copy details']);
            expect(harness.host.querySelector('.preview-pane [role="alert"]')).toBeNull();
            expect(harness.host.querySelectorAll('.cleaned-image:not(.preview-detail-pixel)')).toHaveLength(1);
            expect(harness.host.querySelector('.drag-overlay-layer')?.hasAttribute('inert')).toBe(false);

            toast.actions[0].onClick();
            await vi.advanceTimersByTimeAsync(300);
            expect(toastRemove).toHaveBeenCalledExactlyOnceWith(toast.id);
            expect(requestDetail).toHaveBeenCalledExactlyOnceWith(viewport);
            expect(harness.host.querySelectorAll('.cleaned-image:not(.preview-detail-pixel)')).toHaveLength(1);

            detailError.value = {message: 'Insufficient scratch space', code: 'insufficient-scratch'};
            await nextTick();

            expect(toastAdd).toHaveBeenCalledTimes(2);
            const [warning] = toastAdd.mock.calls[1]!;
            expect(warning).toMatchObject({
                title: toast.title,
                description: 'Insufficient scratch space',
                color: 'warning',
                actions: [expect.objectContaining({label: 'Retry'})],
            });
            detailError.value = null;
            await nextTick();
            expect(toastRemove).toHaveBeenLastCalledWith(warning.id);
        } finally {
            harness.unmount();
            vi.useRealTimers();
        }
    });

    it('re-admits detail after a pinned cleaned frame becomes current without another zoom', async () => {
        vi.useFakeTimers();
        try {
            const result = shallowRef(spreadPreviewResult());
            const resultCurrent = ref(true);
            const resultPresentationKey = ref('session-1:page-1:user-0');
            const layoutDetectionComplete = ref(true);
            const requestDetail = vi.fn<(viewports: NonNullable<IScanCleanupPreviewRequest['detail']>['viewports']) => void>();
            const harness = mountPreviewZoomHarness({
                layoutDetectionCompleteRef: layoutDetectionComplete,
                onRequestDetail: requestDetail,
                resultCurrentRef: resultCurrent,
                resultPresentationKeyRef: resultPresentationKey,
                resultRef: result,
                viewMode: 'cleaned',
            });

            // The settled first frame is pinned. A later live result cannot
            // replace it until a new presentation identity is committed.
            const staleResult = structuredClone(result.value);
            for (const output of staleResult.outputs) {
                output.imageData = new Uint8Array([2]);
            }
            resultCurrent.value = false;
            result.value = staleResult;
            await nextTick();

            harness.surface.dispatchEvent(
                previewZoomWheel({
                    bubbles: true,
                    cancelable: true,
                    clientX: 250,
                    clientY: 200,
                    deltaY: -1_200,
                    metaKey: true,
                }),
            );
            await nextTick();
            await vi.advanceTimersByTimeAsync(300);
            expect(requestDetail).not.toHaveBeenCalled();

            // Publishing the current frame is enough to retry admission. No
            // second zoom or pan event is needed.
            const currentResult = structuredClone(staleResult);
            for (const output of currentResult.outputs) {
                output.imageData = new Uint8Array([3]);
            }
            resultPresentationKey.value = 'session-1:page-1:user-1';
            resultCurrent.value = true;
            result.value = currentResult;
            await nextTick();
            expect(harness.host.querySelectorAll('.preview-cleaned-pixel-preload')).toHaveLength(2);

            await loadPendingCleanedFrame(harness.host);
            await vi.advanceTimersByTimeAsync(299);
            expect(requestDetail).not.toHaveBeenCalled();
            await vi.advanceTimersByTimeAsync(1);
            await nextTick();
            expect(requestDetail).toHaveBeenCalledOnce();
        } finally {
            vi.useRealTimers();
        }
    });

    it('does not expose edits or request detail for a stale preview presentation', async () => {
        vi.useFakeTimers();
        try {
            const resultCurrent = ref(true);
            const resultPresentationKey = ref('session-1:page-1:user-0');
            const requestDetail = vi.fn<(viewports: NonNullable<IScanCleanupPreviewRequest['detail']>['viewports']) => void>();
            const harness = mountPreviewZoomHarness({
                onRequestDetail: requestDetail,
                result: spreadPreviewResult(),
                resultCurrentRef: resultCurrent,
                resultPresentationKeyRef: resultPresentationKey,
                viewMode: 'cleaned',
            });
            await loadPendingCleanedFrame(harness.host);
            expect(harness.host.querySelector('.drag-overlay-layer')?.hasAttribute('inert')).toBe(false);

            resultCurrent.value = false;
            await nextTick();
            expect(harness.host.querySelector('.drag-overlay-layer')?.hasAttribute('inert')).toBe(true);

            harness.surface.dispatchEvent(
                previewZoomWheel({
                    bubbles: true,
                    cancelable: true,
                    clientX: 250,
                    clientY: 200,
                    deltaY: -1_200,
                    metaKey: true,
                }),
            );
            await nextTick();
            await vi.advanceTimersByTimeAsync(300);
            expect(requestDetail).not.toHaveBeenCalled();
        } finally {
            vi.useRealTimers();
        }
    });

    it('preserves zoomed detail while holding C and invalidates it when the presentation changes', async () => {
        const held = ref(false);
        const presentationKey = ref('page-1:settings-1');
        const detail = ref<IScanCleanupPreviewResult | null>(rotatedSinglePreviewResult());
        const invalidateDetail = vi.fn(() => {
            detail.value = null;
        });
        const harness = mountPreviewZoomHarness({
            compareOriginalHeldRef: held,
            detailResultRef: detail,
            result: rotatedSinglePreviewResult(),
            resultPresentationKeyRef: presentationKey,
            onInvalidateDetail: invalidateDetail,
            viewMode: 'cleaned',
        });
        harness.surface.dispatchEvent(
            previewZoomWheel({
                bubbles: true,
                cancelable: true,
                clientX: 250,
                clientY: 200,
                deltaY: -1200,
                metaKey: true,
            }),
        );
        await nextTick();
        detail.value = rotatedSinglePreviewResult();
        await nextTick();
        expect(harness.host.querySelector('.preview-detail-pixel')).not.toBeNull();
        invalidateDetail.mockClear();
        held.value = true;
        await nextTick();
        held.value = false;
        await nextTick();
        expect(invalidateDetail).not.toHaveBeenCalled();
        expect(harness.host.querySelector('.preview-detail-pixel')).not.toBeNull();
        presentationKey.value = 'page-1:settings-2';
        await nextTick();
        expect(invalidateDetail).toHaveBeenCalled();
        expect(harness.host.querySelector('.preview-detail-pixel')).toBeNull();
    });

    it('describes the comparison switch with its hold C shortcut', () => {
        const harness = mountPreviewZoomHarness({viewMode: 'cleaned'});
        const group = harness.host.querySelector('[role="radiogroup"][aria-label="Preview comparison"]');
        expect(group).not.toBeNull();
        const descriptionId = group?.getAttribute('aria-describedby');
        expect(descriptionId).toBeTruthy();
        expect(document.getElementById(descriptionId!)?.textContent?.trim()).toBe('Compare original and cleaned (hold C)');
    });

    it('positions a cropped high-detail tile over its intrinsic output region', async () => {
        const base = rotatedSinglePreviewResult();
        base.outputs[0]!.metadata.foldClipLeftPx = 40;
        base.outputs[0]!.metadata.foldClipRightPx = 20;
        const detail = structuredClone(base);
        detail.outputs[0]!.metadata.renderRegion = {
            xPx: 100,
            yPx: 250,
            widthPx: 200,
            heightPx: 500,
        };
        const harness = mountPreviewZoomHarness({
            detailResult: detail,
            result: base,
            viewMode: 'cleaned',
        });

        harness.surface.dispatchEvent(
            previewZoomWheel({
                bubbles: true,
                cancelable: true,
                clientX: 250,
                clientY: 200,
                deltaY: -1_200,
                metaKey: true,
            }),
        );
        await nextTick();

        const tile = harness.host.querySelector<HTMLElement>('.preview-detail-pixel');
        expect(tile?.style.left).toBe('25%');
        expect(tile?.style.top).toBe('25%');
        expect(tile?.style.width).toBe('50%');
        expect(tile?.style.height).toBe('50%');
        const clippedPixels = tile?.closest<HTMLElement>('.fold-clipped-pixels');
        expect(clippedPixels?.style.clipPath).toBe('inset(0 5% 0 10%)');
        expect(clippedPixels?.querySelector('.preview-pixel')).not.toBeNull();
    });

    it('requests distinct output-local crops for both visible spread halves', async () => {
        vi.useFakeTimers();
        try {
            const requestDetail = vi.fn<(viewports: NonNullable<IScanCleanupPreviewRequest['detail']>['viewports']) => void>();
            const harness = mountPreviewZoomHarness({
                onRequestDetail: requestDetail,
                viewMode: 'cleaned',
            });

            harness.surface.dispatchEvent(
                previewZoomWheel({
                    bubbles: true,
                    cancelable: true,
                    clientX: 250,
                    clientY: 200,
                    deltaY: -1_200,
                    metaKey: true,
                }),
            );
            await nextTick();
            vi.advanceTimersByTime(300);
            await nextTick();

            expect(requestDetail).toHaveBeenCalledOnce();
            const viewports = requestDetail.mock.calls[0]![0];
            expect(viewports.left).toBeDefined();
            expect(viewports.right).toBeDefined();
            expect(viewports.left?.xNormalized).toBeGreaterThan(viewports.right?.xNormalized ?? 1);
            expect(viewports.left?.xNormalized).not.toBe(viewports.right?.xNormalized);
            expect(harness.host.querySelectorAll('.preview-detail-shimmer')).toHaveLength(0);
            expect(harness.host.querySelectorAll('.cleaned-image:not(.preview-detail-pixel)')).toHaveLength(2);
        } finally {
            vi.useRealTimers();
        }
    });

    it('omits an offscreen spread half from the batched detail request', async () => {
        vi.useFakeTimers();
        try {
            const requestDetail = vi.fn<(viewports: NonNullable<IScanCleanupPreviewRequest['detail']>['viewports']) => void>();
            const harness = mountPreviewZoomHarness({
                canvasRect: (index) => (index === 0 ? domRect(0, 0, 250, 400) : domRect(700, 0, 250, 400)),
                onRequestDetail: requestDetail,
                viewMode: 'cleaned',
            });

            harness.surface.dispatchEvent(
                previewZoomWheel({
                    bubbles: true,
                    cancelable: true,
                    clientX: 250,
                    clientY: 200,
                    deltaY: -1_200,
                    metaKey: true,
                }),
            );
            await nextTick();
            vi.advanceTimersByTime(300);
            await nextTick();

            expect(requestDetail).toHaveBeenCalledOnce();
            expect(requestDetail.mock.calls[0]![0]).toEqual({
                left: {
                    xNormalized: 0,
                    yNormalized: 0,
                    widthNormalized: 1,
                    heightNormalized: 1,
                    rotationDegrees: 0,
                },
            });
        } finally {
            vi.useRealTimers();
        }
    });

    it('maps cutter dragging through 2x preview zoom and pan', async () => {
        const harness = mountPreviewZoomHarness();
        harness.surface.dispatchEvent(
            new MouseEvent('dblclick', {
                bubbles: true,
                cancelable: true,
                clientX: 250,
                clientY: 200,
            }),
        );
        await nextTick();
        harness.surface.dispatchEvent(
            new PointerEvent('pointerdown', {
                bubbles: true,
                cancelable: true,
                button: 0,
                clientX: 250,
                clientY: 200,
                pointerId: 45,
            }),
        );
        harness.surface.dispatchEvent(
            new PointerEvent('pointermove', {
                bubbles: true,
                cancelable: true,
                clientX: 300,
                clientY: 200,
                pointerId: 45,
            }),
        );
        harness.surface.dispatchEvent(
            new PointerEvent('pointerup', {
                bubbles: true,
                pointerId: 45,
            }),
        );
        await nextTick();
        expect(harness.stage.style.transform).toContain('translate3d(50px, 0px, 0) scale(2)');

        const cutter = harness.host.querySelector<HTMLButtonElement>('.cutter-control')!;
        mockPointerCapture(cutter);
        cutter.dispatchEvent(
            new PointerEvent('pointerdown', {
                bubbles: true,
                button: 0,
                clientX: 300,
                clientY: 200,
                pointerId: 46,
            }),
        );
        cutter.dispatchEvent(
            new PointerEvent('pointerup', {
                bubbles: true,
                clientX: 400,
                clientY: 200,
                pointerId: 46,
            }),
        );

        expect(harness.splitUpdates).toEqual([
            {
                xNormalized: 0.6,
                rotationDegrees: 0,
            },
        ]);
    });

    it('clamps preview panning to the zoomed stage bounds', async () => {
        const harness = mountPreviewZoomHarness();
        harness.surface.dispatchEvent(
            new MouseEvent('dblclick', {
                bubbles: true,
                cancelable: true,
                clientX: 250,
                clientY: 200,
            }),
        );
        await nextTick();

        harness.surface.dispatchEvent(
            new PointerEvent('pointerdown', {
                bubbles: true,
                cancelable: true,
                button: 0,
                clientX: 250,
                clientY: 200,
                pointerId: 41,
            }),
        );
        harness.surface.dispatchEvent(
            new PointerEvent('pointermove', {
                bubbles: true,
                cancelable: true,
                clientX: 2_000,
                clientY: 2_000,
                pointerId: 41,
            }),
        );
        await nextTick();

        expect(harness.stage.style.transform).toContain('translate3d(250px, 200px, 0) scale(2)');
        expect(harness.surface.classList).toContain('is-panning-preview');
        harness.surface.dispatchEvent(
            new PointerEvent('pointerup', {
                bubbles: true,
                pointerId: 41,
            }),
        );
        await nextTick();
        expect(harness.surface.classList).not.toContain('is-panning-preview');
    });

    it('pans the cleaned view by dragging the full-surface placement overlay at navigation zoom', async () => {
        const harness = mountPreviewZoomHarness({viewMode: 'cleaned'});
        harness.surface.dispatchEvent(
            new MouseEvent('dblclick', {
                bubbles: true,
                cancelable: true,
                clientX: 250,
                clientY: 200,
            }),
        );
        await nextTick();
        expect(harness.stage.style.transform).toContain('scale(2)');

        const placementControl = harness.host.querySelector<HTMLElement>('.placement-control');
        expect(placementControl).not.toBeNull();
        placementControl!.dispatchEvent(
            new PointerEvent('pointerdown', {
                bubbles: true,
                cancelable: true,
                button: 0,
                clientX: 250,
                clientY: 200,
                pointerId: 51,
            }),
        );
        harness.surface.dispatchEvent(
            new PointerEvent('pointermove', {
                bubbles: true,
                cancelable: true,
                clientX: 300,
                clientY: 225,
                pointerId: 51,
            }),
        );
        await nextTick();

        expect(harness.surface.classList).toContain('is-panning-preview');
        expect(harness.stage.style.transform).toContain('translate3d(50px, 25px, 0) scale(2)');
        harness.surface.dispatchEvent(
            new PointerEvent('pointerup', {
                bubbles: true,
                pointerId: 51,
            }),
        );
        await nextTick();
        expect(harness.surface.classList).not.toContain('is-panning-preview');
    });

    it.each([
        {
            rotationDegrees: 90,
            clientX: 200,
            clientY: 100,
            expected: 0.75,
        },
        {
            rotationDegrees: 180,
            clientX: 200,
            clientY: 100,
            expected: 0.6,
        },
        {
            rotationDegrees: 270,
            clientX: 200,
            clientY: 100,
            expected: 0.25,
        },
    ] as const)(
        'maps the original cutter through $rotationDegrees degree rotation',
        async ({rotationDegrees, clientX, clientY, expected}) => {
            const result = spreadPreviewResult();
            result.pageMetadata.rotationDegrees = rotationDegrees;
            result.pageMetadata.cutterXPx = 200;
            for (const output of result.outputs) {
                output.metadata.rotationDegrees = rotationDegrees;
            }
            const harness = mountPreviewZoomHarness({
                viewMode: 'original',
                result,
            });
            await nextTick();
            const cutter = harness.host.querySelector<HTMLElement>('.cutter-control')!;
            mockPointerCapture(cutter);
            // The original 1000x800 scan fits into a 500x400 frame. Quarter-turn
            // analysis X therefore comes from raw Y; a half-turn reverses raw X.
            cutter.dispatchEvent(
                new PointerEvent('pointerdown', {
                    bubbles: true,
                    pointerId: 9,
                    button: 0,
                    clientX,
                    clientY,
                }),
            );
            cutter.dispatchEvent(
                new PointerEvent('pointerup', {
                    bubbles: true,
                    pointerId: 9,
                    clientX,
                    clientY,
                }),
            );
            await nextTick();

            expect(harness.splitUpdates.at(-1)).toEqual({
                xNormalized: expected,
                rotationDegrees,
            });
        },
    );

    it.each(['move', 'resize'] as const)('commits a zone %s at pointer release rather than the last move', async (operation) => {
        const zones = ref<IScanCleanupManualZones>({
            picture: [
                {
                    layer: 'painter2',
                    polygon: {
                        rotationDegrees: 0,
                        points: [
                            {
                                xNormalized: 0.1,
                                yNormalized: 0.1,
                            },
                            {
                                xNormalized: 0.3,
                                yNormalized: 0.1,
                            },
                            {
                                xNormalized: 0.3,
                                yNormalized: 0.3,
                            },
                            {
                                xNormalized: 0.1,
                                yNormalized: 0.3,
                            },
                        ],
                    },
                },
            ],
            fill: [],
        });
        const harness = mount(
            defineComponent({
                setup: () => () =>
                    h(ZoneEditorOverlay, {
                        frame: {
                            left: 0,
                            top: 0,
                            width: 100,
                            height: 100,
                        },
                        manualZones: zones.value,
                        rotationDegrees: 0,
                        selected: {
                            kind: 'picture',
                            index: 0,
                        },
                        zoneKind: 'picture',
                        'onUpdate:manualZones': (value: IScanCleanupManualZones) => {
                            zones.value = value;
                        },
                    }),
            }),
        );
        const editor = harness.host.querySelector<HTMLElement>('.zone-editor-overlay')!;
        mockPointerCapture(editor);
        vi.spyOn(editor, 'getBoundingClientRect').mockReturnValue(domRect(0, 0, 100, 100));
        const target = harness.host.querySelector(operation === 'move' ? '.zone-editor-polygon' : '.zone-editor-handle.is-se')!;
        target.dispatchEvent(
            new PointerEvent('pointerdown', {
                bubbles: true,
                pointerId: 7,
                button: 0,
                clientX: operation === 'move' ? 20 : 30,
                clientY: operation === 'move' ? 20 : 30,
            }),
        );
        editor.dispatchEvent(
            new PointerEvent('pointermove', {
                bubbles: true,
                pointerId: 7,
                clientX: 40,
                clientY: 40,
            }),
        );
        editor.dispatchEvent(
            new PointerEvent('pointerup', {
                bubbles: true,
                pointerId: 7,
                clientX: 60,
                clientY: 60,
            }),
        );
        await nextTick();

        expect(zones.value.picture[0]!.polygon.points).toEqual(
            operation === 'move'
                ? [
                      {
                          xNormalized: 0.5,
                          yNormalized: 0.5,
                      },
                      {
                          xNormalized: 0.7,
                          yNormalized: 0.5,
                      },
                      {
                          xNormalized: 0.7,
                          yNormalized: 0.7,
                      },
                      {
                          xNormalized: 0.5,
                          yNormalized: 0.7,
                      },
                  ]
                : [
                      {
                          xNormalized: 0.1,
                          yNormalized: 0.1,
                      },
                      {
                          xNormalized: 0.6,
                          yNormalized: 0.1,
                      },
                      {
                          xNormalized: 0.6,
                          yNormalized: 0.6,
                      },
                      {
                          xNormalized: 0.1,
                          yNormalized: 0.6,
                      },
                  ],
        );
    });

    it('draws a manual zone at navigation zoom without giving the pointer to preview pan', async () => {
        const updateManualZones = vi.fn<(value: IScanCleanupManualZones) => void>();
        const harness = mountPreviewZoomHarness({
            onUpdateManualZones: updateManualZones,
            viewMode: 'cleaned',
            zoneEditing: true,
        });
        harness.surface.dispatchEvent(
            new MouseEvent('dblclick', {
                bubbles: true,
                cancelable: true,
                clientX: 250,
                clientY: 200,
            }),
        );
        await nextTick();
        expect(harness.stage.style.transform).toContain('scale(2)');

        const editor = harness.host.querySelector<HTMLElement>('.zone-editor-overlay')!;
        const polygons = harness.host.querySelector<SVGElement>('.zone-editor-polygons')!;
        vi.spyOn(editor, 'getBoundingClientRect').mockReturnValue(domRect(0, 0, 500, 400));
        const editorCapture = mockPointerCapture(editor);
        polygons.dispatchEvent(
            new PointerEvent('pointerdown', {
                bubbles: true,
                button: 0,
                clientX: 100,
                clientY: 100,
                pointerId: 52,
            }),
        );

        expect(editorCapture.setPointerCapture).toHaveBeenCalledWith(52);
        expect(harness.surface.setPointerCapture).not.toHaveBeenCalled();
        expect(harness.surface.classList).not.toContain('is-panning-preview');

        editor.dispatchEvent(
            new PointerEvent('pointermove', {
                bubbles: true,
                clientX: 200,
                clientY: 200,
                pointerId: 52,
            }),
        );
        editor.dispatchEvent(
            new PointerEvent('pointerup', {
                bubbles: true,
                clientX: 200,
                clientY: 200,
                pointerId: 52,
            }),
        );

        expect(updateManualZones).toHaveBeenCalledOnce();
        expect(updateManualZones.mock.calls[0]![0].picture).toHaveLength(1);
    });

    it('clears a selected zone when an earlier zone is deleted', async () => {
        const manualZonesRef = ref<IScanCleanupManualZones>({
            picture: [
                {
                    layer: 'painter2',
                    polygon: {
                        points: [
                            {
                                xNormalized: 0.1,
                                yNormalized: 0.1,
                            },
                            {
                                xNormalized: 0.3,
                                yNormalized: 0.1,
                            },
                            {
                                xNormalized: 0.3,
                                yNormalized: 0.3,
                            },
                            {
                                xNormalized: 0.1,
                                yNormalized: 0.3,
                            },
                        ],
                        rotationDegrees: 0,
                    },
                },
                {
                    layer: 'painter2',
                    polygon: {
                        points: [
                            {
                                xNormalized: 0.5,
                                yNormalized: 0.5,
                            },
                            {
                                xNormalized: 0.7,
                                yNormalized: 0.5,
                            },
                            {
                                xNormalized: 0.7,
                                yNormalized: 0.7,
                            },
                            {
                                xNormalized: 0.5,
                                yNormalized: 0.7,
                            },
                        ],
                        rotationDegrees: 0,
                    },
                },
            ],
            fill: [],
        });
        const harness = mountPreviewZoomHarness({
            manualZonesRef,
            viewMode: 'cleaned',
            zoneEditing: true,
        });
        const editor = harness.host.querySelector<HTMLElement>('.zone-editor-overlay')!;
        vi.spyOn(editor, 'getBoundingClientRect').mockReturnValue(domRect(0, 0, 500, 400));
        mockPointerCapture(editor);
        const polygons = harness.host.querySelectorAll<SVGPolygonElement>('.zone-editor-polygon');
        polygons[0]!.dispatchEvent(
            new PointerEvent('pointerdown', {
                bubbles: true,
                button: 0,
                clientX: 100,
                clientY: 80,
                pointerId: 54,
            }),
        );
        polygons[0]!.dispatchEvent(
            new PointerEvent('pointerup', {
                bubbles: true,
                clientX: 100,
                clientY: 80,
                pointerId: 54,
            }),
        );
        await nextTick();
        expect(harness.host.querySelectorAll('.zone-editor-polygon.is-selected')).toHaveLength(1);

        manualZonesRef.value = {
            picture: [manualZonesRef.value.picture[1]!],
            fill: [],
        };
        await nextTick();
        expect(harness.host.querySelector('.zone-editor-polygon.is-selected')).toBeNull();
    });

    it('selects an existing manual zone without emitting an unchanged zone list', () => {
        const manualZones: IScanCleanupManualZones = {
            picture: [
                {
                    layer: 'painter2',
                    polygon: {
                        points: [
                            {
                                xNormalized: 0.1,
                                yNormalized: 0.1,
                            },
                            {
                                xNormalized: 0.4,
                                yNormalized: 0.1,
                            },
                            {
                                xNormalized: 0.4,
                                yNormalized: 0.5,
                            },
                            {
                                xNormalized: 0.1,
                                yNormalized: 0.5,
                            },
                        ],
                        rotationDegrees: 0,
                    },
                },
            ],
            fill: [],
        };
        const updateManualZones = vi.fn<(value: IScanCleanupManualZones) => void>();
        const updateSelected = vi.fn();
        const harness = mount(
            defineComponent({
                setup: () => () =>
                    h(ZoneEditorOverlay, {
                        frame: {
                            height: 300,
                            left: 0,
                            top: 0,
                            width: 200,
                        },
                        manualZones,
                        rotationDegrees: 0,
                        selected: null,
                        zoneKind: 'picture',
                        'onUpdate:manualZones': updateManualZones,
                        'onUpdate:selected': updateSelected,
                    }),
            }),
        );
        const editor = harness.host.querySelector<HTMLElement>('.zone-editor-overlay')!;
        vi.spyOn(editor, 'getBoundingClientRect').mockReturnValue(domRect(0, 0, 200, 300));
        mockPointerCapture(editor);
        const polygon = harness.host.querySelector<SVGPolygonElement>('.zone-editor-polygon')!;

        polygon.dispatchEvent(
            new PointerEvent('pointerdown', {
                bubbles: true,
                button: 0,
                clientX: 40,
                clientY: 60,
                pointerId: 53,
            }),
        );
        polygon.dispatchEvent(
            new PointerEvent('pointerup', {
                bubbles: true,
                clientX: 40,
                clientY: 60,
                pointerId: 53,
            }),
        );

        expect(updateSelected).toHaveBeenCalledOnce();
        expect(updateSelected).toHaveBeenCalledWith({
            kind: 'picture',
            index: 0,
        });
        expect(updateManualZones).not.toHaveBeenCalled();
    });

    it('selects a zone and resizes it from a corner with the keyboard alone', async () => {
        const disabled = ref(false);
        const zones = ref<IScanCleanupManualZones>({
            picture: [],
            fill: [
                {
                    points: [
                        {
                            xNormalized: 0.2,
                            yNormalized: 0.2,
                        },
                        {
                            xNormalized: 0.4,
                            yNormalized: 0.2,
                        },
                        {
                            xNormalized: 0.4,
                            yNormalized: 0.4,
                        },
                        {
                            xNormalized: 0.2,
                            yNormalized: 0.4,
                        },
                    ],
                    rotationDegrees: 0,
                },
            ],
        });
        const selected = ref<IScanCleanupZoneSelection | null>(null);
        const updates = vi.fn<(value: IScanCleanupManualZones) => void>();
        const harness = mount(
            defineComponent({
                setup: () => () =>
                    h(ZoneEditorOverlay, {
                        disabled: disabled.value,
                        frame: {
                            height: 300,
                            left: 0,
                            top: 0,
                            width: 200,
                        },
                        manualZones: zones.value,
                        rotationDegrees: 0,
                        selected: selected.value,
                        zoneKind: 'fill',
                        'onUpdate:manualZones': (value: IScanCleanupManualZones) => {
                            updates(value);
                            zones.value = value;
                        },
                        'onUpdate:selected': (value: IScanCleanupZoneSelection | null) => {
                            selected.value = value;
                        },
                    }),
            }),
        );
        const polygon = harness.host.querySelector<SVGPolygonElement>('.zone-editor-polygon')!;
        expect(polygon.getAttribute('tabindex')).toBe('0');

        polygon.focus();
        await nextTick();
        expect(selected.value).toEqual({
            kind: 'fill',
            index: 0,
        });
        const corner = harness.host.querySelector<HTMLButtonElement>('.zone-editor-handle.is-se')!;
        corner.focus();
        corner.dispatchEvent(
            new KeyboardEvent('keydown', {
                bubbles: true,
                key: 'ArrowRight',
            }),
        );
        // Each key press is its own task; the view updates between them.
        await nextTick();
        corner.dispatchEvent(
            new KeyboardEvent('keydown', {
                bubbles: true,
                key: 'ArrowDown',
                shiftKey: true,
            }),
        );
        await nextTick();
        expect(updates).toHaveBeenCalledTimes(2);
        const points = harness.host
            .querySelector('.zone-editor-polygon')!
            .getAttribute('points')!
            .split(' ')
            .map((point) => point.split(',').map(Number));
        expect(Math.max(...points.map(([x]) => x!))).toBeCloseTo(0.41);
        expect(Math.max(...points.map(([, y]) => y!))).toBeCloseTo(0.45);
        expect(Math.min(...points.map(([x]) => x!))).toBeCloseTo(0.2);

        disabled.value = true;
        await nextTick();
        harness.host.querySelector('.zone-editor-handle.is-se')!.dispatchEvent(
            new KeyboardEvent('keydown', {
                bubbles: true,
                key: 'ArrowRight',
            }),
        );
        expect(updates, 'a disabled preview takes no edit').toHaveBeenCalledTimes(2);
    });

    it('drops a zone drawn across the moment edits become disabled', async () => {
        const disabled = ref(false);
        const updateManualZones = vi.fn<(value: IScanCleanupManualZones) => void>();
        const harness = mount(
            defineComponent({
                setup: () => () =>
                    h(ZoneEditorOverlay, {
                        disabled: disabled.value,
                        frame: {
                            height: 300,
                            left: 0,
                            top: 0,
                            width: 200,
                        },
                        rotationDegrees: 0,
                        selected: null,
                        zoneKind: 'picture',
                        'onUpdate:manualZones': updateManualZones,
                    }),
            }),
        );
        const editor = harness.host.querySelector<HTMLElement>('.zone-editor-overlay')!;
        vi.spyOn(editor, 'getBoundingClientRect').mockReturnValue(domRect(0, 0, 200, 300));
        const capture = mockPointerCapture(editor);
        harness.host.querySelector<SVGElement>('.zone-editor-polygons')!.dispatchEvent(
            new PointerEvent('pointerdown', {
                bubbles: true,
                button: 0,
                clientX: 20,
                clientY: 20,
                pointerId: 54,
            }),
        );
        editor.dispatchEvent(
            new PointerEvent('pointermove', {
                bubbles: true,
                clientX: 120,
                clientY: 160,
                pointerId: 54,
            }),
        );
        await nextTick();
        expect(harness.host.querySelector('.zone-editor-polygon.is-draft')).not.toBeNull();

        disabled.value = true;
        await nextTick();
        editor.dispatchEvent(
            new PointerEvent('pointerup', {
                bubbles: true,
                clientX: 120,
                clientY: 160,
                pointerId: 54,
            }),
        );

        expect(harness.host.querySelector('.zone-editor-polygon.is-draft')).toBeNull();
        expect(capture.hasPointerCapture(54)).toBe(false);
        expect(updateManualZones).not.toHaveBeenCalled();
    });

    it('preserves zone polygon element identity across move, resize, and deletion', async () => {
        const makeSquare = (left: number, top: number) => ({
            points: [
                {
                    xNormalized: left,
                    yNormalized: top,
                },
                {
                    xNormalized: left + 0.15,
                    yNormalized: top,
                },
                {
                    xNormalized: left + 0.15,
                    yNormalized: top + 0.15,
                },
                {
                    xNormalized: left,
                    yNormalized: top + 0.15,
                },
            ],
            rotationDegrees: 0 as const,
        });
        const zones = ref<IScanCleanupManualZones>({
            picture: [
                {
                    layer: 'painter2',
                    polygon: makeSquare(0.1, 0.1),
                },
                {
                    layer: 'painter2',
                    polygon: makeSquare(0.4, 0.1),
                },
                {
                    layer: 'painter2',
                    polygon: makeSquare(0.7, 0.1),
                },
            ],
            fill: [],
        });
        const selected = ref<IScanCleanupZoneSelection | null>(null);
        const harness = mount(
            defineComponent({
                setup: () => () =>
                    h(ZoneEditorOverlay, {
                        frame: {
                            height: 300,
                            left: 0,
                            top: 0,
                            width: 200,
                        },
                        manualZones: zones.value,
                        rotationDegrees: 0,
                        selected: selected.value,
                        zoneKind: 'picture',
                        'onUpdate:manualZones': (value: IScanCleanupManualZones) => {
                            zones.value = value;
                        },
                        'onUpdate:selected': (value: IScanCleanupZoneSelection | null) => {
                            selected.value = value;
                        },
                    }),
            }),
        );
        const editor = harness.host.querySelector<HTMLElement>('.zone-editor-overlay')!;
        vi.spyOn(editor, 'getBoundingClientRect').mockReturnValue(domRect(0, 0, 200, 300));
        mockPointerCapture(editor);

        const initialPolygons = [...harness.host.querySelectorAll<SVGPolygonElement>('.zone-editor-polygon')];
        expect(initialPolygons).toHaveLength(3);
        const [firstPolygon, secondPolygon, thirdPolygon] = initialPolygons;

        // Move the first zone and verify all three polygon DOM nodes stay identical.
        firstPolygon!.dispatchEvent(
            new PointerEvent('pointerdown', {
                bubbles: true,
                button: 0,
                clientX: 30,
                clientY: 45,
                pointerId: 61,
            }),
        );
        editor.dispatchEvent(
            new PointerEvent('pointermove', {
                bubbles: true,
                clientX: 40,
                clientY: 60,
                pointerId: 61,
            }),
        );
        editor.dispatchEvent(
            new PointerEvent('pointerup', {
                bubbles: true,
                clientX: 40,
                clientY: 60,
                pointerId: 61,
            }),
        );
        await nextTick();
        expect([...harness.host.querySelectorAll('.zone-editor-polygon')]).toEqual([firstPolygon, secondPolygon, thirdPolygon]);

        // Resize the selected first zone via keyboard and verify DOM identity stays intact.
        const seHandle = harness.host.querySelector<HTMLButtonElement>('.zone-editor-handle.is-se')!;
        seHandle.dispatchEvent(
            new KeyboardEvent('keydown', {
                bubbles: true,
                key: 'ArrowRight',
            }),
        );
        await nextTick();
        expect([...harness.host.querySelectorAll('.zone-editor-polygon')]).toEqual([firstPolygon, secondPolygon, thirdPolygon]);

        // Delete the first zone; the surviving second and third zones keep their original DOM elements.
        harness.host.querySelector<HTMLButtonElement>('.zone-editor-delete')!.click();
        await nextTick();
        const remainingPolygons = [...harness.host.querySelectorAll('.zone-editor-polygon')];
        expect(remainingPolygons).toHaveLength(2);
        expect(remainingPolygons[0]).toBe(secondPolygon);
        expect(remainingPolygons[1]).toBe(thirdPolygon);

        // Undo restoring the first zone keeps B and C on their existing DOM elements rather than shifting B's key to A.
        zones.value = {
            picture: [
                {
                    layer: 'painter2',
                    polygon: makeSquare(0.1, 0.1),
                },
                ...zones.value.picture,
            ],
            fill: [],
        };
        await nextTick();
        const restoredPolygons = [...harness.host.querySelectorAll('.zone-editor-polygon')];
        expect(restoredPolygons).toHaveLength(3);
        expect(restoredPolygons[0]).not.toBe(secondPolygon);
        expect(restoredPolygons[1]).toBe(secondPolygon);
        expect(restoredPolygons[2]).toBe(thirdPolygon);
    });

    it('keeps the focused zone selected instead of retargeting to a restored earlier zone on undo', async () => {
        const makeSquare = (left: number, top: number) => ({
            points: [
                {
                    xNormalized: left,
                    yNormalized: top,
                },
                {
                    xNormalized: left + 0.15,
                    yNormalized: top,
                },
                {
                    xNormalized: left + 0.15,
                    yNormalized: top + 0.15,
                },
                {
                    xNormalized: left,
                    yNormalized: top + 0.15,
                },
            ],
            rotationDegrees: 0 as const,
        });
        const zoneA = {
            layer: 'painter2' as const,
            polygon: makeSquare(0.1, 0.1),
        };
        const zoneB = {
            layer: 'painter2' as const,
            polygon: makeSquare(0.4, 0.1),
        };
        const zoneC = {
            layer: 'painter2' as const,
            polygon: makeSquare(0.7, 0.1),
        };
        const manualZonesRef = ref<IScanCleanupManualZones>({
            picture: [zoneA, zoneB, zoneC],
            fill: [],
        });
        const harness = mountPreviewZoomHarness({
            manualZonesRef,
            onUpdateManualZones: (value: IScanCleanupManualZones) => {
                manualZonesRef.value = value;
            },
            viewMode: 'cleaned',
            zoneEditing: true,
        });
        await nextTick();

        // Delete zone A (index 0).
        const initialPolygons = [...harness.host.querySelectorAll<SVGPolygonElement>('.zone-editor-polygon')];
        expect(initialPolygons).toHaveLength(3);
        initialPolygons[0]!.focus();
        await nextTick();
        harness.host.querySelector<HTMLButtonElement>('.zone-editor-delete')!.click();
        await nextTick();
        expect(manualZonesRef.value.picture).toHaveLength(2);

        // Focus zone B (now at index 0), then undo the deletion of zone A.
        const afterDeletePolygons = [...harness.host.querySelectorAll<SVGPolygonElement>('.zone-editor-polygon')];
        const polygonB = afterDeletePolygons[0]!;
        polygonB.focus();
        await nextTick();

        manualZonesRef.value = {
            picture: [zoneA, zoneB, zoneC],
            fill: [],
        };
        await nextTick();

        const afterUndoPolygons = [...harness.host.querySelectorAll<SVGPolygonElement>('.zone-editor-polygon')];
        expect(afterUndoPolygons[1]).toBe(polygonB);
        expect(afterUndoPolygons[0]!.classList.contains('is-selected')).toBe(false);
        expect(afterUndoPolygons[1]!.classList.contains('is-selected')).toBe(true);

        // Deleting now removes B, leaving A and C intact.
        harness.host.querySelector<HTMLButtonElement>('.zone-editor-delete')!.click();
        await nextTick();
        expect(manualZonesRef.value.picture).toEqual([zoneA, zoneC]);

        // Overlapping picture zones with identical coordinates but different layers also stay distinct across undo.
        const eraserZone = {
            layer: 'eraser3' as const,
            polygon: makeSquare(0.2, 0.2),
        };
        const painterZone = {
            layer: 'painter2' as const,
            polygon: makeSquare(0.2, 0.2),
        };
        manualZonesRef.value = {
            picture: [eraserZone, painterZone],
            fill: [],
        };
        await nextTick();
        const overlappingInitial = [...harness.host.querySelectorAll<SVGPolygonElement>('.zone-editor-polygon')];
        overlappingInitial[0]!.focus();
        await nextTick();
        harness.host.querySelector<HTMLButtonElement>('.zone-editor-delete')!.click();
        await nextTick();
        expect(manualZonesRef.value.picture).toEqual([painterZone]);

        const survivingPainter = harness.host.querySelector<SVGPolygonElement>('.zone-editor-polygon')!;
        survivingPainter.focus();
        await nextTick();
        manualZonesRef.value = {
            picture: [eraserZone, painterZone],
            fill: [],
        };
        await nextTick();
        const overlappingAfterUndo = [...harness.host.querySelectorAll<SVGPolygonElement>('.zone-editor-polygon')];
        expect(overlappingAfterUndo[1]).toBe(survivingPainter);
        expect(overlappingAfterUndo[1]!.classList.contains('is-selected')).toBe(true);
        harness.host.querySelector<HTMLButtonElement>('.zone-editor-delete')!.click();
        await nextTick();
        expect(manualZonesRef.value.picture).toEqual([eraserZone]);
    });

    it('toggles preview zoom between fit and bitmap 100% on double-click', async () => {
        const harness = mountPreviewZoomHarness();

        harness.surface.dispatchEvent(
            new MouseEvent('dblclick', {
                bubbles: true,
                cancelable: true,
                clientX: 250,
                clientY: 200,
            }),
        );
        await nextTick();
        expect(harness.surface.dataset.previewZoomMode).toBe('custom');
        expect(harness.surface.dataset.previewZoomPercent).toBe('100');
        expect(harness.stage.style.transform).toContain('scale(2)');
        harness.surface.dispatchEvent(
            new MouseEvent('dblclick', {
                bubbles: true,
                cancelable: true,
                clientX: 250,
                clientY: 200,
            }),
        );
        await nextTick();
        expect(harness.surface.dataset.previewZoomMode).toBe('fit');
        expect(harness.surface.dataset.previewZoomPercent).toBe('50');
        expect(harness.stage.style.transform).toContain('translate3d(0px, 0px, 0) scale(1)');
    });

    it('keeps zoom and pan aligned when switching between original and cleaned views', async () => {
        const harness = mountPreviewZoomHarness();
        harness.surface.dispatchEvent(
            new MouseEvent('dblclick', {
                bubbles: true,
                cancelable: true,
                clientX: 250,
                clientY: 200,
            }),
        );
        await nextTick();
        harness.surface.dispatchEvent(
            new PointerEvent('pointerdown', {
                bubbles: true,
                cancelable: true,
                button: 0,
                clientX: 250,
                clientY: 200,
                pointerId: 42,
            }),
        );
        harness.surface.dispatchEvent(
            new PointerEvent('pointermove', {
                bubbles: true,
                cancelable: true,
                clientX: 300,
                clientY: 225,
                pointerId: 42,
            }),
        );
        harness.surface.dispatchEvent(
            new PointerEvent('pointerup', {
                bubbles: true,
                pointerId: 42,
            }),
        );
        await nextTick();
        const originalTransform = harness.stage.style.transform;
        const originalZoom = harness.surface.dataset.previewZoomPercent;

        harness.viewMode.value = 'cleaned';
        await nextTick();

        expect(harness.host.querySelector('.cleaned-outputs')).not.toBeNull();
        expect(harness.stage.style.transform).toBe(originalTransform);
        expect(harness.surface.dataset.previewZoomPercent).toBe(originalZoom);
    });

    it('keeps the spread cutter mounted through a committed drag and the debounced loading cycle', async () => {
        const loading = ref(false);
        const manualSplit = ref<IScanCleanupNormalizedSplit | null>(null);
        const result = shallowRef(spreadPreviewResult());
        const splitUpdates: Array<IScanCleanupNormalizedSplit | null> = [];
        const harness = mount(
            defineComponent({
                setup: () => () =>
                    h(ScanCleanupPreviewPane, {
                        result: result.value,
                        resultCurrent: true,
                        loading: loading.value,
                        error: '',
                        viewMode: 'cleaned',
                        matchPageSize: true,
                        alignment: 'top-center',
                        pageNumber: 1,
                        totalPages: 3,
                        manualSplit: manualSplit.value,
                        readingOrder: 'ltr',
                        'onUpdate:manualSplit': (value: IScanCleanupNormalizedSplit | null) => {
                            splitUpdates.push(value);
                            manualSplit.value = value;
                            loading.value = true;
                        },
                    }),
            }),
        );

        const cutter = harness.host.querySelector<HTMLButtonElement>('.cutter-control');
        expect(cutter).not.toBeNull();
        expect(cutter?.querySelector('.cutter-grab-handle')).not.toBeNull();

        const stage = harness.host.querySelector<HTMLElement>('.cutter-stage');
        vi.spyOn(stage!, 'getBoundingClientRect').mockReturnValue({
            left: 0,
            right: 1000,
            top: 0,
            bottom: 800,
            width: 1000,
            height: 800,
            x: 0,
            y: 0,
            toJSON: () => ({}),
        });
        const capture = mockPointerCapture(cutter!);
        cutter!.dispatchEvent(
            new PointerEvent('pointerdown', {
                bubbles: true,
                clientX: 600,
                pointerId: 1,
            }),
        );
        expect(splitUpdates).toEqual([]);
        cutter!.dispatchEvent(
            new PointerEvent('pointerup', {
                bubbles: true,
                clientX: 600,
                pointerId: 1,
            }),
        );
        expect(splitUpdates).toEqual([
            {
                xNormalized: 0.6,
                rotationDegrees: 0,
            },
        ]);
        expect(capture.releasePointerCapture).toHaveBeenCalledWith(1);
        await nextTick();
        expect(harness.host.querySelector('.cutter-control')).not.toBeNull();
        expect(harness.host.querySelector('.cutter-control')?.classList.contains('is-refreshing')).toBe(true);

        result.value = {
            ...result.value,
            pageMetadata: {
                ...result.value.pageMetadata,
                layoutClassification: 'single-uncut-page',
            },
        };
        loading.value = false;
        await nextTick();
        const persistentCutter = harness.host.querySelector<HTMLButtonElement>('.cutter-control');
        expect(persistentCutter).not.toBeNull();
        vi.spyOn(harness.host.querySelector<HTMLElement>('.cutter-stage')!, 'getBoundingClientRect').mockReturnValue(
            domRect(0, 0, 1000, 800),
        );
        mockPointerCapture(persistentCutter!);

        persistentCutter!.dispatchEvent(
            new PointerEvent('pointerdown', {
                bubbles: true,
                clientX: 550,
                pointerId: 2,
            }),
        );
        persistentCutter!.dispatchEvent(
            new KeyboardEvent('keydown', {
                bubbles: true,
                cancelable: true,
                key: 'Escape',
            }),
        );
        const updateCountAfterEscape = splitUpdates.length;
        persistentCutter!.dispatchEvent(
            new PointerEvent('pointermove', {
                bubbles: true,
                clientX: 700,
                pointerId: 2,
            }),
        );
        expect(splitUpdates).toHaveLength(updateCountAfterEscape);

        persistentCutter!.dispatchEvent(new MouseEvent('dblclick', {bubbles: true}));
        expect(splitUpdates.at(-1)).toBeNull();
    });

    it('keeps cutter moves draft-only on the stable source underlay and commits once on release', async () => {
        const sessionWrites = {
            override: vi.fn(),
            localStorage: vi.fn(),
            previewCache: vi.fn(),
            classification: vi.fn(),
            ipc: vi.fn(),
        };
        const commitCurrentManualSplit = vi.fn((value: IScanCleanupNormalizedSplit | null) => {
            sessionWrites.override(value);
        });
        const harness = mount(
            defineComponent({
                setup: () => () =>
                    h(ScanCleanupPreviewPane, {
                        result: spreadPreviewResult(),
                        resultCurrent: true,
                        loading: false,
                        error: '',
                        viewMode: 'cleaned',
                        matchPageSize: true,
                        alignment: 'top-center',
                        pageNumber: 1,
                        totalPages: 3,
                        manualSplit: null,
                        readingOrder: 'ltr',
                        'onUpdate:manualSplit': commitCurrentManualSplit,
                    }),
            }),
        );
        mockPreviewGeometry(harness.host, [domRect(0, 0, 500, 800), domRect(500, 0, 500, 800)]);

        const overlay = harness.host.querySelector<HTMLElement>('.drag-overlay-layer')!;
        const resultLayer = harness.host.querySelector<HTMLElement>('.preview-result-layer')!;
        expect(overlay.parentElement).toBe(resultLayer.parentElement);
        expect(resultLayer.contains(overlay)).toBe(false);
        const cutter = overlay.querySelector<HTMLButtonElement>('.cutter-control')!;
        mockPointerCapture(cutter);
        cutter.dispatchEvent(
            new PointerEvent('pointerdown', {
                bubbles: true,
                clientX: 600,
                clientY: 400,
                pointerId: 11,
            }),
        );
        cutter.dispatchEvent(
            new PointerEvent('pointermove', {
                bubbles: true,
                clientX: 700,
                clientY: 400,
                pointerId: 11,
            }),
        );
        await nextTick();

        expect(commitCurrentManualSplit).not.toHaveBeenCalled();
        expect(Object.values(sessionWrites).every((spy) => spy.mock.calls.length === 0)).toBe(true);
        expect(harness.host.querySelector('.cutter-source-underlay')).not.toBeNull();
        expect(resultLayer.classList.contains('is-cutter-source-dimmed')).toBe(true);
        expect(cutter.style.insetInlineStart).toBe('700px');

        cutter.dispatchEvent(
            new PointerEvent('pointerup', {
                bubbles: true,
                clientX: 700,
                clientY: 400,
                pointerId: 11,
            }),
        );
        expect(commitCurrentManualSplit).toHaveBeenCalledOnce();
        expect(commitCurrentManualSplit).toHaveBeenCalledWith({
            xNormalized: 0.7,
            rotationDegrees: 0,
        });
        expect(sessionWrites.override).toHaveBeenCalledOnce();
        expect(sessionWrites.localStorage).not.toHaveBeenCalled();
        expect(sessionWrites.previewCache).not.toHaveBeenCalled();
        expect(sessionWrites.classification).not.toHaveBeenCalled();
        expect(sessionWrites.ipc).not.toHaveBeenCalled();
    });

    it('rolls an active cutter back on Escape and aborts lost capture without committing', async () => {
        const commitCurrentManualSplit = vi.fn();
        const harness = mount(
            defineComponent({
                setup: () => () =>
                    h(ScanCleanupPreviewPane, {
                        result: spreadPreviewResult(),
                        resultCurrent: true,
                        loading: false,
                        error: '',
                        viewMode: 'original',
                        matchPageSize: true,
                        alignment: 'top-center',
                        pageNumber: 1,
                        totalPages: 3,
                        manualSplit: {
                            xNormalized: 0.4,
                            rotationDegrees: 0,
                        },
                        readingOrder: 'ltr',
                        'onUpdate:manualSplit': commitCurrentManualSplit,
                    }),
            }),
        );
        mockPreviewGeometry(harness.host, []);
        const cutter = harness.host.querySelector<HTMLButtonElement>('.cutter-control')!;
        const capture = mockPointerCapture(cutter);

        cutter.dispatchEvent(
            new PointerEvent('pointerdown', {
                bubbles: true,
                clientX: 400,
                pointerId: 12,
            }),
        );
        cutter.dispatchEvent(
            new PointerEvent('pointermove', {
                bubbles: true,
                clientX: 700,
                pointerId: 12,
            }),
        );
        await nextTick();
        expect(cutter.style.insetInlineStart).toBe('700px');
        cutter.dispatchEvent(
            new KeyboardEvent('keydown', {
                bubbles: true,
                cancelable: true,
                key: 'Escape',
            }),
        );
        await nextTick();
        expect(cutter.style.insetInlineStart).toBe('400px');
        expect(commitCurrentManualSplit).not.toHaveBeenCalled();
        expect(capture.releasePointerCapture).toHaveBeenCalledWith(12);

        cutter.dispatchEvent(
            new PointerEvent('pointerdown', {
                bubbles: true,
                clientX: 400,
                pointerId: 13,
            }),
        );
        cutter.dispatchEvent(
            new PointerEvent('pointermove', {
                bubbles: true,
                clientX: 650,
                pointerId: 13,
            }),
        );
        cutter.dispatchEvent(
            new PointerEvent('lostpointercapture', {
                bubbles: true,
                pointerId: 13,
            }),
        );
        await nextTick();
        expect(cutter.style.insetInlineStart).toBe('400px');
        expect(commitCurrentManualSplit).not.toHaveBeenCalled();
    });

    it('keeps rotated content-box moves draft-only and commits the rotation-90 normalized rect once', async () => {
        const sessionWrites = {
            override: vi.fn(),
            localStorage: vi.fn(),
            previewCache: vi.fn(),
            classification: vi.fn(),
            ipc: vi.fn(),
        };
        const commitCurrentManualContentBox = vi.fn((half: TScanCleanupOutputHalf, value: IScanCleanupNormalizedRect | null) =>
            sessionWrites.override(half, value),
        );
        const manualContentBoxes = {
            full: {
                xNormalized: 0.1,
                yNormalized: 0.1,
                widthNormalized: 0.3,
                heightNormalized: 0.4,
                rotationDegrees: 90 as const,
            },
        };
        const harness = mount(
            defineComponent({
                setup: () => () =>
                    h(ScanCleanupPreviewPane, {
                        result: rotatedSinglePreviewResult(),
                        resultCurrent: true,
                        loading: false,
                        error: '',
                        viewMode: 'cleaned',
                        matchPageSize: true,
                        alignment: 'top-left',
                        pageNumber: 1,
                        totalPages: 3,
                        manualSplit: null,
                        readingOrder: 'ltr',
                        manualContentBoxes,
                        'onUpdate:manualContentBox': commitCurrentManualContentBox,
                    }),
            }),
        );
        mockPreviewGeometry(harness.host, [domRect(0, 0, 400, 1000)]);
        const handle = harness.host.querySelector<HTMLButtonElement>('.content-handle.is-e')!;
        mockPointerCapture(handle);

        handle.dispatchEvent(
            new PointerEvent('pointerdown', {
                bubbles: true,
                clientX: 320,
                clientY: 300,
                pointerId: 14,
            }),
        );
        handle.dispatchEvent(
            new PointerEvent('pointermove', {
                bubbles: true,
                clientX: 360,
                clientY: 300,
                pointerId: 14,
            }),
        );
        await nextTick();
        expect(commitCurrentManualContentBox).not.toHaveBeenCalled();
        expect(Object.values(sessionWrites).every((spy) => spy.mock.calls.length === 0)).toBe(true);
        expect(harness.host.querySelector<HTMLElement>('.content-overlay')?.style.width).toBe('70%');

        handle.dispatchEvent(
            new PointerEvent('pointerup', {
                bubbles: true,
                clientX: 360,
                clientY: 300,
                pointerId: 14,
            }),
        );
        expect(commitCurrentManualContentBox).toHaveBeenCalledOnce();
        expect(commitCurrentManualContentBox).toHaveBeenCalledWith('full', {
            xNormalized: 0.1,
            yNormalized: 0.1,
            widthNormalized: 0.35,
            heightNormalized: 0.4,
            rotationDegrees: 90,
        });
        expect(sessionWrites.override).toHaveBeenCalledOnce();
    });

    it('moves placement continuously without writes and commits the nearest anchor once', async () => {
        const result = spreadPreviewResult();
        const first = result.outputs[0]!;
        first.metadata.outputWidthPx = 300;
        first.metadata.outputHeightPx = 600;
        first.metadata.canvasWidthPx = 500;
        first.metadata.canvasHeightPx = 800;
        const sessionWrites = {
            override: vi.fn(),
            localStorage: vi.fn(),
            previewCache: vi.fn(),
            classification: vi.fn(),
            ipc: vi.fn(),
        };
        const commitCurrentPlacement = vi.fn((half: TScanCleanupOutputHalf, value: TScanCleanupPageAlignment) => {
            sessionWrites.override(half, value);
        });
        const harness = mount(
            defineComponent({
                setup: () => () =>
                    h(ScanCleanupPreviewPane, {
                        result,
                        resultCurrent: true,
                        loading: false,
                        error: '',
                        viewMode: 'cleaned',
                        matchPageSize: true,
                        alignment: 'top-left',
                        pageNumber: 1,
                        totalPages: 3,
                        manualSplit: null,
                        readingOrder: 'ltr',
                        'onUpdate:placement': commitCurrentPlacement,
                    }),
            }),
        );
        mockPreviewGeometry(harness.host, [domRect(0, 0, 500, 800), domRect(500, 0, 500, 800)]);
        const placement = harness.host.querySelector<HTMLElement>('.placement-control')!;
        mockPointerCapture(placement);

        placement.dispatchEvent(
            new PointerEvent('pointerdown', {
                bubbles: true,
                clientX: 100,
                clientY: 100,
                pointerId: 15,
            }),
        );
        placement.dispatchEvent(
            new PointerEvent('pointermove', {
                bubbles: true,
                clientX: 300,
                clientY: 300,
                pointerId: 15,
            }),
        );
        await nextTick();
        expect(commitCurrentPlacement).not.toHaveBeenCalled();
        expect(Object.values(sessionWrites).every((spy) => spy.mock.calls.length === 0)).toBe(true);
        expect(placement.style.left).toBe('40%');
        expect(placement.style.top).toBe('25%');
        expect(harness.host.querySelectorAll('.placement-snap-anchor')).toHaveLength(9);
        expect(harness.host.querySelector('.placement-snap-anchor.is-nearest')?.getAttribute('style')).toContain('100%');
        expect(harness.host.querySelector('.placed-image')?.classList.contains('is-drag-placeholder')).toBe(true);

        placement.dispatchEvent(
            new PointerEvent('pointerup', {
                bubbles: true,
                clientX: 300,
                clientY: 300,
                pointerId: 15,
            }),
        );
        expect(commitCurrentPlacement).toHaveBeenCalledOnce();
        expect(commitCurrentPlacement).toHaveBeenCalledWith('left', 'bottom-right');
        expect(sessionWrites.override).toHaveBeenCalledOnce();
        expect(sessionWrites.ipc).not.toHaveBeenCalled();
    });

    it.each(placementAlignments)('round-trips native %s placement against the retained fold window', async (alignment) => {
        const result = spreadPreviewResult();
        const first = result.outputs[0]!;
        const [vertical, horizontal = vertical] = alignment.split('-');
        const horizontalOffset = horizontal === 'left' ? 0 : horizontal === 'right' ? 60 : 30;
        const verticalOffset = vertical === 'top' ? 0 : vertical === 'bottom' ? 40 : 20;
        const retainedLeftPx = 10 + horizontalOffset;
        const intrinsicLeftPx = retainedLeftPx - 12;
        Object.assign(first.metadata, {
            appliedMargins: {
                leftPx: 10,
                topPx: 20,
                rightPx: 30,
                bottomPx: 40,
            },
            outputWidthPx: 60,
            outputHeightPx: 100,
            canvasWidthPx: 200,
            canvasHeightPx: 300,
            matchedCanvasContentWidthPx: 120,
            matchedCanvasContentHeightPx: 200,
            matchedCanvasIntrinsicOverflowLeftPx: Math.max(0, -intrinsicLeftPx),
            foldClipLeftPx: 12,
            foldClipRightPx: 8,
            placementOffsetXPx: Math.max(0, intrinsicLeftPx),
            placementOffsetYPx: 20 + verticalOffset,
        });
        const commitCurrentPlacement = vi.fn();
        const harness = mount(
            defineComponent({
                setup: () => () =>
                    h(ScanCleanupPreviewPane, {
                        result,
                        resultCurrent: true,
                        loading: false,
                        error: '',
                        viewMode: 'cleaned',
                        matchPageSize: true,
                        alignment,
                        pageNumber: 1,
                        totalPages: 3,
                        manualSplit: null,
                        readingOrder: 'ltr',
                        'onUpdate:placement': commitCurrentPlacement,
                    }),
            }),
        );
        mockPreviewGeometry(harness.host, [domRect(0, 0, 200, 300), domRect(200, 0, 500, 800)]);
        const placement = harness.host.querySelector<HTMLElement>('.placement-control')!;
        mockPointerCapture(placement);

        placement.dispatchEvent(
            new PointerEvent('pointerdown', {
                bubbles: true,
                button: 0,
                clientX: 100,
                clientY: 100,
                pointerId: 54,
            }),
        );
        await nextTick();

        const anchors = Array.from(harness.host.querySelectorAll<HTMLElement>('.placement-snap-anchor'));
        const nearestIndex = anchors.findIndex((anchor) => anchor.classList.contains('is-nearest'));
        const nearest = anchors[nearestIndex]!;
        const expectedLeft = horizontal === 'left' ? 5 : horizontal === 'right' ? 85 : 45;
        const expectedTop = vertical === 'top' ? (20 / 300) * 100 : vertical === 'bottom' ? (260 / 300) * 100 : (140 / 300) * 100;

        expect(anchors).toHaveLength(9);
        expect(nearestIndex).toBe(placementAlignments.indexOf(alignment));
        expect(Number.parseFloat(nearest.style.left)).toBeCloseTo(expectedLeft);
        expect(Number.parseFloat(nearest.style.top)).toBeCloseTo(expectedTop);
        expect(Number.parseFloat(placement.style.left)).toBeCloseTo((intrinsicLeftPx / 200) * 100);

        placement.dispatchEvent(
            new PointerEvent('pointerup', {
                bubbles: true,
                clientX: 100,
                clientY: 100,
                pointerId: 54,
            }),
        );

        expect(commitCurrentPlacement).not.toHaveBeenCalled();
    });

    it('re-fits a margin sweep from native paper geometry without letting the raster escape', async () => {
        const resize = installResizeObserverHarness();
        const initial = spreadPreviewResult();
        const initialMetadata = initial.outputs[0]!.metadata;
        Object.assign(initialMetadata, {
            contentBox: {
                xPx: 100,
                yPx: 100,
                widthPx: 200,
                heightPx: 300,
            },
            outputWidthPx: 466,
            outputHeightPx: 766,
            canvasWidthPx: 500,
            canvasHeightPx: 800,
            placementOffsetXPx: 17,
            placementOffsetYPx: 17,
        });
        const result = shallowRef(initial);
        const harness = mount(
            defineComponent({
                setup: () => () =>
                    h(ScanCleanupPreviewPane, {
                        result: result.value,
                        resultCurrent: true,
                        loading: false,
                        error: '',
                        viewMode: 'cleaned',
                        matchPageSize: true,
                        alignment: 'bottom-right',
                        pageNumber: 1,
                        totalPages: 3,
                        manualSplit: null,
                        readingOrder: 'ltr',
                    }),
            }),
        );
        await nextTick();

        const fitAreas = Array.from(harness.host.querySelectorAll<HTMLElement>('.output-fit-area'));
        fitAreas.forEach((area, index) => vi.spyOn(area, 'getBoundingClientRect').mockReturnValue(domRect(index * 500, 0, 500, 800)));
        resize.trigger();
        await nextTick();

        const beforePaper = harness.host.querySelector<HTMLElement>('.uniform-canvas')!;
        expect(beforePaper.style.width).toBe('500px');
        expect(beforePaper.dataset.frameWidth).toBe('500');

        const expanded = structuredClone(result.value);
        Object.assign(expanded.outputs[0]!.metadata, {
            outputWidthPx: 594,
            outputHeightPx: 894,
            canvasWidthPx: 620,
            canvasHeightPx: 920,
            placementOffsetXPx: 13,
            placementOffsetYPx: 13,
        });
        expanded.rawImageData = new Uint8Array([2]);
        expanded.outputs[0]!.imageData = new Uint8Array([2]);
        result.value = expanded;
        await nextTick();
        await loadPendingCleanedFrame(harness.host);
        resize.trigger();
        await nextTick();

        const paper = harness.host.querySelector<HTMLElement>('.uniform-canvas')!;
        const raster = paper.querySelector<HTMLElement>('.placed-image')!;
        expect(paper.style.width).toBe('500px');
        expect(Number.parseFloat(paper.style.height)).toBeCloseTo((920 / 620) * 500);
        expect(paper.dataset.frameWidth).toBe('620');
        expect(paper.dataset.frameHeight).toBe('920');
        expect(Number.parseFloat(raster.style.left)).toBeCloseTo((13 / 620) * 100);
        expect(Number.parseFloat(raster.style.top)).toBeCloseTo((13 / 920) * 100);

        const paperWidth = Number.parseFloat(paper.style.width);
        const paperHeight = Number.parseFloat(paper.style.height);
        const rasterRect = {
            left: (Number.parseFloat(raster.style.left) / 100) * paperWidth,
            top: (Number.parseFloat(raster.style.top) / 100) * paperHeight,
            width: (Number.parseFloat(raster.style.width) / 100) * paperWidth,
            height: (Number.parseFloat(raster.style.height) / 100) * paperHeight,
        };
        expect(rasterRect.left).toBeCloseTo((13 / 620) * paperWidth);
        expect(rasterRect.top).toBeCloseTo((13 / 920) * paperHeight);
        expect(rasterRect.left + rasterRect.width).toBeLessThanOrEqual(paperWidth);
        expect(rasterRect.top + rasterRect.height).toBeLessThanOrEqual(paperHeight);
        expect(paper.contains(harness.host.querySelector('.placement-overlay-canvas'))).toBe(true);
        expect(paper.contains(harness.host.querySelector('.content-overlay'))).toBe(true);
        resize.restore();
    });

    it.each([
        {
            classification: 'single-uncut-page' as const,
            label: 'single page',
            result: (() => {
                const result = rotatedSinglePreviewResult();
                const metadata = result.outputs[0]!.metadata;
                metadata.sourceRegion.widthPx = 800;
                metadata.outputWidthPx = 800;
                metadata.canvasWidthPx = 800;
                return result;
            })(),
            rotationDegrees: 90 as const,
        },
        {
            classification: 'two-page-spread' as const,
            label: 'spread',
            result: spreadPreviewResult(),
            rotationDegrees: 0 as const,
        },
    ])(
        'replaces the $label source skeleton with the authoritative native paper rectangle',
        async ({classification, result: resolvedResult, rotationDegrees}) => {
            const resize = installResizeObserverHarness();
            try {
                const result = shallowRef<IScanCleanupPreviewResult | null>(null);
                const loading = ref(true);
                const source = previewPageSource(1000, 800);
                const harness = mount(
                    defineComponent({
                        setup: () => () =>
                            h(ScanCleanupPreviewPane, {
                                result: result.value,
                                loading: loading.value,
                                error: '',
                                source,
                                layoutClassification: classification,
                                rotationDegrees,
                                viewMode: 'cleaned',
                                matchPageSize: false,
                                alignment: 'top-left',
                                pageNumber: 1,
                                totalPages: 1,
                                manualSplit: null,
                                readingOrder: 'ltr',
                            }),
                    }),
                );
                await Promise.resolve();
                await nextTick();

                const mockFitAreas = () => {
                    const areas = Array.from(harness.host.querySelectorAll<HTMLElement>('.output-fit-area'));
                    areas.forEach((area, index) =>
                        vi
                            .spyOn(area, 'getBoundingClientRect')
                            .mockReturnValue(domRect(index * (1000 / areas.length), 0, 1000 / areas.length, 760)),
                    );
                    resize.trigger();
                };
                mockFitAreas();
                await nextTick();
                const skeletonRects = Array.from(harness.host.querySelectorAll<HTMLElement>('.preview-skeleton-page')).map(
                    (placeholder) => ({
                        height: placeholder.style.height,
                        width: placeholder.style.width,
                    }),
                );
                expect(harness.host.querySelector('.preview-viewport-caption')?.textContent).toBe('Building cleanup preview…');

                result.value = resolvedResult;
                loading.value = false;
                await nextTick();
                mockFitAreas();
                await nextTick();
                const renderedRects = Array.from(harness.host.querySelectorAll<HTMLElement>('.uniform-canvas')).map((canvas) => ({
                    height: canvas.style.height,
                    width: canvas.style.width,
                }));

                expect(renderedRects).toEqual(skeletonRects);
                expect(renderedRects).toHaveLength(classification === 'two-page-spread' ? 2 : 1);
            } finally {
                resize.restore();
            }
        },
    );

    it('renders the complete entry sequence from metrics-backed skeleton to content or an exclusive error banner', async () => {
        const result = shallowRef<IScanCleanupPreviewResult | null>(null);
        const loading = ref(true);
        const error = ref('');
        const source = previewPageSource(1000, 800);
        const harness = mount(
            defineComponent({
                setup: () => () =>
                    h(ScanCleanupPreviewPane, {
                        result: result.value,
                        loading: loading.value,
                        error: error.value,
                        source,
                        viewMode: 'cleaned',
                        matchPageSize: false,
                        alignment: 'top-left',
                        pageNumber: 1,
                        totalPages: 3,
                        manualSplit: null,
                        readingOrder: 'ltr',
                    }),
            }),
        );

        expect(harness.host.querySelector('.preview-skeleton-page')).not.toBeNull();
        expect(harness.host.querySelector('.preview-result-layer')).toBeNull();
        expect(harness.host.querySelector('[role="alert"]')).toBeNull();
        await nextTick();
        expect(harness.host.querySelector<HTMLElement>('.preview-skeleton-page')?.style.aspectRatio).toBe('1000 / 800');

        result.value = rotatedSinglePreviewResult();
        loading.value = false;
        await nextTick();
        expect(harness.host.querySelector('.preview-skeleton-page')).toBeNull();
        expect(harness.host.querySelector('.preview-result-layer')).not.toBeNull();
        expect(harness.host.querySelector('[role="alert"]')).toBeNull();

        result.value = null;
        loading.value = true;
        await nextTick();
        expect(harness.host.querySelector('.preview-skeleton-page')).not.toBeNull();

        loading.value = false;
        await nextTick();
        expect(harness.host.querySelector('.preview-skeleton-page')).not.toBeNull();

        error.value = 'preview boundary failed';
        await nextTick();
        expect(harness.host.querySelector('.preview-skeleton-page')).toBeNull();
        expect(harness.host.querySelector('.preview-result-layer')).toBeNull();
        expect(harness.host.querySelector('.preview-message.is-error')?.textContent).toContain(
            "Preview isn't available. You can still run cleanup.",
        );
    });

    it('reserves the preview stage without painting guessed paper geometry while page metrics are pending', () => {
        const source: IDocumentPageSource = {
            ...previewPageSource(1000, 800),
            getPageMetrics: vi.fn(() => new Promise<never>(() => undefined)),
        };
        const harness = mount(
            defineComponent({
                setup: () => () =>
                    h(ScanCleanupPreviewPane, {
                        result: null,
                        loading: true,
                        error: '',
                        source,
                        viewMode: 'cleaned',
                        matchPageSize: false,
                        alignment: 'top-left',
                        pageNumber: 2,
                        totalPages: 3,
                        manualSplit: null,
                        readingOrder: 'ltr',
                    }),
            }),
        );

        const skeleton = harness.host.querySelector<HTMLElement>('.preview-skeleton-page');
        expect(skeleton).not.toBeNull();
        expect(skeleton?.tagName).toBe('DIV');
        expect(skeleton?.style.width).toBe('auto');
        expect(skeleton?.style.height).toContain('--app-scan-preview-skeleton-height');
        expect(skeleton?.style.aspectRatio).not.toBe('');
        expect(skeleton?.style.visibility).toBe('hidden');
        expect(harness.host.querySelector('.preview-viewport-caption')?.textContent).toBe('Building cleanup preview…');
        harness.unmount();
    });

    it('reveals the fallback frame when source page metrics fail', async () => {
        const source: IDocumentPageSource = {
            ...previewPageSource(1000, 800),
            getPageMetrics: vi.fn(async () => {
                throw new Error('page metrics unavailable');
            }),
        };
        const harness = mount(
            defineComponent({
                setup: () => () =>
                    h(ScanCleanupPreviewPane, {
                        result: null,
                        loading: true,
                        error: '',
                        source,
                        viewMode: 'cleaned',
                        matchPageSize: false,
                        alignment: 'top-left',
                        pageNumber: 2,
                        totalPages: 3,
                        manualSplit: null,
                        readingOrder: 'ltr',
                    }),
            }),
        );

        await Promise.resolve();
        await nextTick();
        expect(harness.host.querySelector<HTMLElement>('.preview-skeleton-page')?.style.visibility).not.toBe('hidden');
        harness.unmount();
    });

    it('never paints a reduced source raster as cleaned content while authoritative pixels are pending', async () => {
        const source: IDocumentPageSource = {
            ...previewPageSource(1000, 800),
            renderPage: vi.fn(async () => ({
                widthPx: 1000,
                heightPx: 800,
                bytes: 3_200_000,
                surface: 'data:image/png;base64,source-page',
                release: vi.fn(),
            })),
        };
        const result = shallowRef<IScanCleanupPreviewResult | null>(null);
        const harness = mount(
            defineComponent({
                setup: () => () =>
                    h(ScanCleanupPreviewPane, {
                        result: result.value,
                        loading: true,
                        error: '',
                        source,
                        viewMode: 'cleaned',
                        matchPageSize: false,
                        alignment: 'top-left',
                        pageNumber: 1,
                        totalPages: 3,
                        layoutClassification: 'two-page-spread',
                        manualSplit: null,
                        readingOrder: 'ltr',
                    }),
            }),
        );

        await Promise.resolve();
        await nextTick();

        expect(source.renderPage).not.toHaveBeenCalled();
        expect(harness.host.querySelectorAll('.preview-skeleton-page')).toHaveLength(2);
        expect(harness.host.querySelector('.preview-skeleton-page img, .preview-skeleton-page canvas')).toBeNull();

        result.value = spreadPreviewResult(1);
        await nextTick();
        expect(harness.host.querySelector('.preview-skeleton-page')).toBeNull();
        expect(harness.host.querySelector('.preview-result-layer')).not.toBeNull();
    });

    it('retains a cleaned result while authoritative output topology refreshes', async () => {
        const harness = mount(
            defineComponent({
                setup: () => () =>
                    h(ScanCleanupPreviewPane, {
                        result: spreadPreviewResult(1),
                        loading: true,
                        error: '',
                        viewMode: 'cleaned',
                        matchPageSize: false,
                        alignment: 'top-left',
                        pageNumber: 1,
                        totalPages: 3,
                        layoutClassification: 'single-uncut-page',
                        manualSplit: null,
                        readingOrder: 'ltr',
                    }),
            }),
        );

        await nextTick();

        expect(harness.host.querySelector('.preview-result-layer')).not.toBeNull();
        expect(harness.host.querySelector('.refresh-indicator')).not.toBeNull();
        expect(harness.host.querySelector('.preview-skeleton-page')).toBeNull();
        harness.unmount();
    });

    it('recomputes the viewport frame for container resize and layout-classification changes', async () => {
        const resize = installResizeObserverHarness();
        try {
            const result = shallowRef(spreadPreviewResult());
            const harness = mount(
                defineComponent({
                    setup: () => () =>
                        h(ScanCleanupPreviewPane, {
                            result: result.value,
                            loading: false,
                            error: '',
                            viewMode: 'cleaned',
                            matchPageSize: false,
                            alignment: 'top-left',
                            pageNumber: 1,
                            totalPages: 3,
                            manualSplit: null,
                            readingOrder: 'ltr',
                        }),
                }),
            );
            let areaWidth = 500;
            Array.from(harness.host.querySelectorAll<HTMLElement>('.output-fit-area')).forEach((area, index) => {
                vi.spyOn(area, 'getBoundingClientRect').mockImplementation(() =>
                    domRect(index * areaWidth, 0, areaWidth, (areaWidth / 500) * 800),
                );
            });
            resize.trigger();
            await nextTick();
            expect(harness.host.querySelector<HTMLElement>('.uniform-canvas')?.style.width).toBe('500px');

            areaWidth = 250;
            resize.trigger();
            await nextTick();
            expect(harness.host.querySelector<HTMLElement>('.uniform-canvas')?.style.width).toBe('250px');

            const single = rotatedSinglePreviewResult();
            single.pageMetadata.rotationDegrees = 0;
            single.outputs[0]!.metadata.rotationDegrees = 0;
            single.outputs[0]!.metadata.inputWidthPx = 1000;
            single.outputs[0]!.metadata.inputHeightPx = 800;
            result.value = single;
            await nextTick();
            await loadPendingCleanedFrame(harness.host);
            const singleArea = harness.host.querySelector<HTMLElement>('.output-fit-area')!;
            vi.spyOn(singleArea, 'getBoundingClientRect').mockReturnValue(domRect(0, 0, 1000, 800));
            resize.trigger();
            await nextTick();

            const singleCanvas = harness.host.querySelector<HTMLElement>('.uniform-canvas')!;
            expect(singleCanvas.dataset.frameWidth).toBe('400');
            expect(singleCanvas.style.width).toBe('320px');
        } finally {
            resize.restore();
        }
    });

    it('keeps the active draft, frame, overlay, and pointer capture through a preview refresh', async () => {
        const result = shallowRef(spreadPreviewResult());
        const commit = vi.fn();
        const harness = mount(
            defineComponent({
                setup: () => () =>
                    h(ScanCleanupPreviewPane, {
                        result: result.value,
                        resultCurrent: true,
                        loading: false,
                        error: '',
                        viewMode: 'cleaned',
                        matchPageSize: true,
                        alignment: 'top-left',
                        pageNumber: 1,
                        totalPages: 3,
                        manualSplit: null,
                        readingOrder: 'ltr',
                        'onUpdate:manualSplit': commit,
                    }),
            }),
        );
        mockPreviewGeometry(harness.host, [domRect(0, 0, 500, 800), domRect(500, 0, 500, 800)]);
        const cutter = harness.host.querySelector<HTMLButtonElement>('.cutter-control')!;
        const capture = mockPointerCapture(cutter);
        const overlay = harness.host.querySelector<HTMLElement>('.drag-overlay-layer')!;
        const frameBefore = harness.host.querySelector<HTMLElement>('.uniform-canvas')!.dataset.frameWidth;
        cutter.dispatchEvent(
            new PointerEvent('pointerdown', {
                bubbles: true,
                clientX: 700,
                clientY: 400,
                pointerId: 21,
            }),
        );
        cutter.dispatchEvent(
            new PointerEvent('pointermove', {
                bubbles: true,
                clientX: 720,
                clientY: 400,
                pointerId: 21,
            }),
        );
        await nextTick();
        const draftPosition = cutter.style.insetInlineStart;

        result.value = contentCropRefresh(result.value, 0.5);
        await nextTick();

        expect(harness.host.querySelector('.drag-overlay-layer')).toBe(overlay);
        expect(harness.host.querySelector('.cutter-control')).toBe(cutter);
        expect(cutter.style.insetInlineStart).toBe(draftPosition);
        expect(harness.host.querySelector<HTMLElement>('.uniform-canvas')!.dataset.frameWidth).toBe(frameBefore);
        expect(capture.hasPointerCapture(21)).toBe(true);
        expect(commit).not.toHaveBeenCalled();
    });

    it('retains half-keyed fit-area refs across refreshes and observes later resizes', async () => {
        const resize = installResizeObserverHarness();
        try {
            const result = shallowRef(spreadPreviewResult());
            const harness = mount(
                defineComponent({
                    setup: () => () =>
                        h(ScanCleanupPreviewPane, {
                            result: result.value,
                            loading: false,
                            error: '',
                            viewMode: 'cleaned',
                            matchPageSize: false,
                            alignment: 'top-left',
                            pageNumber: 1,
                            totalPages: 3,
                            manualSplit: null,
                            readingOrder: 'ltr',
                        }),
                }),
            );
            let width = 500;
            const leftArea = harness.host.querySelector<HTMLElement>('[data-output-half="left"]')!;
            vi.spyOn(leftArea, 'getBoundingClientRect').mockImplementation(() => domRect(0, 0, width, 800));
            const rightArea = harness.host.querySelector<HTMLElement>('[data-output-half="right"]')!;
            vi.spyOn(rightArea, 'getBoundingClientRect').mockImplementation(() => domRect(width, 0, width, 800));
            resize.trigger();
            await nextTick();

            result.value = contentCropRefresh(result.value, 0.75);
            await nextTick();
            expect(harness.host.querySelector('[data-output-half="left"]')).toBe(leftArea);

            width = 300;
            resize.trigger();
            await nextTick();
            expect(harness.host.querySelector<HTMLElement>('.uniform-canvas')?.style.width).toBe('300px');
        } finally {
            resize.restore();
        }
    });

    it('supports keyboard content-box resizing/reset and per-output placement nudging', async () => {
        const contentUpdates: Array<{
            half: string;
            value: unknown;
        }> = [];
        const placementUpdates: Array<{
            half: string;
            value: string;
        }> = [];
        const harness = mount(
            defineComponent({
                setup: () => () =>
                    h(ScanCleanupPreviewPane, {
                        result: spreadPreviewResult(),
                        resultCurrent: true,
                        loading: false,
                        error: '',
                        viewMode: 'cleaned',
                        matchPageSize: true,
                        alignment: 'top-center',
                        pageNumber: 1,
                        totalPages: 3,
                        manualSplit: null,
                        readingOrder: 'ltr',
                        manualContentBoxes: {
                            left: {
                                xNormalized: 0.05,
                                yNormalized: 0.075,
                                widthNormalized: 0.3,
                                heightNormalized: 0.625,
                                rotationDegrees: 0,
                            },
                        },
                        placementOverrides: {left: 'top-center'},
                        'onUpdate:manualContentBox': (half: TScanCleanupOutputHalf, value: IScanCleanupNormalizedRect | null) =>
                            contentUpdates.push({
                                half,
                                value,
                            }),
                        'onUpdate:placement': (half: TScanCleanupOutputHalf, value: TScanCleanupPageAlignment) =>
                            placementUpdates.push({
                                half,
                                value,
                            }),
                    }),
            }),
        );

        harness.host.querySelector<HTMLButtonElement>('.content-handle.is-e')?.dispatchEvent(
            new KeyboardEvent('keydown', {
                key: 'ArrowRight',
                bubbles: true,
                cancelable: true,
            }),
        );
        expect(contentUpdates.at(-1)).toMatchObject({
            half: 'left',
            value: {
                xNormalized: 0.05,
                yNormalized: 0.075,
                heightNormalized: 0.625,
                rotationDegrees: 0,
            },
        });
        expect((contentUpdates.at(-1)?.value as {widthNormalized: number}).widthNormalized).toBeGreaterThan(0.3);

        harness.host.querySelector<HTMLElement>('.content-overlay')?.dispatchEvent(new MouseEvent('dblclick', {bubbles: true}));
        expect(contentUpdates.at(-1)).toEqual({
            half: 'left',
            value: null,
        });

        harness.host.querySelector<HTMLElement>('.placement-control')?.dispatchEvent(
            new KeyboardEvent('keydown', {
                key: 'ArrowDown',
                bubbles: true,
                cancelable: true,
            }),
        );
        expect(placementUpdates.at(-1)).toEqual({
            half: 'left',
            value: 'center',
        });
    });

    it('places each intrinsic preview image inside its declared canvas metadata', async () => {
        const result = spreadPreviewResult();
        const first = result.outputs[0]!;
        first.metadata.outputWidthPx = 300;
        first.metadata.outputHeightPx = 600;
        first.metadata.canvasWidthPx = 500;
        first.metadata.canvasHeightPx = 800;
        first.metadata.placementOffsetXPx = 200;
        first.metadata.placementOffsetYPx = 200;
        const harness = mount(
            defineComponent({
                setup: () => () =>
                    h(ScanCleanupPreviewPane, {
                        result,
                        loading: false,
                        error: '',
                        viewMode: 'cleaned',
                        matchPageSize: true,
                        alignment: 'bottom-right',
                        pageNumber: 1,
                        totalPages: 3,
                        manualSplit: null,
                        readingOrder: 'ltr',
                    }),
            }),
        );

        await nextTick();
        const placed = harness.host.querySelector<HTMLElement>('.placed-image');
        expect(placed?.style.left).toBe('40%');
        expect(placed?.style.top).toBe('25%');
        expect(placed?.style.width).toBe('60%');
        expect(placed?.style.height).toBe('75%');
    });

    it('keeps top-center matched preview content below its requested top margin', async () => {
        const result = spreadPreviewResult();
        const first = result.outputs[0]!;
        Object.assign(first.metadata, {
            appliedMargins: {
                leftPx: 17,
                topPx: 17,
                rightPx: 17,
                bottomPx: 17,
            },
            outputWidthPx: 233,
            outputHeightPx: 350,
            canvasWidthPx: 500,
            canvasHeightPx: 800,
            matchedCanvasContentWidthPx: 466,
            matchedCanvasContentHeightPx: 700,
            placementOffsetXPx: 17,
            placementOffsetYPx: 17,
        });
        const harness = mount(
            defineComponent({
                setup: () => () =>
                    h(ScanCleanupPreviewPane, {
                        result,
                        loading: false,
                        error: '',
                        viewMode: 'cleaned',
                        matchPageSize: true,
                        alignment: 'top-center',
                        pageNumber: 1,
                        totalPages: 3,
                        manualSplit: null,
                        readingOrder: 'ltr',
                    }),
            }),
        );

        await nextTick();
        const placed = harness.host.querySelector<HTMLElement>('.placed-image');
        expect(placed?.style.left).toBe(`${(17 / 500) * 100}%`);
        expect(placed?.style.top).toBe(`${(17 / 800) * 100}%`);
        expect(placed?.style.width).toBe(`${(466 / 500) * 100}%`);
        expect(placed?.style.height).toBe(`${(700 / 800) * 100}%`);
    });

    it('keeps cached native placement and labels a changed placement override stale', async () => {
        const result = spreadPreviewResult();
        const first = result.outputs[0]!;
        first.metadata.outputWidthPx = 300;
        first.metadata.outputHeightPx = 600;
        first.metadata.canvasWidthPx = 500;
        first.metadata.canvasHeightPx = 800;
        first.metadata.matchedCanvasContentWidthPx = 300;
        first.metadata.foldClipLeftPx = 30;
        first.metadata.foldClipRightPx = 15;
        first.metadata.placementOffsetXPx = 0;
        first.metadata.placementOffsetYPx = 0;
        const placementOverrides = ref<Partial<Record<TScanCleanupOutputHalf, TScanCleanupPageAlignment>>>({left: 'top-left'});
        const resultCurrent = ref(true);
        const harness = mount(
            defineComponent({
                setup: () => () =>
                    h(ScanCleanupPreviewPane, {
                        result,
                        resultCurrent: resultCurrent.value,
                        resultPresentationKey: 'session-1:page-1:user-0',
                        layoutDetectionComplete: true,
                        loading: false,
                        error: '',
                        viewMode: 'cleaned',
                        matchPageSize: true,
                        alignment: 'top-center',
                        pageNumber: 1,
                        totalPages: 3,
                        manualSplit: null,
                        readingOrder: 'ltr',
                        placementOverrides: placementOverrides.value,
                    }),
            }),
        );

        await nextTick();
        const placed = harness.host.querySelector<HTMLElement>('.placed-image');
        expect(placed?.style.left).toBe('0%');
        expect(placed?.style.top).toBe('0%');
        expect(placed?.querySelector<HTMLElement>('.fold-clipped-pixels')?.style.clipPath).toBe('inset(0 5% 0 10%)');

        placementOverrides.value = {left: 'bottom-right'};
        resultCurrent.value = false;
        await nextTick();
        expect(placed?.style.left).toBe('0%');
        expect(placed?.style.top).toBe('0%');
        expect(harness.host.querySelector<HTMLElement>('.preview-viewport-caption')?.dataset.canvasNotice).toBe('updating');
    });

    it('keeps zoom available when a preview is present', async () => {
        const viewMode = ref<'original' | 'cleaned'>('cleaned');
        const matchPageSize = ref(true);
        const result = ref<IScanCleanupPreviewResult | null>(null);
        const harness = mount(
            defineComponent({
                setup: () => () =>
                    h(ScanCleanupPreviewPane, {
                        result: result.value,
                        rawResult: null,
                        loading: false,
                        error: '',
                        viewMode: viewMode.value,
                        matchPageSize: matchPageSize.value,
                        alignment: 'top-left',
                        pageNumber: 9,
                        totalPages: 392,
                        manualSplit: null,
                        readingOrder: 'ltr',
                    }),
            }),
        );

        const zoomGroup = () => harness.host.querySelector('.preview-zoom-controls');

        // No result at all: controls retain their place, while the old full
        // width legend row is absent.
        expect(zoomGroup()).not.toBeNull();
        expect(harness.host.querySelector<HTMLButtonElement>('.preview-zoom-value')?.disabled).toBe(true);

        result.value = spreadPreviewResult();
        await nextTick();
        expect(harness.host.querySelector<HTMLButtonElement>('.preview-zoom-value')?.disabled).toBe(false);

        // Comparison and canvas-mode changes do not move the compact help
        // trigger or bring the removed row back.
        viewMode.value = 'original';
        await nextTick();

        matchPageSize.value = false;
        viewMode.value = 'cleaned';
        await nextTick();
    });

    it('reserves the widest page counter and detection counter so their neighbours never move', async () => {
        const pageNumber = ref(9);
        const harness = mount(
            defineComponent({
                setup: () => () =>
                    h(ScanCleanupPreviewPane, {
                        result: null,
                        rawResult: null,
                        loading: false,
                        error: '',
                        matchPageSize: true,
                        alignment: 'top-left',
                        pageNumber: pageNumber.value,
                        totalPages: 392,
                        manualSplit: null,
                        readingOrder: 'ltr',
                    }),
            }),
        );
        const sizer = () => harness.host.querySelector('.page-label .scan-cleanup-stable-width-sizer')?.textContent;
        const value = () => harness.host.querySelector('.page-label .scan-cleanup-stable-width-value')?.textContent;

        expect(value()).toBe('Page 9 of 392');
        expect(sizer()).toBe('Page 392 of 392');
        pageNumber.value = 10;
        await nextTick();
        expect(value()).toBe('Page 10 of 392');
        // The reserved box is driven by the total, so it does not grow with the page.
        expect(sizer()).toBe('Page 392 of 392');

        const toolbar = mount(
            defineComponent(
                () => () =>
                    h(
                        ScanCleanupToolbar,
                        toolbarProps({
                            activity: analysisActivity(9, 392),
                            isDetecting: true,
                        }),
                    ),
            ),
        );
        expect(toolbar.host.querySelector(`${SCAN_CLEANUP_TOOLBAR_COUNT_SELECTOR} .scan-cleanup-stable-width-sizer`)?.textContent).toBe(
            '392 of 392 pages',
        );
    });

    it('says what stopping detection costs and offers it as a tooltip, not a bare X', () => {
        const cancelLabel = 'Stop detecting pages — pages already detected keep their results';
        const harness = mount(
            defineComponent(
                () => () =>
                    h(
                        ScanCleanupToolbar,
                        toolbarProps({
                            activity: analysisActivity(36, 392),
                            isDetecting: true,
                        }),
                    ),
            ),
        );
        const cancel = harness.host.querySelector<HTMLButtonElement>(SCAN_CLEANUP_TOOLBAR_CANCEL_DETECTION_SELECTOR);
        expect(cancel?.getAttribute('aria-label')).toBe(cancelLabel);
    });

    it('presents the start of a run as indeterminate instead of resetting to zero percent', () => {
        const harness = mount(
            defineComponent(
                () => () =>
                    h(
                        ScanCleanupToolbar,
                        toolbarProps({
                            activity: runActivity(null, {starting: true}),
                            canRun: false,
                            isRunning: true,
                        }),
                    ),
            ),
        );
        const meter = harness.host.querySelector(SCAN_CLEANUP_RUN_METER_SELECTOR);

        expect(meter?.textContent).toContain('Starting cleanup');
        expect(meter?.textContent).not.toContain('0 of');
        expect(meter?.textContent).not.toContain('0%');
        expect(meter?.querySelector('[role="progressbar"]')?.getAttribute('aria-valuenow')).toBeNull();
        expect(meter?.querySelector('.scan-cleanup-activity-fill.is-indeterminate')).not.toBeNull();
    });

    it('shows live analysis progress in the run meter while a run waits for detection', () => {
        // The queued run job sits at 0% for the entire analysis of a large
        // book; the meter must carry the analysis counter and fill instead of
        // a dead bar (observed as minutes at 0 on a 392-page scan).
        const harness = mount(
            defineComponent(
                () => () =>
                    h(
                        ScanCleanupToolbar,
                        toolbarProps({
                            activity: analysisActivity(98, 392, {rasterizedUnits: 112}, true),
                            canRun: false,
                            isRunning: true,
                        }),
                    ),
            ),
        );
        const meter = harness.host.querySelector<HTMLElement>(SCAN_CLEANUP_RUN_METER_SELECTOR);

        expect(meter?.dataset.phase).toBe('analyze');
        expect(meter?.querySelector('.scan-cleanup-activity-detail')?.textContent).toBe('Detecting page layout');
        expect(meter?.textContent).toContain('98 of 392 pages');
        // The click is acknowledged in the same line, without replacing the
        // analysis it waits for.
        expect(meter?.querySelector('.scan-cleanup-activity-queued')?.textContent).toContain('Cleanup queued');
        // One fill, matching the verdict count; read-ahead is not drawn.
        expect(meter?.querySelectorAll('.scan-cleanup-activity-fill')).toHaveLength(1);
        expect(meter?.querySelector<HTMLElement>('.scan-cleanup-activity-fill')?.style.width).toBe('25%');
        const progressbar = meter?.querySelector('[role="progressbar"]');
        expect(progressbar?.getAttribute('aria-valuenow')).toBe('25');
        expect(progressbar?.getAttribute('aria-valuetext')).toContain('Cleanup queued');
    });

    it('lists only the steps of the current job and explains a queued cleanup in the details', () => {
        const activity = ref(analysisActivity(98, 392, {rasterizedUnits: 112}, true));
        const harness = mount(defineComponent(() => () => h(ScanCleanupActivityMeter, {activity: activity.value})));
        const details = harness.host.querySelector('.scan-cleanup-activity-details');

        expect(
            Array.from(details?.querySelectorAll<HTMLElement>('.scan-cleanup-activity-step') ?? []).map((step) => step.dataset.step),
        ).toEqual(['read', 'detect', 'compare']);
        expect(details?.querySelector('.scan-cleanup-activity-queued-hint')?.textContent).toContain(
            'Cleanup is queued and will start when analysis finishes.',
        );
        expect(details?.querySelector('[data-step="read"] .scan-cleanup-activity-step-count')?.textContent).toBe('112 of 392 pages');
    });

    it('lists only the run steps once cleanup takes over from analysis', async () => {
        const activity = ref(analysisActivity(98, 392, {rasterizedUnits: 112}, true));
        const harness = mount(defineComponent(() => () => h(ScanCleanupActivityMeter, {activity: activity.value})));
        activity.value = runActivity({
            completedUnits: 3,
            totalUnits: 392,
            percent: 10,
        });
        await nextTick();

        expect(
            Array.from(harness.host.querySelectorAll<HTMLElement>('.scan-cleanup-activity-step')).map((step) => [
                step.dataset.step,
                step.dataset.state,
            ]),
        ).toEqual([
            ['prepare', 'done'],
            ['clean', 'active'],
            ['build', 'waiting'],
            ['open', 'waiting'],
        ]);
        expect(harness.host.querySelector('.scan-cleanup-activity-queued')).toBeNull();
        expect(harness.host.querySelector('.scan-cleanup-activity-queued-hint')).toBeNull();
    });

    it('finishes with a stable user phase instead of object counts or a false percentage', () => {
        const harness = mount(
            defineComponent(
                () => () =>
                    h(
                        ScanCleanupToolbar,
                        toolbarProps({
                            activity: runActivity({
                                stage: 'assembling',
                                completedUnits: 98,
                                totalUnits: 316,
                                percent: 98,
                            }),
                            canRun: false,
                            isRunning: true,
                        }),
                    ),
            ),
        );
        const meter = harness.host.querySelector(SCAN_CLEANUP_RUN_METER_SELECTOR);

        expect(meter?.querySelector('.scan-cleanup-activity-detail')?.textContent).toBe('Building PDF');
        expect(meter?.textContent).not.toContain('316');
        expect(meter?.textContent).not.toMatch(/\b98%\b/);
        // Building has no measured size, so the bar sweeps instead of
        // showing a synthetic fill.
        expect(meter?.querySelector('[role="progressbar"]')?.getAttribute('aria-valuenow')).toBeNull();
        expect(meter?.querySelector('.scan-cleanup-activity-fill.is-indeterminate')).not.toBeNull();
    });

    it('shows the B&W threshold only for bilevel output', async () => {
        const settings = reactive({
            preserveOriginalQuality: false,
            layoutMode: 'auto' as const,
            outputMode: 'bw' as 'auto' | 'bw' | 'grayscale' | 'color' | 'mixed',
            readingOrder: 'ltr' as const,
            thickness: 0,
            crop: true,
            matchPageSize: true,
            pageAlignment: 'center' as const,
            marginsMm: {
                leftMm: 0,
                topMm: 0,
                rightMm: 0,
                bottomMm: 0,
            },
            despeckle: true,
            skipBlankPages: false,
            pageOverrides: {},
        });
        const scope = ref<'all' | 'page' | 'selected'>('all');
        const harness = mount(defineComponent({setup: () => () => h(ScanCleanupSettingsPanel, settingsPanelProps(settings, scope.value))}));

        const slider = harness.host.querySelector('[aria-label="B&W threshold"]');
        expect(slider).not.toBeNull();
        for (const mode of ['grayscale', 'color', 'bw'] as const) {
            settings.outputMode = mode;
            await nextTick();
            expect(harness.host.querySelector('[aria-label="B&W threshold"]') !== null).toBe(mode === 'bw');
        }
    });

    it('enables the B&W threshold and speckle removal when a page is black and white under a gray or color document', async () => {
        const settings = reactive({
            preserveOriginalQuality: false,
            layoutMode: 'auto' as const,
            outputMode: 'grayscale' as 'grayscale' | 'color',
            readingOrder: 'ltr' as const,
            thickness: 0,
            crop: true,
            matchPageSize: true,
            pageAlignment: 'center' as const,
            marginsMm: {
                leftMm: 0,
                topMm: 0,
                rightMm: 0,
                bottomMm: 0,
            },
            despeckle: true,
            skipBlankPages: false,
            pageOverrides: {} as TScanCleanupPageOverrides,
        });
        const totalPages = ref(5);
        const harness = mount(
            defineComponent({
                setup: () => () => h(ScanCleanupSettingsPanel, settingsPanelProps(settings, 'all', {totalPages: totalPages.value})),
            }),
        );
        const disabled = () => ({
            thickness: harness.host.querySelector('[aria-label="B&W threshold"]') === null,
            despeckle: harness.host.querySelector<HTMLSelectElement>('select:has(option[value="cautious"])') === null,
        });
        expect(disabled()).toEqual({
            thickness: true,
            despeckle: true,
        });
        for (const outputMode of ['grayscale', 'color'] as const) {
            settings.outputMode = outputMode;
            settings.pageOverrides = {'4': createScanCleanupPageOverride({outputModeOverride: 'bw'})};
            totalPages.value = 5;
            await nextTick();
            expect(disabled()).toEqual({
                thickness: false,
                despeckle: false,
            });
            totalPages.value = 2;
            await nextTick();
            expect(disabled(), 'removed pages cannot enable B&W controls').toEqual({
                thickness: true,
                despeckle: true,
            });
            settings.pageOverrides = {'2': createScanCleanupPageOverride({outputModeOverride: 'bw'})};
            await nextTick();
            expect(disabled(), `a B&W page under a ${outputMode} document`).toEqual({
                thickness: false,
                despeckle: false,
            });
            settings.pageOverrides = {
                '2': createScanCleanupPageOverride({
                    outputModeOverride: 'bw',
                    excluded: true,
                }),
            };
            await nextTick();
            expect(disabled(), 'an excluded B&W page is not output').toEqual({
                thickness: true,
                despeckle: true,
            });
        }
    });

    describe('B&W threshold', () => {
        function thresholdSettings(values: {outputMode?: 'auto' | 'bw' | 'grayscale' | 'color' | 'mixed'; thickness?: number} = {}) {
            return reactive({
                preserveOriginalQuality: false,
                layoutMode: 'auto' as const,
                outputMode: values.outputMode ?? 'bw',
                readingOrder: 'ltr' as const,
                thickness: values.thickness ?? 0,
                crop: true,
                matchPageSize: true,
                pageAlignment: 'center' as const,
                marginsMm: {
                    leftMm: 0,
                    topMm: 0,
                    rightMm: 0,
                    bottomMm: 0,
                },
                despeckle: true,
                skipBlankPages: false,
                pageOverrides: {} as TScanCleanupPageOverrides,
            });
        }

        function mountThreshold(
            settings: ReturnType<typeof thresholdSettings>,
            previewOutputMode: Ref<'bw' | 'mixed' | 'grayscale' | 'color' | undefined> = ref('bw'),
            totalPages = ref(392),
        ) {
            const harness = mount(
                defineComponent({
                    setup: () => () =>
                        h(
                            ScanCleanupSettingsPanel,
                            settingsPanelProps(settings, 'all', {
                                previewOutputMode: previewOutputMode.value,
                                totalPages: totalPages.value,
                            }),
                        ),
                }),
            );
            const host = harness.host;
            return {
                host,
                row: () => host.querySelector<HTMLElement>('[data-bw-threshold]'),
                slider: () => host.querySelector<HTMLElement>('[aria-label="B&W threshold"]'),
                note: () => host.querySelector<HTMLElement>('[data-bw-threshold-note]')?.textContent ?? null,
                trigger: () => host.querySelector<HTMLButtonElement>('.scan-cleanup-advanced-toggle')!,
                badge: () => host.querySelector<HTMLElement>('[data-advanced-badge]'),
            };
        }

        // What a screen reader names the trigger: its text, minus what it hides.
        function accessibleText(element: Element): string {
            return [...element.childNodes]
                .map((node) => {
                    if (node.nodeType === Node.TEXT_NODE) {
                        return node.textContent ?? '';
                    }
                    return node instanceof Element && node.getAttribute('aria-hidden') !== 'true' ? accessibleText(node) : '';
                })
                .join('')
                .trim();
        }

        it('lives in Advanced, after Binarization and before Speckle removal, with its signed scale', () => {
            const view = mountThreshold(thresholdSettings({thickness: -3}));

            expect(view.host.querySelector('[data-settings-group="output"] [aria-label="B&W threshold"]')).toBeNull();
            const advanced = view.host.querySelector('.scan-cleanup-advanced-content')!;
            const fields = [...advanced.children];
            const binarization = fields.findIndex((field) => field.querySelector('select:has(option[value="otsu"])') !== null);
            const threshold = fields.indexOf(view.row()!);
            const despeckle = fields.findIndex((field) => field.querySelector('select:has(option[value="cautious"])') !== null);
            expect(binarization).toBeGreaterThanOrEqual(0);
            expect(threshold).toBe(binarization + 1);
            expect(despeckle).toBe(threshold + 1);
            expect(view.row()?.querySelector('.scan-cleanup-field-name')?.textContent).toBe('B&W threshold');
            expect(view.row()?.querySelector('[data-bw-threshold-value]')?.textContent).toBe('-3');
            expect(view.row()?.querySelector('.scan-cleanup-bw-threshold-scale')?.textContent).toBe('Less inkMore ink');
        });

        it('says what the threshold does to the page on screen', async () => {
            const previewOutputMode = ref<'bw' | 'mixed' | 'grayscale' | 'color' | undefined>('bw');
            const view = mountThreshold(thresholdSettings({outputMode: 'auto'}), previewOutputMode);
            const expected = {
                bw: null,
                mixed: null,
                grayscale: 'This page uses Grayscale. The B&W threshold has no effect on this page.',
                color: 'This page uses Color. The B&W threshold has no effect on this page.',
            } as const;

            for (const [mode, note] of Object.entries(expected) as Array<[keyof typeof expected, string | null]>) {
                previewOutputMode.value = mode;
                await nextTick();
                expect(view.note(), mode).toBe(note);
                const describedBy = view.slider()?.getAttribute('aria-describedby');
                expect(describedBy ? view.host.querySelector(`[id="${describedBy}"]`)?.textContent : null, mode).toBe(note);
                expect(view.slider(), `${mode} keeps the document slider editable`).not.toBeNull();
            }

            // Auto has not decided the page yet: say so, then follow the decision.
            previewOutputMode.value = undefined;
            await nextTick();
            expect(view.note()).toBe('Output mode is undetermined for this page.');
            previewOutputMode.value = 'grayscale';
            await nextTick();
            expect(view.note()).toBe(expected.grayscale);
            previewOutputMode.value = 'bw';
            await nextTick();
            expect(view.note()).toBeNull();
        });

        it('keeps a saved threshold in reach after every page leaves black and white, until it is back at 0', async () => {
            const settings = thresholdSettings({outputMode: 'grayscale', thickness: 2});
            const view = mountThreshold(settings, ref('grayscale'));

            expect(view.slider()).not.toBeNull();
            expect(view.row()?.querySelector('[data-bw-threshold-value]')?.textContent).toBe('+2');
            expect(view.note()).toBe('This page uses Grayscale. The B&W threshold has no effect on this page.');

            settings.outputMode = 'color';
            await nextTick();
            expect(view.slider()).not.toBeNull();

            settings.thickness = 0;
            await nextTick();
            expect(view.row(), 'nothing left to reset, and no page can use it').toBeNull();
        });

        it('stays available document-wide while another page is black and white', async () => {
            const settings = thresholdSettings({outputMode: 'bw'});
            settings.pageOverrides = {'1': createScanCleanupPageOverride({outputModeOverride: 'grayscale'})};
            const view = mountThreshold(settings, ref('grayscale'), ref(2));

            expect(view.slider()).not.toBeNull();
            expect(view.note()).toBe('This page uses Grayscale. The B&W threshold has no effect on this page.');
        });

        it('marks a changed threshold on the closed Advanced trigger without renaming it', async () => {
            const settings = thresholdSettings({thickness: 2});
            const view = mountThreshold(settings);

            expect(view.trigger().getAttribute('aria-expanded')).toBe('false');
            expect(view.row()?.closest('[hidden]'), 'Advanced starts closed').not.toBeNull();
            expect(view.badge()?.textContent).toBe('B&W threshold: +2');
            expect(view.badge()?.getAttribute('aria-hidden')).toBe('true');
            expect(accessibleText(view.trigger())).toBe('Advanced');
            expect(view.trigger().getAttribute('aria-describedby')).toBe(view.badge()?.id);

            view.trigger().click();
            await nextTick();
            expect(view.trigger().getAttribute('aria-expanded')).toBe('true');
            expect(view.row()?.closest('[hidden]')).toBeNull();
            expect(view.badge(), 'the open section shows the value itself').toBeNull();
            expect(view.trigger().hasAttribute('aria-describedby')).toBe(false);

            view.trigger().click();
            await nextTick();
            expect(view.badge()?.textContent).toBe('B&W threshold: +2');

            settings.thickness = -3;
            await nextTick();
            expect(view.badge()?.textContent).toBe('B&W threshold: -3');

            settings.thickness = 0;
            await nextTick();
            expect(view.badge()).toBeNull();
            expect(view.trigger().hasAttribute('aria-describedby')).toBe(false);
            expect(accessibleText(view.trigger())).toBe('Advanced');
        });
    });

    it('commits a manually entered margin through the settings control', async () => {
        const settings = reactive({
            preserveOriginalQuality: false,
            layoutMode: 'auto' as const,
            outputMode: 'auto' as const,
            readingOrder: 'ltr' as const,
            thickness: 0,
            crop: true,
            matchPageSize: true,
            pageAlignment: 'center' as const,
            marginsMm: {
                leftMm: 5,
                topMm: 5,
                rightMm: 5,
                bottomMm: 5,
            },
            despeckle: true,
            skipBlankPages: false,
            pageOverrides: {},
        });
        const updateMargin = vi.fn((target: keyof typeof settings.marginsMm, value: number) => {
            settings.marginsMm[target] = value;
        });
        const harness = mount(
            defineComponent({
                setup: () => () =>
                    h(
                        ScanCleanupSettingsPanel,
                        Object.assign(
                            settingsPanelProps(settings, 'all', {
                                marginsLinked: false,
                                margins: {
                                    empty: false,
                                    mixed: false,
                                    value: settings.marginsMm,
                                },
                            }),
                            {'onUpdate-margin': updateMargin},
                        ),
                    ),
            }),
        );

        const top = harness.host.querySelector<HTMLInputElement>('[data-margin-side="topMm"]');
        expect(top).not.toBeNull();
        top!.value = '25';
        top!.dispatchEvent(new Event('change', {bubbles: true}));
        await nextTick();

        expect(updateMargin).toHaveBeenCalledWith('topMm', 25);
        expect(settings.marginsMm.topMm).toBe(25);

        for (const invalidValue of ['', '-1', '26']) {
            top!.value = invalidValue;
            top!.dispatchEvent(new Event('change', {bubbles: true}));
        }
        await nextTick();

        expect(updateMargin).toHaveBeenCalledTimes(1);
        expect(settings.marginsMm.topMm).toBe(25);
    });

    it('rejects dewarp depths outside the executable range', async () => {
        const settings = reactive({
            preserveOriginalQuality: false,
            layoutMode: 'auto' as const,
            outputMode: 'auto' as const,
            readingOrder: 'ltr' as const,
            thickness: 0,
            crop: true,
            matchPageSize: true,
            pageAlignment: 'center' as const,
            marginsMm: {
                leftMm: 5,
                topMm: 5,
                rightMm: 5,
                bottomMm: 5,
            },
            despeckle: true,
            autoDewarp: true,
            autoDewarpDepth: undefined as number | undefined,
            skipBlankPages: false,
            pageOverrides: {},
        });
        const updateSetting = vi.fn((key: string, value: unknown) => {
            if (key === 'autoDewarpDepth') {
                settings.autoDewarpDepth = value as number;
            }
        });
        const harness = mount(
            defineComponent({
                setup: () => () =>
                    h(ScanCleanupSettingsPanel, Object.assign(settingsPanelProps(settings, 'all'), {'onUpdate-setting': updateSetting})),
            }),
        );

        const depth = harness.host.querySelector<HTMLInputElement>('[aria-label="Page curvature depth"]');
        expect(depth).not.toBeNull();
        for (const invalidValue of ['0.4', '4.1']) {
            depth!.value = invalidValue;
            depth!.dispatchEvent(new Event('input', {bubbles: true}));
        }
        await nextTick();
        expect(updateSetting).not.toHaveBeenCalledWith('autoDewarpDepth', expect.anything());

        depth!.value = '1.8';
        depth!.dispatchEvent(new Event('input', {bubbles: true}));
        await nextTick();
        expect(updateSetting).toHaveBeenCalledWith('autoDewarpDepth', 1.8);
    });

    it('starts the deskew stepper at the neutral angle and states the range it accepts', async () => {
        const settings = reactive({
            preserveOriginalQuality: false,
            layoutMode: 'auto' as const,
            outputMode: 'auto' as const,
            readingOrder: 'ltr' as const,
            thickness: 0,
            crop: true,
            matchPageSize: true,
            pageAlignment: 'center' as const,
            marginsMm: {
                leftMm: 0,
                topMm: 0,
                rightMm: 0,
                bottomMm: 0,
            },
            despeckle: true,
            skipBlankPages: false,
            pageOverrides: {},
        });
        const manualSkew = ref<{
            empty: boolean;
            mixed: boolean;
            value: number | undefined;
        }>({
            empty: false,
            mixed: false,
            value: undefined,
        });
        const updateManualSkew = vi.fn();
        const harness = mount(
            defineComponent({
                setup: () => () =>
                    h(
                        ScanCleanupSettingsPanel,
                        settingsPanelProps(settings, 'page', {
                            manualSkew: manualSkew.value,
                            detectedSkewDegrees: 2.34,
                            onUpdateManualSkew: updateManualSkew,
                        }),
                    ),
            }),
        );

        const entry = () => harness.host.querySelector<HTMLInputElement>('[aria-label="Deskew angle (-15° to 15°)"]');
        expect(entry()).not.toBeNull();
        // Automatic used to bind null, and a null number field steps to its
        // minimum: the first press landed on -15° and never came back.
        expect(entry()?.value).toBe('2.3');
        entry()?.dispatchEvent(new Event('blur'));
        await nextTick();
        expect(updateManualSkew).not.toHaveBeenCalled();
        entry()!.value = '0';
        entry()!.dispatchEvent(new Event('input', {bubbles: true}));
        entry()!.dispatchEvent(new Event('change', {bubbles: true}));
        await nextTick();
        expect(updateManualSkew).toHaveBeenCalledWith(0);
        expect(entry()?.getAttribute('placeholder')).toBeNull();

        manualSkew.value = {
            empty: false,
            mixed: false,
            value: 4.2,
        };
        await nextTick();
        expect(entry()?.value).toBe('4.2');
        expect(harness.host.querySelector('[data-auto-value-state="manual"]')?.textContent).toContain('+4.2°');

        manualSkew.value = {
            empty: false,
            mixed: true,
            value: undefined,
        };
        await nextTick();
        expect(entry()?.value).toBe('');
        expect(entry()?.getAttribute('increment-disabled')).toBe('true');
    });
});
