<template>
    <aside
        ref="railRoot"
        class="scan-thumbnail-rail"
        :aria-label="t('scanCleanup.pages.title')"
    >
        <header
            class="scan-thumbnail-rail-header"
            :class="{ 'has-needs-review': flaggedCount > 0 || needsReviewOnly }"
        >
            <AppTooltip
                :text="t('scanCleanup.pages.count', { count: railPageCount })"
                usefulness="overflow"
            >
                <div class="scan-thumbnail-rail-heading">
                    <span
                        class="scan-thumbnail-rail-title"
                        aria-hidden="true"
                        >{{ t('scanCleanup.pages.title') }}</span
                    >
                    <span
                        class="scan-thumbnail-rail-count"
                        :aria-label="t('scanCleanup.pages.count', { count: railPageCount })"
                        >{{ railPageCount }}</span
                    >
                </div>
            </AppTooltip>
            <div class="scan-thumbnail-rail-actions">
                <AppTooltip
                    v-if="flaggedCount > 0 || needsReviewOnly"
                    :text="needsReviewLabel"
                    usefulness="overflow"
                >
                    <AppButton
                        class="scan-thumbnail-needs-review"
                        type="button"
                        color="neutral"
                        variant="ghost"
                        size="xs"
                        :aria-label="needsReviewLabel"
                        :aria-pressed="needsReviewOnly"
                        :disabled="disabled"
                        data-needs-review-toggle
                        @click="needsReviewOnly = !needsReviewOnly"
                    >
                        <span class="scan-thumbnail-needs-review-text">{{ needsReviewParts.lead }}</span>
                        <span
                            v-if="needsReviewParts.count"
                            class="scan-thumbnail-needs-review-count"
                            >{{ needsReviewParts.count }}</span
                        >
                        <span
                            v-if="needsReviewParts.trail"
                            class="scan-thumbnail-needs-review-text"
                            >{{ needsReviewParts.trail }}</span
                        >
                    </AppButton>
                </AppTooltip>
                <AppTooltip
                    :text="t('scanCleanup.detectAll.action')"
                    usefulness="always"
                >
                    <AppButton
                        class="scan-thumbnail-redetect"
                        type="button"
                        color="neutral"
                        variant="ghost"
                        size="xs"
                        square
                        icon="i-ph-arrows-clockwise"
                        :aria-label="t('scanCleanup.detectAll.action')"
                        :disabled="disabled || !canRedetect"
                        @click="emit('redetect')"
                    />
                </AppTooltip>
            </div>
        </header>

        <div
            v-if="!source"
            class="scan-thumbnail-source-state"
            :class="{ 'is-error': !sourcePending }"
            :role="sourcePending ? 'status' : 'alert'"
            :aria-live="sourcePending ? 'polite' : 'assertive'"
        >
            <AppIcon
                :name="sourcePending ? 'i-ph-circle-notch' : 'i-ph-warning-circle'"
                :class="{ 'is-spinning': sourcePending }"
            />
            <strong>{{ sourcePending ? t('scanCleanup.pages.sourceLoading') : t('scanCleanup.pages.sourceUnavailable') }}</strong>
            <span v-if="!sourcePending">{{ t('scanCleanup.pages.sourceUnavailableHint') }}</span>
        </div>

        <DocumentThumbnailList
            v-else
            ref="thumbnailList"
            class="scan-thumbnail-list"
            :source="orderedSource"
            :is-active="active"
            :current-page="leaderPosition"
            :selected-pages="selectedPositions"
            :document-page="naturalPage"
            :item-metrics-key="leaderPosition"
            :disabled="disabled"
            item-tag="div"
            data-compare-hold-allowed
            :aria-disabled="disabled"
            :aria-label="t('scanCleanup.pages.title')"
            :tabindex="disabled ? -1 : 0"
            @go-to-page="handleRowClick"
            @keydown="handleKeydown"
        >
            <template #overlay="{ pageNumber: position }">
                <template
                    v-for="overlay in [resolveOverlayProjection(position)]"
                    :key="overlay.page"
                >
                    <div
                        v-bind="overlay.containerAttrs"
                        role="gridcell"
                    >
                        <div
                            class="scan-thumbnail-actions"
                            @click.stop
                            @pointerdown.stop
                        >
                            <AppTooltip
                                :disabled="disabled"
                                :text="overlay.includeLabel"
                                usefulness="always"
                            >
                                <AppButton
                                    v-bind="overlay.toggleProps"
                                    @click="toggleExcluded(overlay.page)"
                                />
                            </AppTooltip>
                        </div>
                    </div>
                </template>
            </template>
            <template #label="{ pageNumber: position }">
                <template
                    v-for="label in [resolveLabelProjection(position)]"
                    :key="label.page"
                >
                    <span class="scan-thumbnail-label-band">
                        <span class="scan-thumbnail-label-row">
                            <span
                                class="scan-thumbnail-page-number"
                                :class="{ 'is-excluded': label.excluded }"
                                >{{ label.page }}</span
                            >
                            <span class="scan-thumbnail-markers">
                                <span
                                    v-if="label.customized"
                                    class="scan-thumbnail-customized"
                                    role="img"
                                    :aria-label="t('scanCleanup.settings.scope.pageCustomized')"
                                />
                                <AppIcon
                                    v-if="label.active"
                                    name="i-ph-circle-notch"
                                    mode="svg"
                                    class="scan-thumbnail-active is-spinning"
                                    data-page-active="true"
                                    :aria-label="label.activeLabel"
                                />
                                <AppIcon
                                    v-else-if="label.processed"
                                    name="i-ph-check-circle"
                                    mode="svg"
                                    class="scan-thumbnail-processed"
                                    :aria-label="t('scanCleanup.pages.processed')"
                                />
                                <AppTooltip
                                    v-else-if="label.attentionText"
                                    :text="label.attentionText"
                                    usefulness="always"
                                >
                                    <button
                                        type="button"
                                        class="scan-thumbnail-attention"
                                        data-rail-control="attention"
                                        :data-rail-page="label.page"
                                        :aria-label="label.attentionText"
                                        :disabled="disabled"
                                        @click.stop="emit('inspect-page', label.page)"
                                        @pointerdown.stop
                                    >
                                        <AppIcon
                                            name="i-ph-warning"
                                            mode="svg"
                                            aria-hidden="true"
                                        />
                                    </button>
                                </AppTooltip>
                            </span>
                        </span>
                        <AppTooltip
                            :text="label.summary"
                            usefulness="overflow"
                        >
                            <span
                                class="scan-thumbnail-status"
                                :class="{
                                    'is-excluded': label.excluded,
                                    'scan-thumbnail-detection-pending': label.detectionPending,
                                }"
                                >{{ label.summary }}</span
                            >
                        </AppTooltip>
                    </span>
                </template>
            </template>
        </DocumentThumbnailList>
    </aside>
