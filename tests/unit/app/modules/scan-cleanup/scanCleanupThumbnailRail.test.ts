// @vitest-environment happy-dom

import type * as TViMockOriginalModule from '@app/composables/useTypedI18n';

import {afterEach, describe, expect, it, vi} from 'vitest';
import {createApp, defineComponent, h, nextTick, reactive, ref, Teleport} from 'vue';
import type {
    IScanCleanupMarginsMm,
    IScanCleanupPageOverride,
    IScanCleanupPreviewMetadata,
    IScanCleanupPreviewPageMetadata,
    IScanCleanupTextAxis,
    TScanCleanupPageOverrides,
} from '@contracts/scan-cleanup/electronApiScanCleanup';
import type {IScanCleanupPageReviewEvidence} from '@contracts/scan-cleanup/scanCleanupPageReviewEvidence';
import type {IScanCleanupMatchedSizeReviewEntry} from '@contracts/scan-cleanup/scanCleanupMatchedSizeReview';
import {requireDocumentRef} from '@contracts/documentRef';
import type {IDocumentPageSource} from '@app/modules/document-viewer/source/documentPageSource';
import {
    createScanCleanupListedPageOrder,
    resolveScanCleanupSelection,
    type TScanCleanupSelectionIntent,
} from '@app/modules/scan-cleanup/runtime/resolveScanCleanupSelection';
import {scanCleanupPageFindings, isScanCleanupPageFlagged} from '@app/modules/scan-cleanup/runtime/describeScanCleanupPage';
import {updateScanCleanupPageOverrideRotation} from '@app/modules/scan-cleanup/runtime/scanCleanupSelectionOverrides';
import {requirePageNumber} from '@contracts/pageNumbers';
import {
    attachScanCleanupPageOverrideDefaults,
    createScanCleanupPageOverride,
    setScanCleanupPageOverride,
} from '@contracts/scan-cleanup/scanCleanupPageOverrides';
import {LOCALE_MESSAGES} from '@i18n-app';
import {formatTranslationLeaf, getNestedTranslationLeaf} from '@i18n-core';
import AppTooltip from '@app/components/AppTooltip.vue';
import ScanCleanupThumbnailRail from '@app/modules/scan-cleanup/components/ScanCleanupThumbnailRail.vue';

vi.mock('@app/components/document-viewer/DocumentThumbnailList.vue', async () => {
    const vue = await import('vue');
    return {
        default: vue.defineComponent({
            inheritAttrs: false,
            props: {
                currentPage: {
                    type: Number,
                    required: true,
                },
                disabled: Boolean,
                selectedPages: {
                    type: Object,
                    required: true,
                },
                source: {
                    type: Object,
                    default: null,
                },
            },
            emits: ['go-to-page'],
            setup(props, {attrs, emit, slots}) {
                return () =>
                    vue.h(
                        'div',
                        {
                            ...attrs,
                            'data-thumbnail-list-stub': '',
                        },
                        Array.from({length: (props.source as IDocumentPageSource | null)?.pageCount ?? 0}, (_, index) => {
                            const position = index + 1;
                            return vue.h(
                                'div',
                                {
                                    class: {'is-disabled': props.disabled},
                                    'data-position': position,
                                    'data-current': position === props.currentPage ? 'true' : 'false',
                                    'data-selected': (props.selectedPages as ReadonlySet<number>).has(position) ? 'true' : 'false',
                                    'aria-disabled': props.disabled ? 'true' : undefined,
                                    tabindex: props.disabled ? -1 : position === props.currentPage ? 0 : -1,
                                    onClick: (event: MouseEvent) => emit('go-to-page', position, event),
                                },
                                [slots.overlay?.({pageNumber: position}), slots.label?.({pageNumber: position})],
                            );
                        }),
                    );
            },
        }),
    };
});

let realLocale: 'en' | 'fr' | null = null;

