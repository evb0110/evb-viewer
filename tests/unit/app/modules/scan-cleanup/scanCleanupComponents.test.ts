// @vitest-environment happy-dom

import type { Affine } from '@contracts/scan-cleanup/nativeWire.generated';
import type { TScanCleanupPageOverrides } from '@contracts/scan-cleanup/domain';
import { FULL_SCAN_CLEANUP_SUPPORT } from '@contracts/scan-cleanup/scanCleanupPlatformFeature';
import type * as TViMockOriginalModule from '@app/composables/useTypedI18n';
import type * as scanCleanupWorkspaceSessionModule from '@app/modules/scan-cleanup/composables/useScanCleanupWorkspaceSession';

import { afterEach, describe, expect, it, onTestFinished, vi } from 'vitest';
import { createApp, computed, defineComponent, h, nextTick, reactive, provide, ref, shallowRef, unref, type Ref, type PropType } from 'vue';
import type { IFailureToastAction } from '@app/composables/useFailureToast';
import EN_MESSAGES from '@i18n-app/messages/en';
import type {
    IScanCleanupCapability,
    TScanCleanupDetectionJobState,
    IScanCleanupManualZones,
    IScanCleanupNormalizedSplit,
    TScanCleanupPageAlignment,
    IScanCleanupPreviewResult,
    IScanCleanupRawPreviewResult,
    TScanCleanupProgress,
} from '@contracts/scan-cleanup/electronApiScanCleanup';
import { requireDocumentRef } from '@contracts/documentRef';
import { requireJobId } from '@contracts/shared';
import { requireEpochMs } from '@contracts/timestamps';
import type { TJobId } from '@contracts/shared';
import { requirePageNumber } from '@contracts/pageNumbers';
import { createScanCleanupPageOverride, getScanCleanupPageOverride } from '@contracts/scan-cleanup/scanCleanupPageOverrides';
import { useWorkspaceCommandLedger } from '@app/modules/workspace-shell/composables/useWorkspaceCommandLedger';
import { workspaceCommandSinkKey } from '@app/types/workspaceCommand';
import { useScanCleanupSelection } from '@app/modules/scan-cleanup/composables/useScanCleanupSelection';
import ScanCleanupPreviewPane from '@app/modules/scan-cleanup/components/preview/PreviewShell.vue';
import ZoneEditorOverlay from '@app/modules/scan-cleanup/components/preview/ZoneEditorOverlay.vue';
import ScanCleanupWorkspace from '@app/modules/scan-cleanup/components/ScanCleanupWorkspace.vue';
import { resolveScanCleanupActivity } from '@app/modules/scan-cleanup/runtime/resolveScanCleanupActivity';
import AppSlider from '@app/components/AppSlider.vue';
import ScanCleanupSettingsPanel from '@app/modules/scan-cleanup/components/settings/ScanCleanupSettingsPanel.vue';
import { useScanCleanupDocumentSettings } from '@app/modules/scan-cleanup/composables/useScanCleanupDocumentSettings';
import {
    flushScanCleanupDocumentPreferencesStore,
    resetScanCleanupPreferencesStore,
} from '@app/modules/scan-cleanup/runtime/scanCleanupPreferencesStore';
import type { IScanCleanupTabSessionState } from '@app/modules/workspace-shell/tabs/tabSessionStoreTypes';
import type { IDocumentRenderLease } from '@app/modules/document-viewer/source/documentPageSource';