</template>

<script setup lang="ts">
import type {
    IScanCleanupMarginsMm,
    IScanCleanupPageOverride,
    IScanCleanupPreviewMetadata,
    IScanCleanupTextAxis,
    TScanCleanupOutputMode,
    TScanCleanupOutputModeSetting,
    TScanCleanupPageOverrides,
} from '@contracts/scan-cleanup/electronApiScanCleanup';
import type { IScanCleanupPageReviewEvidence } from '@contracts/scan-cleanup/scanCleanupPageReviewEvidence';
import type { IScanCleanupMatchedSizeReviewEntry } from '@contracts/scan-cleanup/scanCleanupMatchedSizeReview';
import { resolveScanCleanupEffectiveOutputMode } from '@contracts/scan-cleanup/electronApiScanCleanup';
import { requirePageNumber } from '@contracts/pageNumbers';
import { getScanCleanupPageOverride, isScanCleanupPageOverrideInherited } from '@contracts/scan-cleanup/scanCleanupPageOverrides';
import DocumentThumbnailList from '@app/components/document-viewer/DocumentThumbnailList.vue';
import type { IDocumentPageSource } from '@app/modules/document-viewer/public/pageSource';
import {
    isScanCleanupPageFlagged,
    resolveScanCleanupPageFindingEvidence,
    type IScanCleanupPageLayoutReview,
    scanCleanupLayoutLabel,
    scanCleanupOutputModeShortLabel,
    scanCleanupPageAttentionHints,
} from '@app/modules/scan-cleanup/runtime/describeScanCleanupPage';
import type {
    IScanCleanupPageOrder,
    TScanCleanupOrderedPages,
    TScanCleanupSelectionIntent,
} from '@app/modules/scan-cleanup/runtime/resolveScanCleanupSelection';
import {
    createScanCleanupListedPageOrder,
    createScanCleanupNaturalPageOrder,
} from '@app/modules/scan-cleanup/runtime/resolveScanCleanupSelection';