const messages: Record<string, string> = {
    'scanCleanup.pages.title': 'Source pages',
    'scanCleanup.pages.count': '{count} source pages',
    'scanCleanup.pages.needsReview': 'Needs review · {count}',
    'scanCleanup.pages.excludeSelectedInOutput': 'Exclude {count} selected pages',
    'scanCleanup.pages.includeSelectedInOutput': 'Include {count} selected pages',
    'scanCleanup.pages.classification.single': 'Single',
    'scanCleanup.pages.classification.spread': 'Spread',
    'scanCleanup.pages.classification.offcut': 'Offcut',
    'scanCleanup.pages.override.auto': 'Auto',
    'scanCleanup.pages.override.single': 'Single page',
    'scanCleanup.pages.override.spread': 'Two-page spread',
    'scanCleanup.pages.override.keepLeft': 'Keep left half',
    'scanCleanup.pages.override.keepRight': 'Keep right half',
    'scanCleanup.pages.overrideFor': 'Layout override for page {page}',
    'scanCleanup.pages.options': 'Page {page} settings',
    'scanCleanup.pages.optionsTitle': 'Page {page}',
    'scanCleanup.pages.technicalDetails': 'Technical details',
    'scanCleanup.pages.detecting': 'Detecting…',
    'scanCleanup.pages.includeInOutput': 'Include in output',
    'scanCleanup.pages.excludedFromOutput': 'Excluded from output',
    'scanCleanup.pages.excludedBadge': 'Excluded',
    'scanCleanup.pages.lowConfidenceHint':
        'Detected as "{classification}" with low layout confidence — check this page and set its layout manually if wrong.',
    'scanCleanup.pages.textAxisHint': 'Text appears sideways — set rotation (90° or 270°).',
    'scanCleanup.pages.outputModeFor': 'Output mode for page {page}',
    'scanCleanup.pages.outputModeFollowDocument': 'Follow document setting',
    'scanCleanup.layout.label': 'Page layout',
    'scanCleanup.settings.rotation': 'Rotation',
    'scanCleanup.output.pageLabel': 'Output mode',
    'scanCleanup.pages.outputModeRecommendationHintKnown':
        'Recommended output mode: {mode} — {confidence} output-mode confidence. Choose a mode to override it.',
    'scanCleanup.pages.outputModeRecommendationHintUnknown': 'Recommended output mode: {mode}. Choose a mode to override it.',
    'scanCleanup.pages.outputModeRecommendationPending': 'Automatic output-mode recommendation is pending.',
    'scanCleanup.pages.outputModeOverrideHint': 'Page override: {mode}. Choose Follow document setting to use the document setting.',
    'scanCleanup.pages.outputModeDocumentHint': 'Effective mode: {mode} — follows the document setting.',
    'scanCleanup.pages.outputModeLosslessControlHint':
        'Per-page output mode is unavailable because preserving original quality forces color.',
    'scanCleanup.pages.rotationFor': 'Rotation for page {page}',
    'scanCleanup.pages.processed': 'Processed',
    'scanCleanup.pages.sourceLoading': 'Loading source pages…',
    'scanCleanup.pages.sourceUnavailable': 'Source pages are unavailable',
    'scanCleanup.pages.sourceUnavailableHint': 'Reopen Scan Cleanup',
    'scanCleanup.pages.detectionPending': 'Detecting page {page}',
    'scanCleanup.pages.diagnostics.modeDecision': 'Mode decision',
    'scanCleanup.pages.diagnostics.contentTrim': 'Content trim',
    'scanCleanup.pages.diagnostics.geometry': 'Geometry',
    'scanCleanup.pages.diagnostics.recommendedMode': 'Recommended output mode',
    'scanCleanup.pages.diagnostics.recommendedModeValue': '{mode} · {confidence} output-mode confidence',
    'scanCleanup.pages.diagnostics.reason': 'Reason',
    'scanCleanup.pages.diagnostics.modeReason.text-with-pictures': 'Text with picture regions',
    'scanCleanup.pages.diagnostics.layout': 'Layout',
    'scanCleanup.pages.diagnostics.layoutValue': '{layout} · {confidence} layout confidence',
    'scanCleanup.pages.diagnostics.reconciled': 'Reconciled by document-level evidence',
    'scanCleanup.pages.diagnostics.splitAbstained': 'The split detector abstained',
    'scanCleanup.pages.diagnostics.deskew': 'Deskew',
    'scanCleanup.pages.diagnostics.deskewValue': '{angle}° · {confidence}',
    'scanCleanup.pages.diagnostics.deskewManualValue': '{angle}° · manual',
    'scanCleanup.pages.diagnostics.binarization': 'Binarization',
    'scanCleanup.pages.diagnostics.contrastIllumination': 'Contrast / light',
    'scanCleanup.pages.diagnostics.contrastIlluminationValue': '{contrast} / {illumination}',
    'scanCleanup.pages.diagnostics.edgeStroke': 'Edges / stroke',
    'scanCleanup.pages.diagnostics.edgeStrokeValue': '{edge} / {stroke} px',
    'scanCleanup.pages.diagnostics.borderAgreement': 'Dark border / agreement',
    'scanCleanup.pages.diagnostics.borderAgreementValue': '{border} / {agreement}',
    'scanCleanup.pages.diagnostics.despeckleFallback': 'Despeckle fallback',
    'scanCleanup.pages.diagnostics.fallbackUsed': 'Used',
    'scanCleanup.pages.diagnostics.fallbackNotUsed': 'Not used',
    'scanCleanup.pages.diagnostics.dewarp': 'Auto-dewarp',
    'scanCleanup.pages.diagnostics.dewarpApplied': 'Applied · {confidence}',
    'scanCleanup.pages.diagnostics.dewarpGated': 'Not applied by quality gate · {confidence}',
    'scanCleanup.pages.diagnostics.acceptedTrim': 'Accepted trim',
    'scanCleanup.pages.diagnostics.acceptedTrimValue': '{side} · {score} ≥ {threshold}',
    'scanCleanup.pages.diagnostics.removedBounds': 'Removed bounds',
    'scanCleanup.pages.diagnostics.protectedBounds': 'Protected bounds',
    'scanCleanup.pages.diagnostics.trimResult': 'Result',
    'scanCleanup.pages.diagnostics.noTrim': 'No trim accepted',
    'scanCleanup.pages.diagnostics.pictureEvidence': 'picture',
    'scanCleanup.pages.diagnostics.headingEvidence': 'heading',
    'scanCleanup.pages.diagnostics.grayscaleEvidence': 'tonal',
    'scanCleanup.pages.diagnostics.noProtectedEvidence': 'no picture/heading evidence',
    'scanCleanup.pages.diagnostics.boundsValue': '{x}, {y} · {width}×{height} px · {evidence}',
    'scanCleanup.pages.diagnostics.sideConfidence': 'Edge confidence',
    'scanCleanup.pages.diagnostics.sideConfidenceValue': '{side} {confidence}',
    'scanCleanup.pages.diagnostics.trimSide.left': 'Left',
    'scanCleanup.pages.diagnostics.trimSide.top': 'Top',
    'scanCleanup.pages.diagnostics.trimSide.right': 'Right',
    'scanCleanup.pages.diagnostics.trimSide.bottom': 'Bottom',
    'scanCleanup.pages.diagnostics.unavailable': 'Unavailable',
    'scanCleanup.pages.diagnostics.notApplicable': 'Not applicable',
    'scanCleanup.preview.outputHalf.full': 'full page',
    'scanCleanup.preview.outputHalf.left': 'left half',
    'scanCleanup.preview.outputHalf.right': 'right half',
    'scanCleanup.advanced.binarization.otsu': 'Otsu',
    'scanCleanup.output.auto': 'Auto',
    'scanCleanup.output.bw': 'Black and white',
    'scanCleanup.output.bwShort': 'B&W',
    'scanCleanup.output.grayscale': 'Grayscale',
    'scanCleanup.output.grayscaleShort': 'Gray',
    'scanCleanup.output.color': 'Color',
    'scanCleanup.output.colorShort': 'Color',
    'scanCleanup.output.mixed': 'Text + pictures',
    'scanCleanup.output.mixedShort': 'Mixed',
};

vi.mock('@app/composables/useTypedI18n', async (importOriginal) => ({
    ...(await importOriginal<typeof TViMockOriginalModule>()),
    useTypedI18n: () => ({
        t: (key: string, parameters?: Record<string, string | number>) =>
            realLocale
                ? formatTranslationLeaf(getNestedTranslationLeaf(LOCALE_MESSAGES[realLocale], key) ?? key, parameters, realLocale)
                : Object.entries(parameters ?? {}).reduce(
                      (value, [parameter, replacement]) => value.replace(`{${parameter}}`, String(replacement)),
                      messages[key] ?? key,
                  ),
    }),
}));