const workspaceSession = vi.hoisted(() => ({ value: null as Record<string, unknown> | null }));
const realWorkspaceSession = vi.hoisted(() => ({
    create: null as typeof scanCleanupWorkspaceSessionModule.useScanCleanupWorkspaceSession | null,
    value: null as ReturnType<typeof scanCleanupWorkspaceSessionModule.useScanCleanupWorkspaceSession> | null,
}));
const realWorkspaceFindings = vi.hoisted(() => ({ value: false }));
const realWorkspaceSizeFinding = vi.hoisted(() => ({ value: false }));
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
                    textAxisByPage: computed(() => new Map([[1, { sideways: true, confidence: 0.98 }]])),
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
                                        suggestedKeepHalf: { side: 'right' as const, cutterRatio: 0.42 },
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
                loadingDocument: session.loadingDocument ?? computed(() => false),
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
                scheduledPending: session.detectionScheduledPending ?? computed(() => false),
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
                starting: session.starting ?? computed(() => false),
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
                    const running = (session.isRunning as { value: boolean }).value;
                    return resolveScanCleanupActivity({
                        detection: {
                            pending: (session.detectionPending as { value: boolean }).value,
                            progress: (session.detectionJobProgress as { value: TScanCleanupProgress | null } | undefined)?.value ?? null,
                            analyzedPages: detectionProgress.completedUnits,
                            totalPages: detectionProgress.totalUnits,
                            calibrating: false,
                        },
                        run: running
                            ? {
                                  waitingForDetection: (session.waitingForDetection as { value: boolean } | undefined)?.value ?? false,
                                  starting: false,
                                  progress: {
                                      stage: 'rendering',
                                      ...(session.jobProgress as { value: Partial<TScanCleanupProgress> }).value,
                                  } as TScanCleanupProgress,
                                  committing: (session.finishing as { value: boolean } | undefined)?.value ?? false,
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
    'scanCleanup.groups.layout': 'Layout',
    'scanCleanup.groups.cropAndSize': 'Crop and size',
    'scanCleanup.groups.pageSettings': 'Page settings',
    'scanCleanup.groups.documentSettings': 'Document settings',
    ...flattenMessages('scanCleanup.pageSize', EN_MESSAGES.scanCleanup.pageSize),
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
    setup(props, { attrs, slots }) {
        return () =>
            h(
                'button',
                {
                    ...attrs,
                    disabled: props.disabled,
                    type: 'button',
                },
                [props.icon ? h('span', { 'data-icon': props.icon }) : null, ...(slots.default?.() ?? []), props.label],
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
        (props, { attrs, emit }) =>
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
                ).map((item) => h('option', { value: item.value }, item.label)),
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
        (props, { attrs, emit }) =>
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
        (props, { attrs, emit }) =>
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
const SliderStub = defineComponent({
    inheritAttrs: false,
    props: {
        disabled: Boolean,
        max: {
            type: Number,
            default: 100,
        },
        min: {
            type: Number,
            default: 0,
        },
        modelValue: {
            type: Number,
            default: 0,
        },
        step: {
            type: Number,
            default: 1,
        },
    },
    emits: ['update:modelValue'],
    setup:
        (props, { attrs, emit }) =>
        () =>
            h('input', {
                ...attrs,
                disabled: props.disabled,
                max: props.max,
                min: props.min,
                step: props.step,
                type: 'range',
                value: String(props.modelValue),
                onInput: (event: Event) => emit('update:modelValue', Number((event.target as HTMLInputElement).value)),
            }),
});
const SlotStub = defineComponent({
    setup:
        (_props, { slots }) =>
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
        (props, { attrs, slots }) =>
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
        (_props, { slots }) =>
        () =>
            h('span', { 'data-ui-badge': '' }, slots.default?.()),
});
const IconStub = defineComponent({ setup: () => () => h('span', { 'data-ui-icon': '' }) });
const SkeletonStub = defineComponent({ setup: () => () => h('span', { 'data-ui-skeleton': '' }) });
const retainPopoverContentOnClose = ref(false);
const PopoverStub = defineComponent({
    props: {
        open: {
            type: Boolean,
            default: undefined,
        },
    },
    emits: ['update:open'],
    setup(props, { emit, slots }) {
        const localOpen = ref(false);
        let opened = false;
        const isOpen = computed(() => (props.open === undefined ? localOpen.value : props.open));
        const setOpen = (next: boolean) => {
            if (props.open === undefined) {
                localOpen.value = next;
            }
            emit('update:open', next);
        };
        return () => {
            if (isOpen.value) {
                opened = true;
            }
            const showContent = isOpen.value || (opened && retainPopoverContentOnClose.value);
            return h('span', [
                h(
                    'span',
                    {
                        onClick: (event: MouseEvent) => {
                            if (event.target instanceof Element && event.target.closest('button:disabled')) {
                                return;
                            }
                            setOpen(!isOpen.value);
                        },
                    },
                    slots.default?.({ open: isOpen.value }),
                ),
                showContent ? slots.content?.({ close: () => setOpen(false) }) : null,
            ]);
        };
    },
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
        (props, { attrs, emit }) =>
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
        (props, { slots }) =>
        () =>
            h('div', [
                slots.default?.(),
                // Like the real menu, it takes one list of entries or a list of groups.
                h(
                    'div',
                    { role: 'menu' },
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
    props: { open: Boolean },
    emits: ['update:open'],
    setup:
        (props, { emit, slots }) =>
        () =>
            h('div', [
                h('div', { onClick: () => emit('update:open', !props.open) }, slots.default?.({ open: props.open })),
                h('div', { hidden: !props.open }, slots.content?.()),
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
        (props, { emit }) =>
        () =>
            h(
                'div',
                { role: 'tablist' },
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
                    ...props.actions.map((action) => h('button', { onClick: action.onClick }, action.label)),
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
    app.component('UModal', SlotStub);
    app.component('UPopover', PopoverStub);
    app.component('UProgress', SlotStub);
    app.component('USelect', SelectStub);
    app.component('AppSlider', AppSlider);
    app.component('USkeleton', SkeletonStub);
    app.component('USlider', SliderStub);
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

// A page's findings open from their one-line summary.
async function expandPageFindings(host: HTMLElement) {
    host.querySelector<HTMLButtonElement>('[data-page-findings-summary]')!.click();
    await nextTick();
}

function mockPreviewGeometry(host: HTMLElement, canvasRects: DOMRect[]) {
    vi.spyOn(host.querySelector<HTMLElement>('.preview-surface')!, 'getBoundingClientRect').mockReturnValue(domRect(0, 0, 1000, 800));
    vi.spyOn(host.querySelector<HTMLElement>('.cutter-stage')!, 'getBoundingClientRect').mockReturnValue(domRect(0, 0, 1000, 800));
    host.querySelectorAll<HTMLElement>('.uniform-canvas').forEach((canvas, index) => {
        vi.spyOn(canvas, 'getBoundingClientRect').mockReturnValue(canvasRects[index] ?? domRect(0, 0, 500, 800));
    });
}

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
    const { useScanCleanupWorkspaceSession } = await vi.importActual<typeof scanCleanupWorkspaceSessionModule>(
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
    it('follows copied output defaults without showing a page override', async () => {
        const harness = await mountRealWorkspace('copied-output-default');
        const { settings, selection } = harness.session;
        settings.values.outputMode = 'grayscale';
        selection.updatePageOverride(1, createScanCleanupPageOverride({ outputModeOverride: 'color' }));
        selection.applyLeaderOverrides('all');
        selection.selectPage(2, 'single', [1, 2]);
        selection.setSettingsTab('pages');
        await nextTick();
        const select = harness.host.querySelector<HTMLSelectElement>('[data-page-output]')!;
        expect(select.value).toBe('auto');
        expect(select.selectedOptions[0]?.textContent).toBe('Follow document · Color');
        expect(harness.host.querySelector('[data-override-marker="output-mode"]')).toBeNull();
        select.value = 'auto';
        select.dispatchEvent(new Event('change', { bubbles: true }));
        await nextTick();
        expect(select.value).toBe('auto');
        expect(select.selectedOptions[0]?.textContent).toBe('Follow document · Color');
        expect(harness.host.querySelector('[data-override-marker="output-mode"]')).toBeNull();
        select.value = 'grayscale';
        select.dispatchEvent(new Event('change', { bubbles: true }));
        await nextTick();
        expect(select.value).toBe('grayscale');
        expect(select.selectedOptions[0]?.textContent).toBe('Grayscale');
        expect(harness.host.querySelector('[data-override-marker="output-mode"]')).not.toBeNull();
        select.value = 'auto';
        select.dispatchEvent(new Event('change', { bubbles: true }));
        await nextTick();
        expect(select.value).toBe('auto');
        expect(select.selectedOptions[0]?.textContent).toBe('Follow document · Color');
        expect(harness.host.querySelector('[data-override-marker="output-mode"]')).toBeNull();
        expect(
            getScanCleanupPageOverride(settings.values.pageOverrides, requirePageNumber(2), settings.values.pageOverrideDefaults)
                .outputModeOverride,
        ).toBe('color');
    });

    it.each([
        ['single', 'layoutOverride', 'single', 'low layout confidence'],
        ['rotate-left', 'rotationDegrees', 270, 'Text appears sideways'],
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
        // The summary names the first finding; the rest open with it.
        await expandPageFindings(harness.host);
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

    describe('layout and matched-size findings', () => {
        it('clears the layout finding with an explicit layout, keeps the size question, and restores both on undo', async () => {
            realWorkspaceSizeFinding.value = true;
            const ledger = useWorkspaceCommandLedger();
            const harness = await mountRealWorkspace('size-finding-undo', ledger);
            harness.session.selection.setSettingsTab('pages');
            await nextTick();
            const finding = () => harness.host.querySelector<HTMLElement>('[data-page-finding]');
            await expandPageFindings(harness.host);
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
            const kept = () => ({ layoutOverride: override().layoutOverride, manualSplit: override().manualSplit });

            await expandPageFindings(harness.host);
            harness.host.querySelector<HTMLButtonElement>('[data-page-finding-action="keep-right"]')!.click();
            await nextTick();
            // Keeping the right half at the middle would slice the column
            // that starts before it; the verified cut keeps all of it.
            expect(kept()).toEqual({ layoutOverride: 'keep-right', manualSplit: { xNormalized: 0.42, rotationDegrees: 0 } });

            await ledger.undoTimeline();
            await nextTick();
            expect(kept()).toEqual({ layoutOverride: 'auto', manualSplit: null });
            await ledger.redoTimeline();
            await nextTick();
            expect(kept()).toEqual({ layoutOverride: 'keep-right', manualSplit: { xNormalized: 0.42, rotationDegrees: 0 } });
        });
    });

    it('undoes a multi-page exclusion in one step', async () => {
        const ledger = useWorkspaceCommandLedger();
        const harness = await mountRealWorkspace('group-exclusion-undo', ledger);
        const { settings, selection } = harness.session;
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
        const { settings, selection } = harness.session;
        const originalMargins = { ...settings.values.marginsMm };
        const inherited = {
            leftMm: 13,
            topMm: 13,
            rightMm: 13,
            bottomMm: 13,
        };
        settings.editDocumentSettings([], () => {
            settings.values.pageOverrideDefaults = createScanCleanupPageOverride({ marginsMm: inherited });
        });
        settings.values.pageOverrides['2'] = createScanCleanupPageOverride({ rotationDegrees: 90 });
        selection.setSettingsTab('document');
        settings.setMarginsLinked(true);
        await nextTick();
        const margin = harness.host.querySelector<HTMLInputElement>('[data-margin-side="all"]')!;
        expect(margin.value).toBe('13');
        margin.value = '20';
        margin.dispatchEvent(new Event('input', { bubbles: true }));
        margin.dispatchEvent(new Event('change', { bubbles: true }));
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
        expect(updatePageOverride).toHaveBeenCalledWith(2, expect.objectContaining({ outputModeOverride: 'mixed' }));
    });

    it('restores the saved cleanup page and Original mode when the reader is on another page', async () => {
        const { useScanCleanupWorkspaceSession } = await vi.importActual<typeof scanCleanupWorkspaceSessionModule>(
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
            pageOverrideDefaults: createScanCleanupPageOverride({ rotationDegrees: 90 }),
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
                    label: EN_MESSAGES.scanCleanup.layout.auto,
                },
                {
                    value: 'force-single',
                    label: EN_MESSAGES.scanCleanup.layout.single,
                },
                {
                    value: 'force-two-page',
                    label: EN_MESSAGES.scanCleanup.layout.twoPage,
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
        layout.dispatchEvent(new Event('change', { bubbles: true }));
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
        const placementTrigger = harness.host.querySelector<HTMLButtonElement>('[data-placement-trigger]')!;
        expect(outputMode).not.toBeNull();
        expect(placementTrigger).not.toBeNull();
        expect(placementTrigger.getAttribute('aria-expanded')).toBe('false');
        expect(harness.host.querySelector('[role="radiogroup"][aria-label="Content placement"]')).toBeNull();
        placementTrigger.click();
        await nextTick();
        expect(placementTrigger.getAttribute('aria-expanded')).toBe('true');
        expect(harness.host.querySelector('[role="radiogroup"][aria-label="Content placement"]')).not.toBeNull();
        placementTrigger.click();
        await nextTick();
        expect(harness.host.querySelector('[role="radiogroup"][aria-label="Content placement"]')).toBeNull();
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
        layout.dispatchEvent(new Event('change', { bubbles: true }));
        await nextTick();
        expect(getScanCleanupPageOverride(pageOverrides, requirePageNumber(1), undefined).layoutOverride).toBe('keep-right');
        expect(getScanCleanupPageOverride(pageOverrides, requirePageNumber(2), undefined).layoutOverride).toBe('keep-right');
        expect({
            layoutMode: settings.layoutMode,
            outputMode: settings.outputMode,
            pageAlignment: settings.pageAlignment,
        }).toEqual(documentDefaults);
        expect(
            harness.host.querySelector('[aria-label="Page layout"]')?.closest('[data-settings-field="layout"]')?.textContent,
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
        layout.dispatchEvent(new Event('change', { bubbles: true }));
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
        leftMarginField.dispatchEvent(new Event('input', { bubbles: true }));
        leftMarginField.dispatchEvent(new Event('change', { bubbles: true }));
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
        const previewResult = spreadPreviewResult();
        const harness = mount(
            defineComponent({
                setup: () => () =>
                    h(ScanCleanupPreviewPane, {
                        result: previewResult,
                        rawResult: previewResult,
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
                clientX: 500,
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
        const originalImg = harness.host.querySelector<HTMLImageElement>('.raw-preview img')!;
        const underlay = harness.host.querySelector('.cutter-source-underlay');
        const underlayImg = underlay?.querySelector<HTMLImageElement>('img');
        expect(underlay).not.toBeNull();
        expect(underlayImg?.getAttribute('src')).toBe(originalImg.getAttribute('src'));
        expect(underlayImg?.getAttribute('src')).toMatch(/^blob:/u);
        expect(resultLayer.classList.contains('is-cutter-source-dimmed')).toBe(true);
        expect(resultLayer.classList.contains('is-source-underlay-dimmed')).toBe(true);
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

    it('keeps cutter-source-underlay valid through detached raw loads and removes opaque cover when raw is missing or stale', async () => {
        const resultZero = spreadPreviewResult(2);
        const resultPlusTwo = spreadPreviewResult(2);
        const liveResult = shallowRef<IScanCleanupPreviewResult | null>(resultZero);
        const liveRawResult = shallowRef<IScanCleanupRawPreviewResult | null>(resultZero);
        const transitionKey = ref('page-2:threshold-0');

        const harness = mount(
            defineComponent({
                setup: () => () =>
                    h(ScanCleanupPreviewPane, {
                        result: liveResult.value,
                        resultCurrent: true,
                        resultPresentationKey: transitionKey.value,
                        rawResult: liveRawResult.value,
                        loading: false,
                        error: '',
                        viewMode: 'cleaned',
                        zoneEditing: true,
                        matchPageSize: true,
                        alignment: 'top-center',
                        pageNumber: 2,
                        totalPages: 4,
                        manualSplit: null,
                        readingOrder: 'ltr',
                    }),
            }),
        );

        const resultLayer = harness.host.querySelector<HTMLElement>('.preview-result-layer')!;
        expect(harness.host.querySelector<HTMLImageElement>('.cutter-source-underlay img')?.getAttribute('src')).toMatch(/^blob:/u);
        expect(resultLayer.classList.contains('is-source-underlay-dimmed')).toBe(true);

        // Rapid threshold roundtrip queues superseded incoming raw imgs.
        liveRawResult.value = { ...resultZero, rawImageData: new Uint8Array([10]) };
        await nextTick();
        const staleIncoming1 = harness.host.querySelector<HTMLImageElement>('.raw-preview img.is-incoming')!;

        liveResult.value = resultPlusTwo;
        liveRawResult.value = resultPlusTwo;
        transitionKey.value = 'page-2:threshold-2';
        await nextTick();
        const staleIncoming2 = harness.host.querySelector<HTMLImageElement>('.raw-preview img.is-incoming')!;

        liveResult.value = resultZero;
        liveRawResult.value = resultZero;
        transitionKey.value = 'page-2:threshold-0';
        await nextTick();
        const finalIncoming = harness.host.querySelector<HTMLImageElement>('.raw-preview img.is-incoming')!;
        const finalIncomingUrl = finalIncoming.getAttribute('src')!;
        expect(finalIncomingUrl).toMatch(/^blob:/u);

        // Final incoming loads, then superseded detached incoming imgs fire late load events.
        finalIncoming.dispatchEvent(new Event('load'));
        await nextTick();
        staleIncoming2.dispatchEvent(new Event('load'));
        staleIncoming1.dispatchEvent(new Event('load'));
        await nextTick();

        expect(harness.host.querySelector<HTMLImageElement>('.cutter-source-underlay img')?.getAttribute('src')).toBe(finalIncomingUrl);
        expect(resultLayer.classList.contains('is-source-underlay-dimmed')).toBe(true);

        // Clearing rawResult or holding a stale-page rawResult must remove the
        // opaque underlay container and stop dimming the cleaned page.
        liveRawResult.value = null;
        await nextTick();
        expect(harness.host.querySelector('.cutter-source-underlay')).toBeNull();
        expect(resultLayer.classList.contains('is-source-underlay-dimmed')).toBe(false);

        liveRawResult.value = spreadPreviewResult(1);
        await nextTick();
        expect(harness.host.querySelector('.cutter-source-underlay')).toBeNull();
        expect(resultLayer.classList.contains('is-source-underlay-dimmed')).toBe(false);
    });

    it('keeps an off-center Cleaned cut in place on a stationary handle click and moves it by the drag delta', async () => {
        const commitManualSplit = vi.fn();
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
                        manualSplit: {
                            xNormalized: 0.4,
                            rotationDegrees: 0,
                        },
                        readingOrder: 'ltr',
                        'onUpdate:manualSplit': commitManualSplit,
                    }),
            }),
        );
        mockPreviewGeometry(harness.host, [domRect(0, 0, 500, 800), domRect(500, 0, 500, 800)]);
        const cutter = harness.host.querySelector<HTMLButtonElement>('.cutter-control')!;
        mockPointerCapture(cutter);
        // Cleaned draws the handle in the gap between the pages, 100 px right
        // of the source column the cut is at.
        const press = (clientX: number, pointerId: number) =>
            cutter.dispatchEvent(new PointerEvent('pointerdown', { bubbles: true, clientX, clientY: 400, pointerId }));
        const pointer = (type: 'pointermove' | 'pointerup', clientX: number, pointerId: number) =>
            cutter.dispatchEvent(new PointerEvent(type, { bubbles: true, clientX, clientY: 400, pointerId }));

        press(500, 21);
        await nextTick();
        expect(cutter.style.insetInlineStart).toBe('400px');
        pointer('pointerup', 500, 21);
        await nextTick();
        expect(commitManualSplit).not.toHaveBeenCalled();

        press(500, 22);
        pointer('pointermove', 560, 22);
        await nextTick();
        expect(cutter.style.insetInlineStart).toBe('460px');
        pointer('pointerup', 560, 22);
        expect(commitManualSplit).toHaveBeenCalledOnce();
        expect(commitManualSplit.mock.calls[0]![0].xNormalized).toBeCloseTo(0.46, 10);
    });

    it('records no crop override for a stationary off-center content handle click and resizes by the drag delta', async () => {
        const commitContentBox = vi.fn();
        const result = spreadPreviewResult();
        result.outputs[0]!.metadata.contentBox = {
            xPx: 50,
            yPx: 100,
            widthPx: 400,
            heightPx: 600,
        };
        const harness = mount(
            defineComponent({
                setup: () => () =>
                    h(ScanCleanupPreviewPane, {
                        result,
                        resultCurrent: true,
                        loading: false,
                        error: '',
                        viewMode: 'cleaned',
                        matchPageSize: false,
                        alignment: 'top-center',
                        pageNumber: 1,
                        totalPages: 3,
                        manualSplit: null,
                        readingOrder: 'ltr',
                        'onUpdate:manualContentBox': commitContentBox,
                    }),
            }),
        );
        mockPreviewGeometry(harness.host, [domRect(0, 0, 500, 800), domRect(500, 0, 500, 800)]);
        await nextTick();
        const handle = () => harness.host.querySelector<HTMLButtonElement>('.content-overlay .content-handle.is-e')!;
        mockPointerCapture(handle());
        const pointer = (type: 'pointerdown' | 'pointermove' | 'pointerup', clientX: number, pointerId: number) =>
            handle().dispatchEvent(new PointerEvent(type, { bubbles: true, button: 0, clientX, clientY: 400, pointerId }));

        // 5 px right of the east edge at x = 450.
        pointer('pointerdown', 455, 31);
        pointer('pointerup', 455, 31);
        await nextTick();
        expect(commitContentBox).not.toHaveBeenCalled();

        mockPointerCapture(handle());
        pointer('pointerdown', 455, 32);
        pointer('pointermove', 475, 32);
        pointer('pointerup', 475, 32);
        expect(commitContentBox).toHaveBeenCalledOnce();
        const [half, box] = commitContentBox.mock.calls[0]!;
        expect(half).toBe('left');
        expect(box.xNormalized).toBeCloseTo(0.05, 10);
        expect(box.widthNormalized).toBeCloseTo(0.42, 10);
    });

    it('keeps both crop outlines on the displayed spread while detection revises the same page', async () => {
        const spread = (inset: number) => {
            const result = spreadPreviewResult();
            for (const output of result.outputs) {
                output.metadata.contentBox = { xPx: inset, yPx: 100, widthPx: 400, heightPx: 600 };
            }
            return result;
        };
        const result = shallowRef(spread(50));
        const current = ref(true);
        const settled = ref(false);
        const interrupted = ref(false);
        const page = ref(1);
        const harness = mount(
            defineComponent({
                setup: () => () =>
                    h(ScanCleanupPreviewPane, {
                        result: result.value,
                        resultCurrent: current.value,
                        resultPresentationKey: 'spread',
                        layoutDetectionComplete: settled.value,
                        layoutDetectionInterrupted: interrupted.value,
                        loading: !current.value,
                        error: '',
                        viewMode: 'cleaned',
                        matchPageSize: true,
                        alignment: 'ink',
                        pageNumber: page.value,
                        totalPages: 3,
                        manualSplit: null,
                        readingOrder: 'ltr',
                    }),
            }),
        );
        const outlines = () => Array.from(harness.host.querySelectorAll<HTMLElement>('.content-overlay'));
        const checkFrame = (editable: boolean, left: string) => {
            expect(outlines()).toHaveLength(2);
            for (const box of outlines()) {
                expect(box.style.left).toBe(left);
                expect(box.closest('[inert]') === null).toBe(editable);
            }
            expect(harness.host.querySelector('.cutter-control')?.closest('[inert]') === null).toBe(editable);
        };
        const incoming = () => Array.from(harness.host.querySelectorAll<HTMLImageElement>('.preview-cleaned-pixel-preload'));
        const decode = async (image: HTMLImageElement) => {
            image.dispatchEvent(new Event('load'));
            await nextTick();
        };
        await nextTick();
        checkFrame(true, '10%');
        current.value = false;
        await nextTick();
        checkFrame(false, '10%');

        // An intermediate replan can decode without replacing the page on screen.
        result.value = spread(30);
        current.value = true;
        await nextTick();
        for (const image of incoming()) {
            await decode(image);
        }
        checkFrame(false, '10%');

        // Stop detection with a different plan. The coalesced, decoded
        // frame is now stale; only the latest complete pair may be revealed.
        current.value = false;
        interrupted.value = true;
        await nextTick();
        checkFrame(false, '10%');
        result.value = spread(25);
        current.value = true;
        await nextTick();
        const [partialLeft, partialRight] = incoming();
        await decode(partialLeft!);
        checkFrame(false, '10%');
        await decode(partialRight!);
        checkFrame(true, '5%');

        // Stop can also arrive after the current pair has already decoded.
        interrupted.value = false;
        result.value = spread(30);
        await nextTick();
        for (const image of incoming()) {
            await decode(image);
        }
        checkFrame(false, '5%');
        interrupted.value = true;
        await nextTick();
        checkFrame(true, '6%');

        // The interrupted frame stays provisional. A later detection run
        // can still settle the pair, never just its first decoded half.
        interrupted.value = false;
        settled.value = true;
        result.value = spread(40);
        await nextTick();
        const [left, right] = incoming();
        await decode(left!);
        checkFrame(false, '6%');
        await decode(right!);
        checkFrame(true, '8%');

        page.value = 2;
        current.value = false;
        await nextTick();
        expect(outlines()).toHaveLength(0);
    });

    it('keeps a captured crop and keyboard focus through a same-page refresh, without reviving a different page', async () => {
        const result = spreadPreviewResult();
        result.outputs[0]!.metadata.contentBox = { xPx: 50, yPx: 100, widthPx: 400, heightPx: 600 };
        const commit = vi.fn();
        const current = ref(true);
        const page = ref(1);
        const harness = mount(
            defineComponent({
                setup: () => () =>
                    h(ScanCleanupPreviewPane, {
                        result,
                        resultCurrent: current.value,
                        resultPresentationKey: 'page-1',
                        layoutDetectionComplete: false,
                        loading: !current.value,
                        error: '',
                        viewMode: 'cleaned',
                        matchPageSize: false,
                        alignment: 'top-center',
                        pageNumber: page.value,
                        totalPages: 3,
                        manualSplit: null,
                        readingOrder: 'ltr',
                        'onUpdate:manualContentBox': commit,
                    }),
            }),
        );
        mockPreviewGeometry(harness.host, [domRect(0, 0, 500, 800), domRect(500, 0, 500, 800)]);
        await nextTick();
        const handle = harness.host.querySelector<HTMLButtonElement>('.content-overlay .content-handle.is-e')!;
        mockPointerCapture(handle);
        const pointer = (type: string, clientX: number) =>
            handle.dispatchEvent(new PointerEvent(type, { bubbles: true, button: 0, clientX, clientY: 400, pointerId: 23 }));
        pointer('pointerdown', 450);
        pointer('pointermove', 438);
        await nextTick();
        current.value = false;
        await nextTick();
        expect(handle.hasPointerCapture(23)).toBe(true);
        pointer('pointerup', 430);
        await nextTick();
        expect(commit).toHaveBeenCalledOnce();
        expect(commit.mock.calls[0]![1].widthNormalized).toBeCloseTo(0.38, 10);
        expect(handle.closest('[inert]')).not.toBeNull();

        current.value = true;
        await nextTick();
        handle.focus();
        handle.dispatchEvent(new KeyboardEvent('keydown', { bubbles: true, key: 'ArrowLeft' }));
        expect(commit).toHaveBeenCalledTimes(2);
        current.value = false;
        await nextTick();
        expect(handle.closest('[inert]')).not.toBeNull();
        handle.blur(); // Browsers remove focus from inert descendants.
        current.value = true;
        await nextTick();
        expect(document.activeElement).toBe(handle);

        current.value = false;
        await nextTick();
        const zoom = harness.host.querySelector<HTMLButtonElement>('.preview-zoom-button:last-child')!;
        zoom.focus();
        current.value = true;
        await nextTick();
        expect(document.activeElement).toBe(zoom);

        pointer('pointerdown', 450);
        pointer('pointermove', 428);
        page.value = 2;
        current.value = false;
        await nextTick();
        expect(handle.hasPointerCapture(23)).toBe(false);
        expect(commit).toHaveBeenCalledTimes(2);
        expect(handle.isConnected).toBe(false);
    });

    it('keeps the placeholder paper visible while the page metrics load', async () => {
        const metrics = Promise.withResolvers<never>();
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
                        totalPages: 3,
                        manualSplit: null,
                        readingOrder: 'ltr',
                        source: {
                            kind: 'pdf',
                            documentRef: requireDocumentRef('/tmp/metrics-pending.pdf'),
                            pageCount: 3,
                            getPageMetrics: () => metrics.promise,
                            renderPage: () => new Promise<IDocumentRenderLease>(() => undefined),
                            dispose: () => undefined,
                        },
                    }),
            }),
        );
        await nextTick();
        const paper = harness.host.querySelector<HTMLElement>('.preview-skeleton-page');
        expect(paper).not.toBeNull();
        expect(paper!.style.visibility).toBe('');
        expect(paper!.style.aspectRatio.replaceAll(' ', '')).toBe(`1/${String(Math.SQRT2)}`);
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
                setup: () => () => h(ScanCleanupSettingsPanel, settingsPanelProps(settings, 'all', { totalPages: totalPages.value })),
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
            settings.pageOverrides = { '4': createScanCleanupPageOverride({ outputModeOverride: 'bw' }) };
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
            settings.pageOverrides = { '2': createScanCleanupPageOverride({ outputModeOverride: 'bw' }) };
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
        function thresholdSettings(values: { outputMode?: 'auto' | 'bw' | 'grayscale' | 'color' | 'mixed'; thickness?: number } = {}) {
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
            const onThicknessInput = vi.fn((value: number) => {
                settings.thickness = value;
            });
            const harness = mount(
                defineComponent({
                    setup: () => () =>
                        h(
                            ScanCleanupSettingsPanel,
                            Object.assign(
                                settingsPanelProps(settings, 'all', {
                                    previewOutputMode: previewOutputMode.value,
                                    totalPages: totalPages.value,
                                }),
                                { 'onThickness-input': onThicknessInput },
                            ),
                        ),
                }),
            );
            const host = harness.host;
            return {
                host,
                onThicknessInput,
                row: () => host.querySelector<HTMLElement>('[data-bw-threshold]'),
                slider: () => host.querySelector<HTMLInputElement>('[aria-label="B&W threshold"]'),
                note: () => host.querySelector<HTMLElement>('[data-bw-threshold-note]')?.textContent ?? null,
                noteElement: () => host.querySelector<HTMLElement>('[data-bw-threshold-note]'),
            };
        }

        it('uses AppSlider with accessible label, aria-describedby, and numeric updates, and reuses .app-disclosure on Advanced', async () => {
            const settings = thresholdSettings({ outputMode: 'bw', thickness: 1 });
            const previewOutputMode = ref<'bw' | 'mixed' | 'grayscale' | 'color' | undefined>('grayscale');
            const view = mountThreshold(settings, previewOutputMode);

            const advancedToggle = view.host.querySelector<HTMLButtonElement>('.scan-cleanup-advanced-toggle');
            expect(advancedToggle?.classList.contains('app-disclosure')).toBe(true);
            expect(advancedToggle?.getAttribute('aria-expanded')).toBe('false');
            expect(advancedToggle?.getAttribute('aria-describedby')).toBe(
                view.host.querySelector<HTMLElement>('[data-advanced-badge]')?.id,
            );

            const slider = view.slider()!;
            expect(slider).not.toBeNull();
            expect(slider.classList.contains('app-slider')).toBe(true);
            expect(slider.getAttribute('aria-describedby')).toBe(view.noteElement()?.id);

            slider.value = '-3';
            slider.dispatchEvent(new Event('input', { bubbles: true }));
            await nextTick();
            expect(view.onThicknessInput).toHaveBeenCalledWith(-3);
            expect(settings.thickness).toBe(-3);

            previewOutputMode.value = 'bw';
            await nextTick();
            expect(view.noteElement()).toBeNull();
            expect(view.slider()?.hasAttribute('aria-describedby')).toBe(false);
        });

        it('keeps a saved threshold in reach after every page leaves black and white, until it is back at 0', async () => {
            const settings = thresholdSettings({ outputMode: 'grayscale', thickness: 2 });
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
                            { 'onUpdate-margin': updateMargin },
                        ),
                    ),
            }),
        );

        const top = harness.host.querySelector<HTMLInputElement>('[data-margin-side="topMm"]');
        expect(top).not.toBeNull();
        top!.value = '25';
        top!.dispatchEvent(new Event('change', { bubbles: true }));
        await nextTick();

        expect(updateMargin).toHaveBeenCalledWith('topMm', 25);
        expect(settings.marginsMm.topMm).toBe(25);

        for (const invalidValue of ['', '-1', '26']) {
            top!.value = invalidValue;
            top!.dispatchEvent(new Event('change', { bubbles: true }));
        }
        await nextTick();

        expect(updateMargin).toHaveBeenCalledTimes(1);
        expect(settings.marginsMm.topMm).toBe(25);
    });

    const PLACEMENT_ITEMS = [
        { value: 'ink', icon: 'i-ph-text-align-center', label: EN_MESSAGES.scanCleanup.pageSize.ink },
        { value: 'top-left', icon: 'i-ph-arrow-up-left', label: EN_MESSAGES.scanCleanup.pageSize.topLeft },
        { value: 'top-center', icon: 'i-ph-arrow-up', label: EN_MESSAGES.scanCleanup.pageSize.topCenter },
        { value: 'top-right', icon: 'i-ph-arrow-up-right', label: EN_MESSAGES.scanCleanup.pageSize.topRight },
        { value: 'center-left', icon: 'i-ph-arrow-left', label: EN_MESSAGES.scanCleanup.pageSize.centerLeft },
        { value: 'center', icon: 'i-ph-dot-outline', label: EN_MESSAGES.scanCleanup.pageSize.center },
        { value: 'center-right', icon: 'i-ph-arrow-right', label: EN_MESSAGES.scanCleanup.pageSize.centerRight },
        { value: 'bottom-left', icon: 'i-ph-arrow-down-left', label: EN_MESSAGES.scanCleanup.pageSize.bottomLeft },
        { value: 'bottom-center', icon: 'i-ph-arrow-down', label: EN_MESSAGES.scanCleanup.pageSize.bottomCenter },
        { value: 'bottom-right', icon: 'i-ph-arrow-down-right', label: EN_MESSAGES.scanCleanup.pageSize.bottomRight },
    ] as const satisfies ReadonlyArray<{
        readonly value: TScanCleanupPageAlignment;
        readonly icon: string;
        readonly label: string;
    }>;

    interface IInspectorSettingsOverrides {
        outputMode?: 'auto' | 'bw' | 'grayscale' | 'color' | 'mixed';
        pageAlignment?: TScanCleanupPageAlignment;
        thickness?: number;
    }

    function createInspectorSettings(overrides: IInspectorSettingsOverrides = {}) {
        const outputMode: 'auto' | 'bw' | 'grayscale' | 'color' | 'mixed' = overrides.outputMode ?? 'auto';
        const pageAlignment: TScanCleanupPageAlignment = overrides.pageAlignment ?? 'ink';
        return reactive({
            preserveOriginalQuality: false,
            layoutMode: 'auto' as const,
            outputMode,
            readingOrder: 'ltr' as const,
            thickness: overrides.thickness ?? 0,
            crop: true,
            matchPageSize: true,
            pageAlignment,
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
    }

    function mountInspectorSettingsPanel(
        settings: ReturnType<typeof createInspectorSettings>,
        scope: 'all' | 'page' | 'selected' = 'all',
        getOverrides?: () => Record<string, unknown>,
        listeners?: Record<string, unknown>,
    ) {
        return mount(
            defineComponent({
                setup: () => () => {
                    const props = settingsPanelProps(settings, scope, getOverrides?.() ?? {});
                    return h(ScanCleanupSettingsPanel, listeners ? Object.assign(props, listeners) : props);
                },
            }),
        );
    }

    it('avoids duplicating Layout and Page layout visually while preserving the Page layout select semantics', () => {
        const harness = mountInspectorSettingsPanel(createInspectorSettings());
        const layoutSection = harness.host.querySelector<HTMLElement>('[data-settings-group="layout"]')!;
        expect(layoutSection.querySelector('h3')?.textContent?.trim()).toBe('Layout');
        expect(layoutSection.textContent).not.toContain('Page layout');
        expect(layoutSection.querySelector('[data-page-layout-control]')?.getAttribute('aria-label')).toBe('Page layout');
    });

    describe('content placement popover', () => {
        function mountPlacementPanel(
            initial: {
                scope?: 'all' | 'page';
                value?: TScanCleanupPageAlignment;
                mixed?: boolean;
                overridden?: boolean;
            } = {},
        ) {
            const alignment = ref<TScanCleanupPageAlignment>(initial.value ?? 'ink');
            const mixed = ref(initial.mixed ?? false);
            const overridden = ref(initial.overridden ?? false);
            const settings = createInspectorSettings({ pageAlignment: alignment.value });
            const updatePlacement = vi.fn((next: TScanCleanupPageAlignment) => {
                alignment.value = next;
                mixed.value = false;
                settings.pageAlignment = next;
                if (initial.scope === 'page') {
                    overridden.value = true;
                }
            });
            const resetControlOverride = vi.fn((control: string) => {
                if (control === 'placement') {
                    overridden.value = false;
                    mixed.value = false;
                    alignment.value = 'ink';
                }
            });
            const harness = mountInspectorSettingsPanel(
                settings,
                initial.scope ?? 'all',
                () => ({
                    alignmentItems: PLACEMENT_ITEMS,
                    placementAlignment: {
                        empty: false,
                        mixed: mixed.value,
                        value: mixed.value ? undefined : alignment.value,
                    },
                    overrideCounts: {
                        layout: 0,
                        margins: 0,
                        outputMode: 0,
                        placement: overridden.value ? 1 : 0,
                        rotation: 0,
                    },
                }),
                {
                    'onUpdate-placement': updatePlacement,
                    'onReset-control-override': resetControlOverride,
                },
            );
            const trigger = () => harness.host.querySelector<HTMLButtonElement>('[data-placement-trigger]')!;
            const group = () => harness.host.querySelector<HTMLElement>('[role="radiogroup"][aria-label="Content placement"]');
            const option = (value: TScanCleanupPageAlignment) =>
                harness.host.querySelector<HTMLButtonElement>(`[data-placement-option="${value}"]`);
            return {
                alignment,
                group,
                harness,
                mixed,
                option,
                overridden,
                resetControlOverride,
                trigger,
                updatePlacement,
            };
        }

        it('reveals the 9-position chooser on demand, selects anchors, returns to ink, and restores focus', async () => {
            const view = mountPlacementPanel({ value: 'ink' });
            expect(view.trigger().textContent?.trim()).toBe(EN_MESSAGES.scanCleanup.pageSize.ink);
            expect(view.trigger().getAttribute('aria-expanded')).toBe('false');
            expect(view.group()).toBeNull();

            view.trigger().click();
            await nextTick();
            await nextTick();
            expect(view.trigger().getAttribute('aria-expanded')).toBe('true');
            expect(view.group()).not.toBeNull();
            expect(view.harness.host.querySelectorAll('[data-placement-anchor]')).toHaveLength(9);
            expect(document.activeElement).toBe(view.option('ink'));

            view.option('top-right')!.click();
            await nextTick();
            await nextTick();
            expect(view.updatePlacement).toHaveBeenCalledWith('top-right');
            expect(view.group()).toBeNull();
            expect(view.trigger().textContent?.trim()).toBe(EN_MESSAGES.scanCleanup.pageSize.topRight);
            expect(document.activeElement).toBe(view.trigger());

            view.trigger().click();
            await nextTick();
            await nextTick();
            expect(document.activeElement).toBe(view.option('top-right'));
            view.option('ink')!.click();
            await nextTick();
            await nextTick();
            expect(view.updatePlacement).toHaveBeenLastCalledWith('ink');
            expect(view.trigger().textContent?.trim()).toBe(EN_MESSAGES.scanCleanup.pageSize.ink);
            expect(document.activeElement).toBe(view.trigger());
        });

        it('supports 2D keyboard navigation, Home/End, and Escape focus return', async () => {
            const view = mountPlacementPanel({ value: 'ink' });
            view.trigger().click();
            await nextTick();
            await nextTick();
            const press = async (key: string) => {
                (document.activeElement as HTMLElement).dispatchEvent(
                    new KeyboardEvent('keydown', {
                        bubbles: true,
                        cancelable: true,
                        key,
                    }),
                );
                await nextTick();
            };

            await press('ArrowDown');
            expect(view.alignment.value).toBe('top-center');
            expect(document.activeElement).toBe(view.option('top-center'));

            await press('ArrowDown');
            expect(view.alignment.value).toBe('center');
            expect(document.activeElement).toBe(view.option('center'));

            await press('ArrowRight');
            expect(view.alignment.value).toBe('center-right');
            expect(document.activeElement).toBe(view.option('center-right'));

            await press('ArrowLeft');
            expect(view.alignment.value).toBe('center');
            expect(document.activeElement).toBe(view.option('center'));

            await press('ArrowUp');
            expect(view.alignment.value).toBe('top-center');
            expect(document.activeElement).toBe(view.option('top-center'));

            await press('ArrowUp');
            expect(view.alignment.value).toBe('ink');
            expect(document.activeElement).toBe(view.option('ink'));

            await press('ArrowUp');
            expect(view.alignment.value).toBe('bottom-center');
            expect(document.activeElement).toBe(view.option('bottom-center'));

            await press('Home');
            expect(view.alignment.value).toBe('ink');
            expect(document.activeElement).toBe(view.option('ink'));

            await press('End');
            expect(view.alignment.value).toBe('bottom-right');
            expect(document.activeElement).toBe(view.option('bottom-right'));

            await press('ArrowDown');
            expect(view.alignment.value).toBe('ink');
            expect(document.activeElement).toBe(view.option('ink'));

            await press('Escape');
            await nextTick();
            expect(view.group()).toBeNull();
            expect(document.activeElement).toBe(view.trigger());
        });

        it('handles mixed placement values and resets page placement overrides', async () => {
            const view = mountPlacementPanel({
                scope: 'page',
                mixed: true,
                overridden: true,
            });
            expect(view.trigger().textContent?.trim()).toBe('— Mixed');
            expect(view.trigger().classList.contains('is-mixed')).toBe(true);

            view.trigger().click();
            await nextTick();
            await nextTick();
            expect(document.activeElement).toBe(view.option('ink'));
            expect(view.option('ink')?.getAttribute('aria-checked')).toBe('false');

            view.option('center')!.click();
            await nextTick();
            expect(view.updatePlacement).toHaveBeenCalledWith('center');
            expect(view.trigger().textContent?.trim()).toBe(EN_MESSAGES.scanCleanup.pageSize.center);

            view.trigger().click();
            await nextTick();
            expect(view.group()).not.toBeNull();
            expect(view.group()?.classList.contains('app-floating-scroll-region')).toBe(true);
            view.harness.host.querySelector<HTMLButtonElement>('[data-reset-override="placement"]')!.click();
            await nextTick();
            expect(view.resetControlOverride).toHaveBeenCalledWith('placement');
            expect(view.group()).toBeNull();
            expect(view.trigger().textContent?.trim()).toBe(EN_MESSAGES.scanCleanup.pageSize.ink);
        });

        it('marks the placement radiogroup inert while exiting and restores interactivity on reopen', async () => {
            onTestFinished(() => {
                retainPopoverContentOnClose.value = false;
            });
            const view = mountPlacementPanel({ value: 'ink' });

            view.trigger().click();
            await nextTick();
            await nextTick();
            expect(view.group()?.inert).toBe(false);
            expect(document.activeElement).toBe(view.option('ink'));

            // Keep the popover content mounted across close to simulate exit transitions.
            retainPopoverContentOnClose.value = true;
            view.trigger().click();
            await nextTick();
            expect(view.trigger().getAttribute('aria-expanded')).toBe('false');
            expect(view.group()).not.toBeNull();
            expect(view.group()?.inert).toBe(true);

            view.trigger().click();
            await nextTick();
            await nextTick();
            expect(view.group()?.inert).toBe(false);
            expect(document.activeElement).toBe(view.option('ink'));
        });
    });

    it('closes open popovers and disables the B&W threshold slider while locked, then re-enables both', async () => {
        const disabled = ref(false);
        const settings = createInspectorSettings({ outputMode: 'bw' });
        const onThicknessInput = vi.fn((value: number) => {
            settings.thickness = value;
        });
        const harness = mountInspectorSettingsPanel(
            settings,
            'all',
            () => ({
                disabled: disabled.value,
                changedSettings: ['Output mode'],
                alignmentItems: PLACEMENT_ITEMS,
                placementAlignment: {
                    empty: false,
                    mixed: false,
                    value: settings.pageAlignment,
                },
            }),
            { 'onThickness-input': onThicknessInput },
        );

        const trigger = () => harness.host.querySelector<HTMLButtonElement>('[data-placement-trigger]')!;
        const placementGroup = () => harness.host.querySelector<HTMLElement>('[role="radiogroup"][aria-label="Content placement"]');
        const resetTrigger = () => harness.host.querySelector<HTMLButtonElement>('[data-reset-document]')!;
        const resetConfirmation = () => harness.host.querySelector<HTMLElement>('.scan-cleanup-reset-confirmation');
        const slider = () => harness.host.querySelector<HTMLInputElement>('[aria-label="B&W threshold"]')!;

        trigger().click();
        resetTrigger().click();
        await nextTick();
        expect(placementGroup()).not.toBeNull();
        expect(resetConfirmation()).not.toBeNull();
        expect(trigger().disabled).toBe(false);
        expect(slider().disabled).toBe(false);

        disabled.value = true;
        await nextTick();
        expect(placementGroup()).toBeNull();
        expect(resetConfirmation()).toBeNull();
        expect(trigger().disabled).toBe(true);
        expect(trigger().getAttribute('aria-expanded')).toBe('false');
        expect(slider().disabled).toBe(true);

        trigger().click();
        slider().value = '2';
        slider().dispatchEvent(new Event('input', { bubbles: true }));
        await nextTick();
        expect(placementGroup()).toBeNull();
        expect(onThicknessInput).not.toHaveBeenCalled();

        disabled.value = false;
        await nextTick();
        expect(trigger().disabled).toBe(false);
        expect(slider().disabled).toBe(false);

        trigger().click();
        slider().value = '2';
        slider().dispatchEvent(new Event('input', { bubbles: true }));
        await nextTick();
        expect(placementGroup()).not.toBeNull();
        expect(onThicknessInput).toHaveBeenCalledWith(2);
        expect(settings.thickness).toBe(2);
    });

    it('marks the document reset confirmation inert while exiting and restores normal confirm on reopen', async () => {
        onTestFinished(() => {
            retainPopoverContentOnClose.value = false;
        });
        const onResetSettings = vi.fn();
        const harness = mountInspectorSettingsPanel(
            createInspectorSettings({ outputMode: 'bw' }),
            'all',
            () => ({ changedSettings: ['Output mode'] }),
            { 'onReset-settings': onResetSettings },
        );

        const resetTrigger = () => harness.host.querySelector<HTMLButtonElement>('[data-reset-document]')!;
        const confirmation = () => harness.host.querySelector<HTMLElement>('.scan-cleanup-reset-confirmation');
        const cancelButton = () =>
            Array.from(confirmation()?.querySelectorAll<HTMLButtonElement>('button') ?? []).find(
                (button) => button.textContent?.trim() === 'Cancel',
            )!;
        const confirmButton = () => harness.host.querySelector<HTMLButtonElement>('[data-reset-document-confirm]')!;

        resetTrigger().click();
        await nextTick();
        expect(confirmation()?.inert).toBe(false);
        expect(confirmButton().disabled).toBe(false);

        retainPopoverContentOnClose.value = true;
        cancelButton().click();
        await nextTick();
        expect(confirmation()).not.toBeNull();
        expect(confirmation()?.inert).toBe(true);
        expect(onResetSettings).not.toHaveBeenCalled();

        resetTrigger().click();
        await nextTick();
        expect(confirmation()?.inert).toBe(false);
        confirmButton().click();
        await nextTick();
        expect(onResetSettings).toHaveBeenCalledTimes(1);
        expect(confirmation()?.inert).toBe(true);
    });

    describe('inspector rail row layout and margins toggle stability', () => {
        it('keeps short rows on inspector rows and keeps long or localized controls full width', () => {
            const settings = createInspectorSettings();
            const docHarness = mountInspectorSettingsPanel(settings, 'all', () => ({
                rotationItems: [
                    { value: '0', label: '0°' },
                    { value: '90', label: '90°' },
                    { value: '180', label: '180°' },
                    { value: '270', label: '270°' },
                ],
                readingOrderItems: [
                    { value: 'ltr', label: 'Left to right' },
                    { value: 'rtl', label: 'Right to left' },
                ],
            }));

            const rotationField = docHarness.host.querySelector<HTMLElement>('[data-settings-field="rotation"]')!;
            expect(rotationField.classList.contains('app-inspector-row')).toBe(true);
            expect(rotationField.querySelector('.scan-cleanup-rotation-control')).not.toBeNull();
            expect(rotationField.querySelectorAll('[role="radio"]')).toHaveLength(4);

            const readingOrderField = docHarness.host.querySelector<HTMLElement>('[data-settings-field="reading-order"]')!;
            expect(readingOrderField.classList.contains('app-inspector-row')).toBe(false);
            expect(readingOrderField.classList.contains('scan-cleanup-field-stack')).toBe(true);

            const placementField = docHarness.host.querySelector<HTMLElement>('[data-settings-field="placement"]')!;
            expect(placementField.querySelector('.app-inspector-row')).toBeNull();
            expect(placementField.classList.contains('scan-cleanup-field-stack')).toBe(true);

            const advancedContent = docHarness.host.querySelector<HTMLElement>('.scan-cleanup-advanced-content')!;
            expect(advancedContent.querySelector('.app-inspector-row')).toBeNull();

            const pageHarness = mountInspectorSettingsPanel(settings, 'page', () => ({
                pageFacts: {
                    classification: 'single-uncut-page',
                    diagnostics: undefined,
                    layoutConfidence: 0.99,
                    override: createScanCleanupPageOverride(),
                    recommendedOutputMode: undefined,
                    recommendedOutputModeConfidence: undefined,
                    recommendedOutputModeReason: undefined,
                    textAxis: undefined,
                },
            }));

            const autoDeskewRow = pageHarness.host.querySelector<HTMLElement>('.scan-cleanup-auto-value-row.is-editable')!;
            expect(autoDeskewRow).not.toBeNull();
            expect(autoDeskewRow.classList.contains('app-inspector-row')).toBe(false);
            expect(pageHarness.host.querySelector('.scan-cleanup-page-findings-summary.is-empty')?.getAttribute('aria-hidden')).toBe(
                'true',
            );
        });

        it('keeps the unlinked margins toggle on the label row and preserves button focus and reset slot', async () => {
            const settings = createInspectorSettings();
            const linked = ref(true);
            const selectedCount = ref(2);
            const overridden = ref(false);
            const harness = mountInspectorSettingsPanel(
                settings,
                'page',
                () => ({
                    marginsLinked: linked.value,
                    selectedCount: selectedCount.value,
                    margins: {
                        empty: false,
                        mixed: false,
                        value: settings.marginsMm,
                    },
                    overrideCounts: {
                        layout: 0,
                        margins: overridden.value ? 1 : 0,
                        outputMode: 0,
                        placement: 0,
                        rotation: 0,
                    },
                }),
                {
                    'onUpdate:margins-linked': (next: boolean) => {
                        linked.value = next;
                    },
                },
            );

            const marginsRow = () => harness.host.querySelector<HTMLElement>('[data-settings-field="margins"] .scan-cleanup-margins-row')!;
            const linkButton = () => harness.host.querySelector<HTMLButtonElement>('[data-margins-link]')!;

            expect(marginsRow().classList.contains('is-stacked')).toBe(true);
            expect(marginsRow().classList.contains('is-unlinked')).toBe(false);
            expect(harness.host.querySelector('[data-settings-field="margins"] [data-reset-slot]')).not.toBeNull();

            const initialButton = linkButton();
            initialButton.focus();
            initialButton.click();
            await nextTick();

            expect(linked.value).toBe(false);
            expect(marginsRow().classList.contains('is-unlinked')).toBe(true);
            expect(marginsRow().classList.contains('is-stacked')).toBe(false);
            expect(linkButton()).toBe(initialButton);
            expect(document.activeElement).toBe(initialButton);
            expect(linkButton().getAttribute('aria-checked')).toBe('false');
            expect(marginsRow().contains(linkButton())).toBe(true);

            overridden.value = true;
            await nextTick();
            expect(harness.host.querySelector('[data-reset-override="margins"]')).not.toBeNull();
            expect(linkButton()).toBe(initialButton);
        });
    });

    it('falls back to the stable ownerId prop when sessionState is cleared on re-entry', async () => {
        workspaceSession.value = createWorkspaceEntrySession();
        const freshMount = mount(
            defineComponent({
                setup: () => () =>
                    h(ScanCleanupWorkspace, {
                        sourcePath: requireDocumentRef('/docs/large.pdf'),
                        ownerId: 'tab-stable-owner',
                        sessionState: null,
                        toolbarActive: true,
                    }),
            }),
        );
        await nextTick();
        expect(workspaceSessionOptions.value?.ownerId?.()).toBe('tab-stable-owner');
        freshMount.unmount();

        const restoredMount = mount(
            defineComponent({
                setup: () => () =>
                    h(ScanCleanupWorkspace, {
                        sourcePath: requireDocumentRef('/docs/large.pdf'),
                        ownerId: 'tab-stable-owner',
                        sessionState: {
                            ownerId: 'checkpoint-owner',
                            previewPage: 2,
                            previewViewMode: 'cleaned',
                        },
                        toolbarActive: true,
                    }),
            }),
        );
        await nextTick();
        expect(workspaceSessionOptions.value?.ownerId?.()).toBe('checkpoint-owner');
        restoredMount.unmount();
    });
});