const PAGE_KEYBOARD_STEP = 5;

const {
    source,
    totalPages,
    selectionLeader,
    selectedPages,
    overrides,
    pageOverrideDefaults = undefined,
    marginsMm = undefined,
    classifications,
    confidences,
    documentOutputMode,
    preserveOriginalQuality,
    recommendedOutputModes = undefined,
    textAxes = undefined,
    reviewEvidence = undefined,
    layoutReviews = undefined,
    sizeReviews = undefined,
    disabled,
    canRedetect = false,
    processedPages = undefined,
    activePages = undefined,
    sourcePending = false,
    detectionActive = false,
    settledPages = undefined,
    active = false,
} = defineProps<{
    source: IDocumentPageSource | null;
    totalPages: number;
    selectionLeader: number;
    selectedPages: ReadonlySet<number>;
    overrides: TScanCleanupPageOverrides;
    pageOverrideDefaults?: IScanCleanupPageOverride | undefined;
    marginsMm?: IScanCleanupMarginsMm;
    classifications: ReadonlyMap<number, IScanCleanupPreviewMetadata['layoutClassification']>;
    confidences: ReadonlyMap<number, number>;
    documentOutputMode: TScanCleanupOutputModeSetting;
    preserveOriginalQuality: boolean;
    recommendedOutputModes?: ReadonlyMap<number, TScanCleanupOutputMode>;
    textAxes?: ReadonlyMap<number, IScanCleanupTextAxis>;
    /** Every page detection left a question about, including pages without a current result. */
    reviewEvidence?: ReadonlyMap<number, IScanCleanupPageReviewEvidence>;
    /** Pages whose current result leaves a layout question, with its evidence. */
    layoutReviews?: ReadonlyMap<number, IScanCleanupPageLayoutReview>;
    /** Each page's open, settled effect on the matched page size. */
    sizeReviews?: ReadonlyMap<number, IScanCleanupMatchedSizeReviewEntry>;
    disabled: boolean;
    canRedetect?: boolean;
    processedPages?: ReadonlySet<number>;
    activePages?: ReadonlySet<number>;
    sourcePending?: boolean;
    detectionActive?: boolean;
    settledPages?: ReadonlySet<number>;
    /** Whether this workspace is the visible tab; thumbnails render only then. */
    active?: boolean;
}>();
const emit = defineEmits<{
    'inspect-page': [page: number];
    redetect: [];
    'select-page': [page: number, intent: TScanCleanupSelectionIntent, orderedPages: TScanCleanupOrderedPages];
    'update:excluded': [pages: readonly number[], excluded: boolean];
}>();
const { t } = useTypedI18n();
// The rows come from the source document, so its page count is the one every
// row, its order and its override lookup are validated against; while a
// restored tab reloads, `totalPages` can still describe another state.
const railPageCount = computed(() => source?.pageCount ?? totalPages);

function isRailPage(page: number) {
    return Number.isInteger(page) && page >= 1 && page <= railPageCount.value;
}

// The facts the page's findings are about. A page that left the bounded
// result window keeps the verdict its review evidence recorded.
function findingFacts(page: number, override: IScanCleanupPageOverride) {
    const evidence = resolveScanCleanupPageFindingEvidence(page, confidences, textAxes, reviewEvidence, layoutReviews);
    return {
        ...evidence,
        classification: classifications.get(page) ?? evidence.classification,
        override,
        sizeReview: sizeReviews?.get(page),
    };
}