const ButtonStub = defineComponent({
    inheritAttrs: false,
    props: {
        icon: {
            type: String,
            default: '',
        },
        label: {
            type: String,
            default: '',
        },
    },
    setup:
        (props, {attrs, slots}) =>
        () =>
            h(
                'button',
                {
                    ...attrs,
                    type: 'button',
                },
                [props.icon ? h('span', {'data-icon': props.icon}) : null, slots.default?.() ?? props.label],
            ),
});
const SelectStub = defineComponent({
    inheritAttrs: false,
    props: {
        items: {
            type: Array,
            default: () => [],
        },
        modelValue: {
            type: [Number, String],
            default: '',
        },
        portal: {
            type: [Boolean, String],
            default: false,
        },
        ui: {
            type: Object,
            default: () => ({}),
        },
    },
    emits: ['update:modelValue'],
    setup(props, {attrs, emit}) {
        const open = ref(false);
        return () => {
            const items = props.items as Array<{
                label: string;
                value: string;
            }>;
            const trigger = h(
                'select',
                {
                    ...attrs,
                    value: props.modelValue,
                    onClick: () => {
                        open.value = true;
                    },
                    onChange: (event: Event) => emit('update:modelValue', (event.target as HTMLSelectElement).value),
                },
                items.map((item) => h('option', {value: item.value}, item.label)),
            );
            if (!open.value || !props.portal) {
                return trigger;
            }
            const ui = props.ui as Record<string, string>;
            const menu = h(
                'div',
                {
                    class: ui.content,
                    'data-select-menu-stub': '',
                },
                items.map((item) =>
                    h(
                        'span',
                        {
                            class: ui.itemLabel,
                            'data-select-item-label-stub': '',
                        },
                        item.label,
                    ),
                ),
            );
            return [trigger, h(Teleport, {to: typeof props.portal === 'string' ? props.portal : 'body'}, menu)];
        };
    },
});
const BadgeStub = defineComponent({
    setup:
        (_props, {slots}) =>
        () =>
            h('span', {'data-ui-badge': ''}, slots.default?.()),
});
const IconStub = defineComponent({
    inheritAttrs: false,
    props: {
        name: {
            type: String,
            default: '',
        },
    },
    setup:
        (props, {attrs}) =>
        () =>
            h('span', {
                ...attrs,
                'data-icon': props.name,
            }),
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
    setup(props, {attrs, slots}) {
        const open = ref(false);
        return () =>
            h(
                'span',
                {
                    ...attrs,
                    'data-tooltip-root': '',
                    onFocusin: () => {
                        open.value = !props.disabled;
                    },
                    onFocusout: () => {
                        open.value = false;
                    },
                    onPointerenter: () => {
                        open.value = !props.disabled;
                    },
                    onPointerleave: () => {
                        open.value = false;
                    },
                },
                [
                    slots.default?.(),
                    open.value && !props.disabled
                        ? h(
                              Teleport,
                              {to: 'body'},
                              h(
                                  'div',
                                  {
                                      'data-tooltip-content': '',
                                      role: 'tooltip',
                                  },
                                  props.text,
                              ),
                          )
                        : null,
                ],
            );
    },
});
const mountedApps = new Set<() => void>();

function createSource(pageCount = 5): IDocumentPageSource {
    const renderPage = vi.fn(async () => ({
        widthPx: 100,
        heightPx: 140,
        bytes: 56_000,
        surface: 'data:image/png;base64,',
        release: vi.fn(),
    }));
    return {
        kind: 'pdf',
        documentRef: requireDocumentRef('/document.pdf'),
        pageCount,
        getPageMetrics: vi.fn(async () => ({
            widthPoints: 500,
            heightPoints: 700,
            rotation: 0 as const,
        })),
        renderPage,
        thumbnailProvider: {renderThumbnail: renderPage},
        dispose: vi.fn(),
    };
}

function mountRail(
    options: {
        source?: IDocumentPageSource | null;
        totalPages?: number;
        sourcePending?: boolean;
        canRedetect?: boolean;
        detectionActive?: boolean;
        settledPages?: ReadonlySet<number>;
        classifications?: ReadonlyMap<number, IScanCleanupPreviewMetadata['layoutClassification']>;
        confidences?: ReadonlyMap<number, number>;
        recommendedOutputModes?: ReadonlyMap<number, 'bw' | 'mixed' | 'grayscale' | 'color'>;
        recommendedOutputModeConfidences?: ReadonlyMap<number, number>;
        recommendedOutputModeReasons?: ReadonlyMap<
            number,
            'blank' | 'color-chroma' | 'text-with-pictures' | 'continuous-tone' | 'bimodal-text' | 'uncertain-tonal'
        >;
        diagnostics?: ReadonlyMap<number, IScanCleanupPreviewPageMetadata>;
        documentOutputMode?: 'auto' | 'bw' | 'grayscale' | 'color';
        preserveOriginalQuality?: boolean;
        textAxes?: ReadonlyMap<number, IScanCleanupTextAxis>;
        reviewEvidence?: ReadonlyMap<number, IScanCleanupPageReviewEvidence>;
        sizeReviews?: ReadonlyMap<number, IScanCleanupMatchedSizeReviewEntry>;
        overrides?: TScanCleanupPageOverrides;
        pageOverrideDefaults?: IScanCleanupPageOverride;
        marginsMm?: IScanCleanupMarginsMm;
        leader?: number;
        selected?: ReadonlySet<number>;
        processed?: ReadonlySet<number>;
        activePages?: ReadonlySet<number>;
        disabled?: boolean;
    } = {},
) {
    const source = options.source === undefined ? createSource() : options.source;
    const leader = ref(options.leader ?? 1);
    const anchor = ref(options.leader ?? 1);
    const selected = ref<ReadonlySet<number>>(options.selected ?? new Set([leader.value]));
    const activePages = ref<ReadonlySet<number>>(options.activePages ?? new Set());
    const processed = ref<ReadonlySet<number>>(options.processed ?? new Set());
    const disabled = ref(options.disabled ?? false);
    const detectionActive = ref(options.detectionActive ?? false);
    const inspectedPages: number[] = [];
    const redetect = vi.fn();
    const exclusionUpdates: Array<[readonly number[], boolean]> = [];
    const rail = ref<{showNeedsReview: () => void} | null>(null);
    const host = document.createElement('div');
    document.body.append(host);
    const app = createApp(
        defineComponent({
            setup: () => () =>
                h(ScanCleanupThumbnailRail, {
                    ref: rail,
                    source,
                    canRedetect: (options.canRedetect ?? true) && !disabled.value,
                    onInspectPage: (page: number) => inspectedPages.push(page),
                    onRedetect: redetect,
                    sourcePending: options.sourcePending ?? false,
                    detectionActive: detectionActive.value,
                    settledPages: options.settledPages ?? new Set<number>(),
                    totalPages: options.totalPages ?? source?.pageCount ?? 5,
                    selectionLeader: leader.value,
                    selectedPages: selected.value,
                    overrides: options.overrides ?? {},
                    pageOverrideDefaults: options.pageOverrideDefaults,
                    marginsMm: options.marginsMm,
                    classifications: options.classifications ?? new Map(),
                    confidences: options.confidences ?? new Map(),
                    documentOutputMode: options.documentOutputMode ?? 'auto',
                    preserveOriginalQuality: options.preserveOriginalQuality ?? false,
                    recommendedOutputModes: options.recommendedOutputModes ?? new Map(),
                    recommendedOutputModeConfidences: options.recommendedOutputModeConfidences ?? new Map(),
                    recommendedOutputModeReasons: options.recommendedOutputModeReasons ?? new Map(),
                    diagnostics: options.diagnostics ?? new Map(),
                    textAxes: options.textAxes ?? new Map(),
                    reviewEvidence: options.reviewEvidence,
                    sizeReviews: options.sizeReviews,
                    activePages: activePages.value,
                    processedPages: processed.value,
                    disabled: disabled.value,
                    onSelectPage: (page: number, intent: TScanCleanupSelectionIntent, orderedPages: readonly number[]) => {
                        const next = resolveScanCleanupSelection(
                            {
                                anchor: anchor.value,
                                leader: leader.value,
                                selectedPages: selected.value,
                            },
                            page,
                            intent,
                            orderedPages,
                        );
                        anchor.value = next.anchor;
                        leader.value = next.leader;
                        selected.value = next.selectedPages;
                    },
                    'onUpdate:excluded': (pages: readonly number[], excluded: boolean) => exclusionUpdates.push([pages, excluded]),
                }),
        }),
    );
    app.component('AppTooltip', AppTooltip);
    app.component('UBadge', BadgeStub);
    app.component('UButton', ButtonStub);
    app.component('UIcon', IconStub);
    app.component('USelect', SelectStub);
    app.component('UTooltip', TooltipStub);
    app.mount(host);
    const unmount = () => {
        app.unmount();
        host.remove();
        mountedApps.delete(unmount);
    };
    mountedApps.add(unmount);
    return {
        host,
        activePages,
        disabled,
        detectionActive,
        leader,
        exclusionUpdates,
        inspectedPages,
        processed,
        rail,
        redetect,
        selected,
    };
}