// Only pages detection or the matched-size plan has named can need review, so
// the flag test runs over those entries, never over every page of a large
// document.
const flaggedPages = computed(() => {
    const candidates = new Set<number>();
    for (const pages of [confidences.keys(), textAxes?.keys() ?? [], reviewEvidence?.keys() ?? [], sizeReviews?.keys() ?? []]) {
        for (const page of pages) {
            if (isRailPage(page)) {
                candidates.add(page);
            }
        }
    }
    return [...candidates]
        .filter((page) => isScanCleanupPageFlagged(findingFacts(page, pageOverride(page))))
        .sort((left, right) => left - right);
});
const flaggedCount = computed(() => flaggedPages.value.length);
const needsReviewOnly = ref(false);
const needsReviewLabel = computed(() => t('scanCleanup.pages.needsReview', { count: flaggedCount.value }));
// The count stays whole while the words give way to a narrow rail, wherever
// the language puts it in the label.
const needsReviewParts = computed(() => {
    const label = needsReviewLabel.value;
    const count = String(flaggedCount.value);
    const index = label.lastIndexOf(count);
    return index < 0
        ? {
              lead: label,
              count: '',
              trail: '',
          }
        : {
              lead: label.slice(0, index),
              count,
              trail: label.slice(index + count.length),
          };
});
// With nothing left to review the filter turns off, so a later detection
// that finds new questions does not reopen a narrowed rail. While detection is
// still measuring, an answered page's other question can return, so the
// filter waits for detection to settle first.
watch([flaggedCount, () => detectionActive], ([count, detecting]) => {
    if (count === 0 && !detecting) {
        needsReviewOnly.value = false;
    }
});
// The filtered rail keeps the page being edited, so answering its question
// does not pull it out from under the user; it leaves once another page leads.
const displayedPages = computed<readonly number[] | null>((previous) => {
    if (!needsReviewOnly.value) {
        return null;
    }
    const pages = new Set(flaggedPages.value);
    if (isRailPage(selectionLeader)) {
        pages.add(selectionLeader);
    }
    const next = [...pages].sort((left, right) => left - right);
    return previous && previous.length === next.length && previous.every((page, index) => page === next[index]) ? previous : next;
});
const orderedPages = computed<IScanCleanupPageOrder>(() => {
    const pages = displayedPages.value;
    return pages ? createScanCleanupListedPageOrder(pages) : createScanCleanupNaturalPageOrder(railPageCount.value);
});
const orderedSource = computed<IDocumentPageSource | null>(() => {
    const currentSource = source;
    const order = orderedPages.value;
    if (!currentSource) {
        return null;
    }
    function mapRequest(request: Parameters<IDocumentPageSource['renderPage']>[0]) {
        return {
            ...request,
            pageNumber: order.pageAt(request.pageNumber) ?? request.pageNumber,
        };
    }
    const thumbnailProvider = currentSource.thumbnailProvider;
    return {
        kind: currentSource.kind,
        documentRef: currentSource.documentRef,
        pageCount: order.length,
        // Every projection names its pages and backing source, so a page
        // answered in Needs review keeps its thumbnail when the filtered list
        // around it changes, without reusing pixels across a reloaded source.
        sourceIdentity: currentSource,
        sourcePageAt: (position) => order.pageAt(position) ?? position,
        getPageMetrics(position, signal) {
            return currentSource.getPageMetrics(order.pageAt(position) ?? position, signal);
        },
        renderPage(request) {
            return currentSource.renderPage(mapRequest(request));
        },
        thumbnailProvider: thumbnailProvider
            ? {
                  renderThumbnail(request) {
                      return thumbnailProvider.renderThumbnail(mapRequest(request));
                  },
              }
            : undefined,
        dispose() {},
    };
});
const leaderPosition = computed(() => Math.max(1, orderedPages.value.positionOf(selectionLeader)));

defineExpose({
    /** Narrows the rail to the pages that need review, as its own toggle does. */
    showNeedsReview() {
        if (!disabled && flaggedCount.value > 0) {
            needsReviewOnly.value = true;
        }
    },
});

const railRoot = useTemplateRef<HTMLElement>('railRoot');
const thumbnailList = useTemplateRef<{ revealPage?: (position: number) => Promise<unknown> }>('thumbnailList');

// Toggling the filter replaces the rows, and the list keeps its scroll place
// by position, which now holds another page. Once the list has placed the new
// rows, the leader is brought into view; the later placement wins.
watch(
    needsReviewOnly,
    () => {
        void thumbnailList.value?.revealPage?.(leaderPosition.value);
    },
    { flush: 'post' },
);

interface IRailFocus {
    page: number;
    control: string | null;
}

function readRailFocus(order: IScanCleanupPageOrder): IRailFocus | null {
    const root = railRoot.value;
    const focused = document.activeElement;
    if (!root || !(focused instanceof HTMLElement) || !root.contains(focused)) {
        return null;
    }
    const control = focused.closest<HTMLElement>('[data-rail-control]');
    if (control) {
        return {
            page: Number(control.dataset.railPage),
            control: control.dataset.railControl ?? null,
        };
    }
    const row = focused.closest<HTMLElement>('[data-thumbnail-page]');
    const page = row ? order.pageAt(Number(row.dataset.thumbnailPage)) : undefined;
    return page === undefined
        ? null
        : {
              page,
              control: null,
          };
}

function restoreRailFocus(focus: IRailFocus) {
    const root = railRoot.value;
    if (!root) {
        return;
    }
    const position = orderedPages.value.positionOf(focus.page);
    const target =
        position < 1
            ? null
            : focus.control === null
              ? root.querySelector<HTMLElement>(`[data-thumbnail-page="${String(position)}"]`)
              : root.querySelector<HTMLElement>(`[data-rail-control="${focus.control}"][data-rail-page="${String(focus.page)}"]`);
    (target ?? root.querySelector<HTMLElement>('[role="grid"]'))?.focus({ preventScroll: true });
}

// Rows sit at positions, so when the filtered order shifts, focus inside the
// rail follows its page rather than the position: a key press then acts on
// the page the user had focused, or on the list once that page has left it.
watch(
    orderedPages,
    (_, previous) => {
        const focus = readRailFocus(previous);
        if (focus) {
            void nextTick(() => restoreRailFocus(focus));
        }
    },
    { flush: 'pre' },
);
const selectedPositions = computed(() => {
    const positions = new Set<number>();
    for (const page of selectedPages) {
        const position = orderedPages.value.positionOf(page);
        if (position >= 1) {
            positions.add(position);
        }
    }
    return positions;
});

function naturalPage(position: number) {
    return orderedPages.value.pageAt(position) ?? position;
}

function pageOverride(page: number) {
    return getScanCleanupPageOverride(overrides, requirePageNumber(page), pageOverrideDefaults, marginsMm);
}

function isCustomized(override: IScanCleanupPageOverride) {
    return !isScanCleanupPageOverrideInherited(overrides, override);
}

// The eye on a page of a multi-page selection acts on the whole selection,
// pages the filter hides included; on any other page it acts on that page.
function eyeTargetsSelection(page: number) {
    return selectedPages.size >= 2 && selectedPages.has(page);
}

function toggleExcluded(page: number) {
    if (disabled) {
        return;
    }
    const pages = eyeTargetsSelection(page) ? [...selectedPages].sort((left, right) => left - right) : [page];
    emit('update:excluded', pages, !pageOverride(page).excluded);
}

function displayedOutputMode(page: number, override: IScanCleanupPageOverride) {
    return resolveScanCleanupEffectiveOutputMode({
        options: {
            outputMode: documentOutputMode,
            preserveOriginalQuality,
        },
        pageOverride: override,
        detectedOutputMode: recommendedOutputModes?.get(page),
    });
}

function classificationKind(page: number) {
    const classification = classifications.get(page);
    if (classification === 'two-page-spread') {
        return 'spread';
    }
    if (classification === 'page-with-offcut') {
        return 'offcut';
    }
    if (classification === 'single-uncut-page') {
        return 'single';
    }
    return 'unclassified';
}

// One sentence per thumbnail instead of a strip of chips: what the page will be
// cut into, rendered as, and rotated by, dropped to "Excluded" when it will not
// reach the output at all. Original images keeps every scan as it is, so no
// page has an output mode to name.
function statusSummary(page: number, override: IScanCleanupPageOverride) {
    if (override.excluded) {
        return t('scanCleanup.pages.excludedBadge');
    }
    const rotation = override.rotationDegrees;
    return [
        scanCleanupLayoutLabel(t, override, classifications.get(page)),
        preserveOriginalQuality ? '' : scanCleanupOutputModeShortLabel(t, displayedOutputMode(page, override)),
        rotation === 0 ? '' : `${rotation}°`,
    ]
        .filter(Boolean)
        .join(' · ');
}

function attentionText(page: number, override: IScanCleanupPageOverride) {
    return scanCleanupPageAttentionHints(t, findingFacts(page, override))
        .map((hint) => hint.text)
        .join(' ');
}

function isPageActive(page: number, override: IScanCleanupPageOverride) {
    return activePages?.has(page) === true && processedPages?.has(page) !== true && !override.excluded;
}

// Only pages actively being analyzed show "Detecting…" in the status line;
// the single spinner in the markers slot carries the live activity cue for both
// detection and cleanup, so queued pages stay quiet and active pages never show
// two spinners at once.
function isDetectionPending(page: number, isActive: boolean) {
    return detectionActive && isActive && !classifications.has(page) && settledPages?.has(page) !== true;
}

function includeLabel(page: number, override: IScanCleanupPageOverride) {
    if (eyeTargetsSelection(page)) {
        return t(override.excluded ? 'scanCleanup.pages.includeSelectedInOutput' : 'scanCleanup.pages.excludeSelectedInOutput', {
            count: selectedPages.size,
        });
    }
    return t(override.excluded ? 'scanCleanup.pages.excludedFromOutput' : 'scanCleanup.pages.includeInOutput');
}