function naturalOrder(host: HTMLElement) {
    return Array.from(host.querySelectorAll<HTMLElement>('.scan-thumbnail-overlay')).map((element) => Number(element.dataset.pageNumber));
}

// A row is the overlay plus the label band underneath it, so page-level
// assertions have to start from the row rather than from the overlay.
function pageRow(host: HTMLElement, page: number) {
    return host.querySelector<HTMLElement>(`.scan-thumbnail-overlay[data-page-number="${String(page)}"]`)!.parentElement!;
}

afterEach(() => {
    realLocale = null;
    for (const unmount of mountedApps) {
        unmount();
    }
    document.body.innerHTML = '';
});

describe('ScanCleanupThumbnailRail', () => {
    it.each([0, 1])('renders restored source rows while preview totalPages is %i', (totalPages) => {
        let harness: ReturnType<typeof mountRail> | undefined;
        expect(() => {
            harness = mountRail({
                source: createSource(3),
                totalPages,
            });
        }).not.toThrow();
        expect(naturalOrder(harness!.host)).toEqual([1, 2, 3]);
        // The heading counts the rows the rail renders, not the stale total.
        expect(harness!.host.querySelector('[aria-label="3 source pages"]')?.textContent?.trim()).toBe('3');
        expect(pageRow(harness!.host, 3).querySelector('.scan-thumbnail-page-number')?.textContent).toBe('3');
    });

    it.each(['single', 'spread', 'keep-left', 'keep-right'] as const)('clears the layout finding for %s', (layoutOverride) => {
        const facts = {layoutConfidence: 0.2, override: createScanCleanupPageOverride({layoutOverride}), textAxis: undefined};
        expect(scanCleanupPageFindings(facts)).toEqual([]);
        expect(isScanCleanupPageFlagged(facts)).toBe(false);
    });

    it('targets a selected group or only the unselected page', async () => {
        const harness = mountRail({selected: new Set([2, 3])});
        const selectedEye = pageRow(harness.host, 2).querySelector<HTMLButtonElement>('.scan-thumbnail-exclude-toggle')!;
        selectedEye.parentElement!.dispatchEvent(new Event('pointerenter', {bubbles: true}));
        await nextTick();
        expect(document.body.textContent).toContain('Exclude 2 selected pages');
        selectedEye.click();
        expect(harness.exclusionUpdates).toEqual([[[2, 3], true]]);
        pageRow(harness.host, 4).querySelector<HTMLButtonElement>('.scan-thumbnail-exclude-toggle')!.click();
        expect(harness.exclusionUpdates).toEqual([
            [[2, 3], true],
            [[4], true],
        ]);
    });

    it('counts pages once, retains the leader, and turns the filter off when findings clear', async () => {
        const confidences = reactive(
            new Map([
                [2, 0.2],
                [4, 0.3],
            ]),
        );
        const axes = reactive(new Map([[2, {sideways: true, confidence: 0.9}]]));
        const harness = mountRail({leader: 2, confidences, textAxes: axes});
        const toggle = harness.host.querySelector<HTMLButtonElement>('[data-needs-review-toggle]')!;
        expect(toggle.textContent).toContain('2');
        toggle.click();
        await nextTick();
        expect(naturalOrder(harness.host)).toEqual([2, 4]);
        harness.host
            .querySelector('[data-thumbnail-list-stub]')!
            .dispatchEvent(new KeyboardEvent('keydown', {key: 'ArrowDown', bubbles: true}));
        await nextTick();
        expect(harness.leader.value).toBe(4);
        harness.leader.value = 2;
        confidences.delete(2);
        axes.delete(2);
        await nextTick();
        expect(naturalOrder(harness.host)).toEqual([2, 4]);
        confidences.delete(4);
        await nextTick();
        expect(harness.host.querySelector('[data-needs-review-toggle]')).toBeNull();
        expect(naturalOrder(harness.host)).toEqual([1, 2, 3, 4, 5]);
        confidences.set(4, 0.2);
        await nextTick();
        expect(naturalOrder(harness.host)).toEqual([1, 2, 3, 4, 5]);
    });

    it('counts a page with a layout question and a size effect once, and a size-only page beside it', async () => {
        const sizeReviews = reactive(
            new Map<number, IScanCleanupMatchedSizeReviewEntry>([
                [
                    2,
                    {
                        pageNumber: requirePageNumber(2),
                        half: 'whole',
                        axes: 'width',
                        role: 'oversized-peer',
                        widthPoints: 700,
                        heightPoints: 686,
                    },
                ],
                [
                    5,
                    {
                        pageNumber: requirePageNumber(5),
                        half: 'whole',
                        axes: 'width',
                        role: 'sets-size',
                        widthPoints: 890,
                        heightPoints: 686,
                    },
                ],
            ]),
        );
        const overrides = reactive<TScanCleanupPageOverrides>({});
        const harness = mountRail({
            confidences: new Map([[2, 0.2]]),
            classifications: new Map([
                [2, 'single-uncut-page'],
                [5, 'two-page-spread'],
            ]),
            sizeReviews,
            overrides,
        });
        const toggle = () => harness.host.querySelector<HTMLButtonElement>('[data-needs-review-toggle]');
        expect(toggle()?.getAttribute('aria-label')).toBe('Needs review · 2');
        toggle()!.click();
        await nextTick();
        expect(naturalOrder(harness.host)).toEqual([1, 2, 5]);
        expect(pageRow(harness.host, 5).querySelector('.scan-thumbnail-attention')).not.toBeNull();

        // Excluding the page removes its effect on the size, so it leaves the count.
        overrides['5'] = createScanCleanupPageOverride({excluded: true});
        await nextTick();
        expect(toggle()?.getAttribute('aria-label')).toBe('Needs review · 1');
        sizeReviews.delete(2);
        overrides['2'] = createScanCleanupPageOverride({layoutOverride: 'single'});
        await nextTick();
        expect(toggle()).toBeNull();
    });

    it('narrows to the pages that need review on request and keeps the inspected page in view', async () => {
        const sizeReviews = new Map<number, IScanCleanupMatchedSizeReviewEntry>([
            [4, {pageNumber: requirePageNumber(4), half: 'whole', axes: 'width', role: 'sets-size', widthPoints: 890, heightPoints: 686}],
        ]);
        const harness = mountRail({leader: 1, confidences: new Map([[2, 0.2]]), sizeReviews});
        expect(naturalOrder(harness.host)).toEqual([1, 2, 3, 4, 5]);
        harness.leader.value = 4;
        harness.rail.value!.showNeedsReview();
        await nextTick();
        expect(harness.host.querySelector('[data-needs-review-toggle]')?.getAttribute('aria-pressed')).toBe('true');
        expect(naturalOrder(harness.host)).toEqual([2, 4]);
        expect(pageRow(harness.host, 4).dataset.current).toBe('true');

        // A rail locked by a running cleanup ignores the request.
        harness.host.querySelector<HTMLButtonElement>('[data-needs-review-toggle]')!.click();
        await vi.waitFor(() => expect(naturalOrder(harness.host)).toEqual([1, 2, 3, 4, 5]));
        harness.disabled.value = true;
        await nextTick();
        harness.rail.value!.showNeedsReview();
        await nextTick();
        await nextTick();
        expect(naturalOrder(harness.host)).toEqual([1, 2, 3, 4, 5]);
    });

    it('counts retained review evidence for an evicted page and clears it when resolved', async () => {
        const evidence = new Map([[1, {pageNumber: requirePageNumber(1), confidence: 0.2}]]);
        const overrides = reactive<TScanCleanupPageOverrides>({});
        const harness = mountRail({reviewEvidence: evidence, overrides});
        expect(harness.host.querySelector('[data-needs-review-toggle]')?.getAttribute('aria-label')).toBe('Needs review · 1');
        overrides['1'] = createScanCleanupPageOverride({layoutOverride: 'single'});
        await nextTick();
        expect(harness.host.querySelector('[data-needs-review-toggle]')).toBeNull();
    });

    it('keeps focus on the same page as filtered rows change and falls back when it leaves', async () => {
        const confidences = reactive(
            new Map([
                [2, 0.2],
                [4, 0.2],
            ]),
        );
        const harness = mountRail({leader: 2, confidences});
        harness.host.querySelector<HTMLButtonElement>('[data-needs-review-toggle]')!.click();
        await nextTick();
        const eye = () => harness.host.querySelector<HTMLButtonElement>('[data-rail-control="exclude"][data-rail-page="4"]')!;
        eye().focus();
        confidences.set(1, 0.2);
        await nextTick();
        await nextTick();
        expect(document.activeElement).toBe(eye());
        confidences.delete(4);
        await nextTick();
        await nextTick();
        expect(document.activeElement).toBe(harness.host.querySelector('[role="listbox"]'));
    });

    it('keeps the review filter enabled during redetection with no current findings', async () => {
        const confidences = reactive(new Map([[2, 0.2]]));
        const harness = mountRail({leader: 2, confidences});
        harness.host.querySelector<HTMLButtonElement>('[data-needs-review-toggle]')!.click();
        await nextTick();
        harness.detectionActive.value = true;
        confidences.clear();
        await nextTick();
        expect(harness.host.querySelector('[data-needs-review-toggle]')?.getAttribute('aria-pressed')).toBe('true');
        harness.detectionActive.value = false;
        await nextTick();
        expect(harness.host.querySelector('[data-needs-review-toggle]')).toBeNull();
    });

    it('uses the visible leader as the range anchor when the old anchor is filtered out', () => {
        const result = resolveScanCleanupSelection({anchor: 1, leader: 2, selectedPages: new Set([1, 2])}, 4, 'range', [2, 3, 4]);
        expect(result.anchor).toBe(2);
        expect([...result.selectedPages]).toEqual([2, 3, 4]);
    });

    it('renders the review count separately from its label with the full accessible name', () => {
        const harness = mountRail({confidences: new Map([[2, 0.2]])});
        const toggle = harness.host.querySelector<HTMLElement>('[data-needs-review-toggle]')!;
        const label = toggle.querySelector('.scan-thumbnail-needs-review-text')!;
        const count = toggle.querySelector('.scan-thumbnail-needs-review-count')!;
        expect(label.textContent).toBe('Needs review · ');
        expect(count.textContent).toBe('1');
        expect(label.contains(count)).toBe(false);
        expect(toggle.getAttribute('aria-label')).toBe('Needs review · 1');
    });

    it('maps a filtered list between positions and pages', () => {
        const order = createScanCleanupListedPageOrder([2, 999_999]);
        expect(order.length).toBe(2);
        expect(order.pageAt(1)).toBe(2);
        expect(order.positionOf(999_999)).toBe(2);
    });

    it('gives every row one include toggle and the same label band', () => {
        const harness = mountRail({
            leader: 2,
            classifications: new Map([[1, 'single-uncut-page']]),
            overrides: {
                '3': {
                    rotationDegrees: 90,
                    layoutOverride: 'auto',
                    excluded: true,
                    manualSplit: null,
                },
            },
        });

        // Selection, exclusion and detection state used to add or remove
        // affordances, which slid the remaining buttons out from under the
        // pointer mid-edit.
        for (const page of [1, 2, 3]) {
            const row = pageRow(harness.host, page);
            expect(row.querySelectorAll('.scan-thumbnail-actions button')).toHaveLength(1);
            expect(row.querySelector('.scan-thumbnail-exclude-toggle')).not.toBeNull();
            expect(row.querySelectorAll('.scan-thumbnail-status')).toHaveLength(1);
        }

        const overlay = harness.host.querySelector<HTMLElement>('.scan-thumbnail-overlay')!;
        const labelBand = harness.host.querySelector<HTMLElement>('.scan-thumbnail-label-band')!;
        expect(overlay.contains(labelBand)).toBe(false);
        expect(labelBand.compareDocumentPosition(overlay) & Node.DOCUMENT_POSITION_PRECEDING).toBeTruthy();
    });

    it('shows explicit loading and unavailable states instead of a blank rail', async () => {
        const loading = mountRail({
            source: null,
            sourcePending: true,
        });
        expect(loading.host.querySelector('.scan-thumbnail-source-state')?.textContent).toContain('Loading source pages…');
        expect(loading.host.querySelector('.scan-thumbnail-source-state')?.getAttribute('role')).toBe('status');

        loading.host.remove();
        const unavailable = mountRail({
            source: null,
            sourcePending: false,
        });
        await nextTick();
        expect(unavailable.host.querySelector('.scan-thumbnail-source-state')?.textContent).toContain('Source pages are unavailable');
        expect(unavailable.host.querySelector('.scan-thumbnail-source-state')?.textContent).toContain('Reopen Scan Cleanup');
        expect(unavailable.host.querySelector('.scan-thumbnail-source-state')?.getAttribute('role')).toBe('alert');
    });

    it('offers re-detection beside the page count', () => {
        const overrides: TScanCleanupPageOverrides = {
            '1': {
                rotationDegrees: 90,
                layoutOverride: 'auto',
                excluded: false,
                manualSplit: null,
            },
        };
        const harness = mountRail({overrides});
        const header = harness.host.querySelector('.scan-thumbnail-rail-header');

        expect(header?.querySelector('strong')).toBeNull();
        expect(header?.querySelector('.scan-thumbnail-sort')).toBeNull();
        const redetect = header?.querySelector<HTMLButtonElement>('.scan-thumbnail-redetect');
        expect(redetect?.disabled).toBe(false);
        redetect?.click();
        expect(harness.redetect).toHaveBeenCalledOnce();
    });

    it('removes thumbnail interaction affordances while cleanup is running', async () => {
        const harness = mountRail({
            overrides: {
                '2': {
                    excluded: false,
                    layoutOverride: 'auto',
                    manualSplit: null,
                    outputModeOverride: 'bw',
                    rotationDegrees: 0,
                },
            },
        });

        harness.disabled.value = true;
        await nextTick();

        const list = harness.host.querySelector<HTMLElement>('[data-thumbnail-list-stub]')!;
        const row = pageRow(harness.host, 2);

        expect(list.getAttribute('aria-disabled')).toBe('true');
        expect(list.getAttribute('tabindex')).toBe('-1');
        expect(row.classList).toContain('is-disabled');
        expect(row.getAttribute('tabindex')).toBe('-1');
        expect(row.querySelector<HTMLButtonElement>('.scan-thumbnail-exclude-toggle')?.disabled).toBe(true);
        expect(harness.host.querySelector<HTMLButtonElement>('.scan-thumbnail-redetect')?.disabled).toBe(true);

        const exclude = row.querySelector<HTMLButtonElement>('.scan-thumbnail-exclude-toggle')!;
        exclude.dispatchEvent(new PointerEvent('pointerenter', {bubbles: true}));
        await nextTick();
        expect(document.body.querySelector('[role="tooltip"]')).toBeNull();

        row.click();
        list.dispatchEvent(
            new KeyboardEvent('keydown', {
                bubbles: true,
                key: 'End',
            }),
        );
        await nextTick();

        expect(harness.leader.value).toBe(1);
        expect([...harness.selected.value]).toEqual([1]);
    });

    it('streams pending detection indicators into the status line page by page', async () => {
        const classifications = reactive(new Map<number, IScanCleanupPreviewMetadata['layoutClassification']>());
        const harness = mountRail({
            classifications,
            detectionActive: true,
        });

        expect(harness.host.querySelectorAll('.scan-thumbnail-detection-pending')).toHaveLength(5);
        expect(harness.host.querySelector('[aria-label="Detecting page 1"]')).not.toBeNull();
        expect(pageRow(harness.host, 1).querySelector('.scan-thumbnail-status')?.textContent).toContain('Detecting…');

        classifications.set(1, 'two-page-spread');
        await nextTick();
        expect(harness.host.querySelectorAll('.scan-thumbnail-detection-pending')).toHaveLength(4);
        expect(pageRow(harness.host, 1).querySelector('.scan-thumbnail-status')?.textContent).toContain('Spread');
    });

    it('settles a page as soon as the running job reports it, while the rest still spin', async () => {
        const classifications = reactive(new Map<number, IScanCleanupPreviewMetadata['layoutClassification']>());
        const settledPages = reactive(new Set<number>());
        const harness = mountRail({
            classifications,
            detectionActive: true,
            settledPages,
        });

        // Reading the document is the long stage of a large job and reports no
        // classifications at all: every page used to spin for its whole run.
        expect(harness.host.querySelectorAll('.scan-thumbnail-detection-pending')).toHaveLength(5);

        settledPages.add(2);
        settledPages.add(4);
        await nextTick();
        expect(harness.host.querySelectorAll('.scan-thumbnail-detection-pending')).toHaveLength(3);
        expect(harness.host.querySelector('[aria-label="Detecting page 2"]')).toBeNull();
        expect(harness.host.querySelector('[aria-label="Detecting page 1"]')).not.toBeNull();

        classifications.set(2, 'two-page-spread');
        await nextTick();
        expect(harness.host.querySelectorAll('.scan-thumbnail-detection-pending')).toHaveLength(3);
        expect(pageRow(harness.host, 2).querySelector('.scan-thumbnail-status')?.textContent).toContain('Spread');
    });

    it('supports single, Ctrl/Cmd toggle, Shift range, and keyboard leader navigation', async () => {
        const harness = mountRail();
        const row = (page: number) =>
            harness.host.querySelector<HTMLElement>(`.scan-thumbnail-overlay[data-page-number="${String(page)}"]`)?.parentElement;

        row(2)?.click();
        await nextTick();
        expect(harness.leader.value).toBe(2);
        expect([...harness.selected.value]).toEqual([2]);

        row(4)?.dispatchEvent(
            new MouseEvent('click', {
                bubbles: true,
                ctrlKey: true,
            }),
        );
        await nextTick();
        expect(harness.leader.value).toBe(4);
        expect([...harness.selected.value]).toEqual([2, 4]);

        row(1)?.dispatchEvent(
            new MouseEvent('click', {
                bubbles: true,
                shiftKey: true,
            }),
        );
        await nextTick();
        expect(harness.leader.value).toBe(1);
        expect([...harness.selected.value]).toEqual([1, 2, 3, 4]);

        const list = harness.host.querySelector<HTMLElement>('[data-thumbnail-list-stub]')!;
        list.dispatchEvent(
            new KeyboardEvent('keydown', {
                bubbles: true,
                key: 'End',
            }),
        );
        await nextTick();
        expect(harness.leader.value).toBe(5);
        expect([...harness.selected.value]).toEqual([5]);
        expect(harness.host.querySelector('[data-position="5"]')?.getAttribute('data-current')).toBe('true');

        list.dispatchEvent(
            new KeyboardEvent('keydown', {
                bubbles: true,
                key: 'PageUp',
            }),
        );
        await nextTick();
        expect(harness.leader.value).toBe(1);

        // The keyboard builds a multi-page selection too.
        for (let step = 0; step < 2; step += 1) {
            list.dispatchEvent(
                new KeyboardEvent('keydown', {
                    bubbles: true,
                    key: 'ArrowDown',
                    shiftKey: true,
                }),
            );
            await nextTick();
        }
        expect(harness.leader.value).toBe(3);
        expect([...harness.selected.value].sort()).toEqual([1, 2, 3]);
        for (const repeat of [false, true, true]) {
            const event = new KeyboardEvent('keydown', {
                bubbles: true,
                cancelable: true,
                key: ' ',
                repeat,
            });
            list.dispatchEvent(event);
            await nextTick();
            expect(event.defaultPrevented).toBe(true);
            expect([...harness.selected.value].sort()).toEqual([1, 2]);
        }
    });

    it('summarises layout, output mode, rotation, and exclusion as one status line', () => {
        const harness = mountRail({
            leader: 2,
            selected: new Set([2, 3]),
            classifications: new Map([[2, 'single-uncut-page']]),
            processed: new Set([1, 2]),
            recommendedOutputModes: new Map([[2, 'grayscale']]),
            overrides: {
                '2': {
                    rotationDegrees: 90,
                    layoutOverride: 'auto',
                    excluded: false,
                    manualSplit: null,
                },
                '3': {
                    rotationDegrees: 0,
                    layoutOverride: 'keep-left',
                    excluded: true,
                    manualSplit: null,
                },
            },
        });
        const page2 = pageRow(harness.host, 2);
        const page3 = pageRow(harness.host, 3);

        expect(page2.querySelector('.scan-thumbnail-status')?.textContent).toBe('Single · Gray · 90°');
        expect(page2.querySelector('[data-icon="i-ph-check-circle"]')).not.toBeNull();
        // An excluded page says only that: the layout and mode it would have
        // been given are irrelevant while it stays out of the output.
        expect(page3.querySelector('.scan-thumbnail-status')?.textContent).toBe('Excluded');
        expect(page3.querySelector('.scan-thumbnail-overlay')?.classList.contains('is-excluded')).toBe(true);
        expect(page3.querySelector('.scan-thumbnail-page-number')?.classList.contains('is-excluded')).toBe(true);
        expect(page3.querySelector('[data-icon="i-ph-check-circle"]')).toBeNull();

        const page3Toggle = page3.querySelector<HTMLButtonElement>('.scan-thumbnail-exclude-toggle')!;
        expect(page3Toggle.getAttribute('role')).toBe('switch');
        expect(page3Toggle.getAttribute('aria-checked')).toBe('false');
        expect(page3Toggle.querySelector('[data-icon="i-ph-eye-slash"]')).not.toBeNull();
        page3Toggle.click();
        expect(harness.exclusionUpdates.at(-1)).toEqual([[2, 3], false]);
    });

    it('marks pages with their own output setting', () => {
        const harness = mountRail({
            overrides: {
                '2': {
                    rotationDegrees: 0,
                    layoutOverride: 'auto',
                    excluded: false,
                    manualSplit: null,
                    outputModeOverride: 'color',
                },
            },
        });

        expect(pageRow(harness.host, 2).querySelector('.scan-thumbnail-customized')).not.toBeNull();
        expect(pageRow(harness.host, 1).querySelector('.scan-thumbnail-customized')).toBeNull();
        expect(pageRow(harness.host, 2).querySelector('.scan-thumbnail-status')?.textContent).toBe('Color');
    });

    it('marks a page by its difference from the all-pages value it inherits', () => {
        const overrides: TScanCleanupPageOverrides = {};
        const pageOverrideDefaults = createScanCleanupPageOverride({rotationDegrees: 90});
        attachScanCleanupPageOverrideDefaults(overrides, pageOverrideDefaults);
        setScanCleanupPageOverride(overrides, requirePageNumber(2), createScanCleanupPageOverride({rotationDegrees: 0}));

        const differs = mountRail({overrides, pageOverrideDefaults});
        expect(pageRow(differs.host, 2).querySelector('.scan-thumbnail-customized')).not.toBeNull();
        expect(pageRow(differs.host, 1).querySelector('.scan-thumbnail-customized')).toBeNull();
        differs.host.remove();

        setScanCleanupPageOverride(overrides, requirePageNumber(2), createScanCleanupPageOverride({rotationDegrees: 90}));
        const matches = mountRail({overrides, pageOverrideDefaults});
        expect(pageRow(matches.host, 2).querySelector('.scan-thumbnail-customized')).toBeNull();
    });

    it('clears customization after rotating a page back to its inherited value', () => {
        const overrides: TScanCleanupPageOverrides = {};
        // The rotation reset leaves empty collections behind; they resolve like omitted fields.
        const rotatedBack = updateScanCleanupPageOverrideRotation(createScanCleanupPageOverride({rotationDegrees: 90}), 0);
        expect(rotatedBack.manualZones).toEqual({
            picture: [],
            fill: [],
        });
        setScanCleanupPageOverride(overrides, requirePageNumber(2), rotatedBack);
        const harness = mountRail({overrides});
        expect(pageRow(harness.host, 2).querySelector('.scan-thumbnail-customized')).toBeNull();
        expect(overrides).toEqual({});
    });

    it('shows effective fixed and lossless modes in the status line', () => {
        const fixed = mountRail({
            documentOutputMode: 'bw',
            classifications: new Map([[2, 'single-uncut-page']]),
            recommendedOutputModes: new Map([[2, 'color']]),
        });
        expect(pageRow(fixed.host, 2).querySelector('.scan-thumbnail-status')?.textContent).toBe('Single · B&W');
        const lossless = mountRail({
            documentOutputMode: 'bw',
            preserveOriginalQuality: true,
        });
        expect(pageRow(lossless.host, 2).querySelector('.scan-thumbnail-status')?.textContent).toBe('');
    });

    it('keeps an explicit override in the status line while fresh recommendations arrive', async () => {
        const recommendations = reactive(new Map<number, 'bw' | 'mixed' | 'grayscale' | 'color'>());
        const harness = mountRail({
            overrides: {
                '2': {
                    rotationDegrees: 0,
                    layoutOverride: 'auto',
                    excluded: false,
                    manualSplit: null,
                    outputModeOverride: 'color',
                },
            },
            recommendedOutputModes: recommendations,
        });

        expect(pageRow(harness.host, 2).querySelector('.scan-thumbnail-status')?.textContent).toBe('Color');
        expect(pageRow(harness.host, 1).querySelector('.scan-thumbnail-status')?.textContent).toBe('');

        recommendations.set(1, 'bw');
        recommendations.set(2, 'grayscale');
        await nextTick();

        expect(pageRow(harness.host, 1).querySelector('.scan-thumbnail-status')?.textContent).toBe('B&W');
        expect(pageRow(harness.host, 2).querySelector('.scan-thumbnail-status')?.textContent).toBe('Color');
    });

    it('flags sideways text and low confidence on one marked button that opens the fix', async () => {
        const harness = mountRail({
            leader: 1,
            classifications: new Map([[2, 'two-page-spread']]),
            confidences: new Map([[2, 0.4]]),
            recommendedOutputModes: new Map([[2, 'mixed']]),
            recommendedOutputModeConfidences: new Map([[2, 0.83]]),
            textAxes: new Map([
                [
                    2,
                    {
                        sideways: true,
                        confidence: 0.98,
                    },
                ],
            ]),
        });
        const toggle = pageRow(harness.host, 2).querySelector<HTMLButtonElement>('.scan-thumbnail-attention')!;
        expect(toggle.querySelector('[data-icon="i-ph-warning"]')).not.toBeNull();
        expect(pageRow(harness.host, 1).querySelector('.scan-thumbnail-attention')).toBeNull();
        expect(toggle.getAttribute('aria-label')).toBe(
            'Detected as "Spread · 40%" with low layout confidence — check this page and set its layout manually if wrong. ' +
                'Text appears sideways — set rotation (90° or 270°).',
        );
        toggle.click();
        await nextTick();
        expect(harness.inspectedPages).toEqual([2]);
        expect(harness.leader.value).toBe(1);
    });

    it('drops the sideways-text notice after a non-zero page rotation', () => {
        const harness = mountRail({
            textAxes: new Map([
                [
                    2,
                    {
                        sideways: true,
                        confidence: 0.98,
                    },
                ],
            ]),
            overrides: {
                '2': {
                    rotationDegrees: 90,
                    layoutOverride: 'auto',
                    excluded: false,
                    manualSplit: null,
                },
            },
        });
        expect(pageRow(harness.host, 2).querySelector('.scan-thumbnail-attention')).toBeNull();
    });

    it('renders the include/exclude hint through AppTooltip on pointer hover and keyboard focus', async () => {
        const harness = mountRail();
        const toggle = pageRow(harness.host, 2).querySelector<HTMLButtonElement>('.scan-thumbnail-exclude-toggle')!;

        toggle.dispatchEvent(new PointerEvent('pointerenter', {bubbles: true}));
        await nextTick();
        expect(document.body.querySelector('[role="tooltip"]')?.textContent).toBe('Include in output');

        toggle.dispatchEvent(new PointerEvent('pointerleave', {bubbles: true}));
        toggle.dispatchEvent(new FocusEvent('focusin', {bubbles: true}));
        await nextTick();
        expect(document.body.querySelector('[role="tooltip"]')?.textContent).toBe('Include in output');
    });

    it('shows a live spinning badge on active pages and replaces it with the processed checkmark when done', async () => {
        realLocale = 'en';
        const harness = mountRail({
            activePages: new Set([2, 3]),
            overrides: {
                '3': {
                    rotationDegrees: 0,
                    layoutOverride: 'auto',
                    excluded: true,
                    manualSplit: null,
                },
            },
        });

        const page1 = pageRow(harness.host, 1);
        const page2 = pageRow(harness.host, 2);
        const page3 = pageRow(harness.host, 3);

        expect(page1.querySelector('[data-page-active="true"]')).toBeNull();
        const spinner = page2.querySelector<HTMLElement>('[data-page-active="true"]');
        expect(spinner).not.toBeNull();
        expect(spinner?.classList.contains('scan-thumbnail-active')).toBe(true);
        expect(spinner?.classList.contains('is-spinning')).toBe(true);
        expect(spinner?.getAttribute('data-icon')).toBe('i-ph-circle-notch');
        expect(spinner?.getAttribute('aria-label')).toBe('Processing page 2');
        expect(page2.querySelector('.scan-thumbnail-processed')).toBeNull();
        // Excluded pages do not display a live processing badge.
        expect(page3.querySelector('[data-page-active="true"]')).toBeNull();

        harness.activePages.value = new Set();
        harness.processed.value = new Set([2]);
        await nextTick();

        expect(page2.querySelector('[data-page-active="true"]')).toBeNull();
        expect(page2.querySelector('.scan-thumbnail-processed')).not.toBeNull();
    });
});

it.each([
    ['en', '1 source page'],
    ['fr', '1 page source'],
] as const)('renders the one-page accessible source count in %s', (locale, expected) => {
    realLocale = locale;
    const {host} = mountRail({source: createSource(1)});
    const label = host.querySelector('.scan-thumbnail-rail-count');
    expect(label?.textContent).toBe('1');
    expect(label?.getAttribute('aria-label')).toBe(expected);
});