function resolveOverlayProjection(position: number) {
    const page = naturalPage(position);
    const override = pageOverride(page);
    const label = includeLabel(page, override);
    return {
        page,
        containerAttrs: {
            class: ['scan-thumbnail-overlay', { 'is-excluded': override.excluded }],
            'data-page-number': page,
            'data-classification': classificationKind(page),
        },
        includeLabel: label,
        toggleProps: {
            type: 'button' as const,
            class: ['scan-thumbnail-exclude-toggle', { 'is-excluded': override.excluded }],
            color: 'neutral' as const,
            variant: 'soft' as const,
            size: 'xs' as const,
            square: true,
            icon: override.excluded ? 'i-ph-eye-slash' : 'i-ph-eye',
            role: 'switch',
            'data-rail-control': 'exclude',
            'data-rail-page': page,
            'aria-checked': !override.excluded,
            'aria-label': label,
            disabled,
        },
    };
}

function resolveLabelProjection(position: number) {
    const page = naturalPage(position);
    const override = pageOverride(page);
    const isActive = isPageActive(page, override);
    const processed = !isActive && processedPages?.has(page) === true;
    const detectionPending = isDetectionPending(page, isActive);
    return {
        page,
        excluded: override.excluded,
        customized: isCustomized(override),
        active: isActive,
        activeLabel: isActive
            ? t(detectionActive ? 'scanCleanup.pages.detectionPending' : 'scanCleanup.pages.processing', { page })
            : undefined,
        processed,
        attentionText: !isActive && !processed ? attentionText(page, override) : '',
        detectionPending,
        summary: detectionPending ? t('scanCleanup.pages.detecting') : statusSummary(page, override),
    };
}

function handleRowClick(position: number, event?: MouseEvent) {
    if (disabled) {
        return;
    }
    const intent: TScanCleanupSelectionIntent = event?.shiftKey ? 'range' : event?.ctrlKey || event?.metaKey ? 'toggle' : 'single';
    emit('select-page', naturalPage(position), intent, orderedPages.value);
}

const KEY_TARGETS: Readonly<Record<string, (position: number, count: number) => number>> = {
    ArrowUp: (position) => position - 1,
    ArrowDown: (position) => position + 1,
    Home: () => 1,
    End: (_, count) => count,
    PageUp: (position) => position - PAGE_KEYBOARD_STEP,
    PageDown: (position) => position + PAGE_KEYBOARD_STEP,
};
function handleKeydown(event: KeyboardEvent) {
    if (disabled || (event.target instanceof Element && event.target.closest('button, input, select'))) {
        return;
    }
    const pages = orderedPages.value;
    if (event.key === ' ') {
        event.preventDefault();
        if (!event.repeat) {
            emit('select-page', selectionLeader, 'toggle', pages);
        }
        return;
    }
    const target = KEY_TARGETS[event.key]?.(Math.max(1, pages.positionOf(selectionLeader)), pages.length);
    const page = target === undefined ? undefined : pages.pageAt(Math.min(pages.length, Math.max(1, target)));
    if (page === undefined) {
        return;
    }
    event.preventDefault();
    emit('select-page', page, event.shiftKey ? 'range' : 'single', pages);
}
</script>

<style scoped>
.scan-thumbnail-rail {
    display: flex;
    min-width: 0;
    min-height: 0;
    flex-direction: column;
    background: var(--app-sidebar-bg);
    container-type: inline-size;
}

.scan-thumbnail-rail-header,
.scan-thumbnail-rail-heading,
.scan-thumbnail-rail-actions,
.scan-thumbnail-actions {
    display: flex;
    align-items: center;
}

.scan-thumbnail-rail-header {
    box-sizing: border-box;
    height: var(--app-scan-header-height);
    min-height: var(--app-scan-header-height);
    flex: 0 0 var(--app-scan-header-height);
    justify-content: space-between;
    gap: var(--app-space-sm);
    padding-inline: var(--app-space-5xl);
    border-block-end: var(--app-hairline-height) solid var(--app-border);
}

.scan-thumbnail-rail-heading {
    min-width: 0;
    flex: 0 1 auto;
    align-items: baseline;
    gap: var(--app-space-sm);
}

.scan-thumbnail-rail-title {
    min-width: 0;
    color: var(--app-text-toned);
    font-size: var(--app-text-size-kicker);
    font-weight: var(--app-font-weight-medium);
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
}

/* The Needs review label gives way first, so the header never spills into
   the preview. */
.scan-thumbnail-rail-actions {
    min-width: 0;
    flex: 0 1 auto;
    justify-content: flex-end;
    gap: var(--app-space-sm);
}

.scan-thumbnail-rail-count {
    flex: none;
    color: var(--app-text-muted);
    font-size: var(--app-text-size-kicker);
    font-variant-numeric: tabular-nums;
}

.scan-thumbnail-needs-review {
    min-width: 0;
    flex: 0 1 auto;
    color: var(--app-toolbar-control-inactive-fg);
}

.scan-thumbnail-redetect {
    flex: none;
    color: var(--app-toolbar-control-inactive-fg);
}

.scan-thumbnail-needs-review:hover:not(:disabled, [aria-pressed='true']),
.scan-thumbnail-redetect:hover:not(:disabled) {
    background: var(--app-sidebar-control-hover-bg);
    color: var(--app-text);
}

/* Flat pressed state matching other neutral toggles without a floating border. */
.scan-thumbnail-needs-review[aria-pressed='true'] {
    background: var(--app-choice-selected-bg);
    color: var(--app-text-highlighted);
}

.scan-thumbnail-needs-review:focus-visible,
.scan-thumbnail-redetect:focus-visible {
    outline: none;
    box-shadow: inset 0 0 0 var(--app-hairline-height) var(--app-toolbar-focus-ring);

    @media (forced-colors: active) {
        outline: 2px solid Highlight;
        outline-offset: -2px;
    }
}

.scan-thumbnail-needs-review:disabled,
.scan-thumbnail-redetect:disabled {
    color: var(--app-text-dimmed);
}

.scan-thumbnail-needs-review-text {
    min-width: 0;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
}

/* stylelint-disable-next-line media-feature-range-notation -- Support Safari versions without media range syntax. */
@media (max-width: 640px), (pointer: coarse) and (max-height: 500px) {
    html[data-shell-runtime='browser'] .scan-thumbnail-needs-review-text {
        overflow: visible;
        white-space: normal;
        overflow-wrap: anywhere;
    }
}

.scan-thumbnail-needs-review-count {
    flex: none;
    font-variant-numeric: tabular-nums;
}

/* The rail is narrow, so its cards keep less chrome than the viewer's page
   sidebar: the page keeps most of the card, and a landscape spread still gets
   a landscape card. */
.scan-thumbnail-list {
    --app-sidebar-row-padding-block: var(--app-space-sm);
    --app-thumbnail-row-gap: var(--app-space-3xs);
    --scan-thumbnail-label-line-height: calc(var(--app-text-size-kicker) * var(--app-line-height-snug));

    min-height: 0;
    flex: 1;
}

.scan-thumbnail-source-state {
    display: grid;
    min-height: 0;
    flex: 1;
    place-content: center;
    justify-items: center;
    gap: var(--app-space-3xl);
    padding: var(--app-space-12xl);
    color: var(--app-text-muted);
    font-size: var(--app-text-size-body-sm);
    text-align: center;
}

.scan-thumbnail-source-state.is-error {
    color: var(--app-error);
}

.scan-thumbnail-overlay {
    position: absolute;
    z-index: var(--app-z-local-raised);
    inset: var(--app-sidebar-row-padding-block);
    pointer-events: none;
}

.scan-thumbnail-overlay.is-excluded::after {
    position: absolute;
    inset: 0;
    border-radius: var(--app-thumbnail-row-radius);
    background: color-mix(in oklab, var(--app-bg) 58%, transparent);
    content: '';
}

/* The include switch sits in one place on every page. It stays quiet until the
   page is hovered, focused or selected, and stays visible on an excluded page
   so the page says how to bring it back. */
.scan-thumbnail-actions {
    position: relative;
    z-index: var(--app-z-local-raised);
    justify-content: flex-end;
    padding: var(--app-space-sm);
}

.scan-thumbnail-exclude-toggle {
    position: relative;
    flex: none;
    opacity: var(--document-thumbnail-action-opacity, 0);
    pointer-events: auto;
    transition: opacity var(--app-transition-fast);
}

.scan-thumbnail-exclude-toggle[aria-checked='false'],
.scan-thumbnail-exclude-toggle:focus-visible {
    opacity: var(--document-thumbnail-action-active-opacity, 1);
}

.scan-thumbnail-markers {
    display: inline-flex;
    align-items: center;
    gap: var(--app-space-sm);
}

.scan-thumbnail-customized {
    width: var(--app-space-3xl);
    height: var(--app-space-3xl);
    flex: none;
    border-radius: var(--app-radius-full);
    background: var(--app-primary);
}

.scan-thumbnail-attention {
    display: inline-flex;
    border: 0;
    border-radius: var(--app-radius-sm);
    background: transparent;
    padding: 0;
    color: var(--app-warning);
    cursor: pointer;
}

.scan-thumbnail-attention:focus-visible {
    outline: var(--app-hairline-height) solid var(--app-primary);
    outline-offset: var(--app-space-3xs);

    @media (forced-colors: active) {
        outline: 2px solid Highlight;
        outline-offset: var(--app-space-3xs);
    }
}

/* Every row carries the same two label lines, so a page never changes height
   when it is selected, excluded, or finishes detection. */
.scan-thumbnail-label-band {
    display: grid;
    width: 100%;
    line-height: var(--scan-thumbnail-label-line-height);
}

.scan-thumbnail-label-row {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: var(--app-space-sm);
}

.scan-thumbnail-page-number {
    font-weight: var(--app-font-weight-heading);
    font-variant-numeric: tabular-nums;
}

.scan-thumbnail-page-number.is-excluded {
    color: var(--app-text-dimmed);
    text-decoration: line-through;
}

.scan-thumbnail-active {
    flex: none;
    color: var(--app-primary);
}

@media (prefers-reduced-motion: no-preference) {
    .is-spinning {
        animation: scan-thumbnail-spin 1s linear infinite;
    }
}

@keyframes scan-thumbnail-spin {
    to {
        transform: rotate(1turn);
    }
}

@media (prefers-reduced-motion: reduce) {
    .scan-thumbnail-active.is-spinning,
    .scan-thumbnail-source-state .is-spinning {
        animation: none;
    }
}

.scan-thumbnail-processed {
    flex: none;
    color: var(--app-success);
}

.scan-thumbnail-status {
    display: block;
    min-height: var(--scan-thumbnail-label-line-height);
    color: var(--app-text-muted);
    font-size: var(--app-text-size-kicker);
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
}

.scan-thumbnail-status.is-excluded {
    color: var(--app-text-dimmed);
}

@media (forced-colors: active) {
    .scan-thumbnail-needs-review[aria-pressed='true'] {
        outline: 1px solid Highlight;
        outline-offset: -1px;
    }
}

@container (width <= 15rem) {
    .scan-thumbnail-rail-header.has-needs-review .scan-thumbnail-rail-title {
        display: none;
    }
}

@container (width <= 10rem) {
    .scan-thumbnail-rail-header {
        gap: var(--app-space-xs);
        padding-inline: var(--app-space-lg);
    }

    .scan-thumbnail-rail-title {
        display: none;
    }

    .scan-thumbnail-actions {
        padding: var(--app-space-xs);
    }

    .scan-thumbnail-source-state {
        padding: var(--app-space-lg);
    }
}

/* stylelint-disable-next-line media-feature-range-notation -- Support Safari versions without media range syntax. */
@media (max-width: 640px), (pointer: coarse) and (max-height: 500px) {
    html[data-shell-runtime='browser'] .scan-thumbnail-rail-header :deep(button),
    html[data-shell-runtime='browser'] .scan-thumbnail-rail :deep(.scan-thumbnail-exclude-toggle) {
        min-inline-size: var(--app-compact-touch-target);
        min-block-size: var(--app-compact-touch-target);
        height: auto;
        white-space: normal;
        line-height: var(--app-line-height-text);
    }

    html[data-shell-runtime='browser'] .scan-thumbnail-rail-header {
        height: auto;
        flex: 0 0 auto;
        flex-wrap: wrap;
    }

    html[data-shell-runtime='browser'] .scan-thumbnail-attention {
        position: absolute;
        inset-block-start: calc(var(--app-sidebar-row-padding-block) + var(--app-space-sm));
        inset-inline-start: calc(var(--app-sidebar-row-padding-block) + var(--app-space-sm));
        z-index: var(--app-z-local-raised);
        display: inline-grid;
        min-inline-size: var(--app-compact-touch-target);
        min-block-size: var(--app-compact-touch-target);
        place-items: center;
        background: var(--app-bg);
        color: var(--app-text);
    }
}
</style>
