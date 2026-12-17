<template>
    <!-- The summary keeps one line on every page, findings or not, so a
         finding that arrives after the page opens never pushes the controls
         below it down. The answers open on a click, or when the review jump
         focuses the findings. -->
    <div
        v-if="part === 'hints'"
        ref="findingsRoot"
        class="scan-cleanup-page-findings"
        tabindex="-1"
        :data-page-findings="pageNumber"
        @focus="expandFromFocus"
    >
        <template v-if="attentionHints.length > 0">
            <button
                type="button"
                class="scan-cleanup-page-findings-summary"
                :aria-expanded="expanded"
                :aria-describedby="summaryDescription ? summaryDescriptionId : undefined"
                data-page-findings-summary
                @click="expanded = !expanded"
            >
                <AppIcon
                    name="i-ph-warning"
                    class="scan-cleanup-page-findings-summary-icon"
                    aria-hidden="true"
                />
                <AppTooltip
                    :text="summaryTopic"
                    usefulness="overflow"
                >
                    <span class="scan-cleanup-page-findings-summary-text">{{ summaryTopic }}</span>
                </AppTooltip>
                <span
                    v-if="attentionHints.length > 1"
                    class="scan-cleanup-page-findings-summary-count"
                    >+{{ attentionHints.length - 1 }}</span
                >
                <AppIcon
                    name="i-ph-caret-right"
                    class="scan-cleanup-page-findings-caret"
                    aria-hidden="true"
                />
            </button>
            <span
                v-if="summaryDescription"
                :id="summaryDescriptionId"
                class="app-visually-hidden"
                >{{ summaryDescription }}</span
            >
        </template>
        <span
            v-else
            class="scan-cleanup-page-findings-summary is-empty"
            aria-hidden="true"
        />
        <template v-if="expanded && attentionHints.length > 0">
            <div
                v-for="hint in attentionHints"
                :key="hint.finding"
                class="scan-cleanup-page-findings-notice"
                :data-page-finding="hint.finding"
            >
                <AppIcon
                    name="i-ph-warning"
                    aria-hidden="true"
                />
                <div class="scan-cleanup-page-findings-body">
                    <span>{{ hint.text }}</span>
                    <div class="scan-cleanup-page-findings-actions">
                        <AppButton
                            v-for="action in findingActions[hint.finding]"
                            :key="action.key"
                            type="button"
                            color="neutral"
                            variant="outline"
                            size="xs"
                            :label="action.label"
                            :data-page-finding-action="action.key"
                            @click="answer(action.run)"
                        />
                    </div>
                </div>
            </div>
        </template>
    </div>
    <details
        v-else-if="part === 'details' && diagnosticGroups.length > 0"
        class="scan-cleanup-page-findings-technical"
        :data-page-technical-details="pageNumber"
    >
        <summary>
            <span>{{ t('scanCleanup.pages.technicalDetails') }}</span>
            <AppIcon
                name="i-ph-caret-right"
                class="scan-cleanup-page-findings-caret"
                aria-hidden="true"
            />
        </summary>
        <dl>
            <div
                v-for="group in diagnosticGroups"
                :key="group.title"
                class="scan-cleanup-page-findings-group"
            >
                <h4>{{ group.title }}</h4>
                <div
                    v-for="note in group.notes"
                    :key="note"
                    class="scan-cleanup-page-findings-note app-inspector-note"
                    >{{ note }}</div
                >
                <div
                    v-for="(row, rowIndex) in group.rows"
                    :key="`${group.title}-${rowIndex}`"
                    class="scan-cleanup-page-findings-row"
                >
                    <dt>{{ row.label }}</dt>
                    <dd>{{ row.value }}</dd>
                </div>
            </div>
        </dl>
    </details>
</template>

<script setup lang="ts">
import type { TTranslationKey } from '@i18n-app';
import type {
    IScanCleanupKeepHalfSuggestion,
    TScanCleanupOutputHalf,
    TScanCleanupPageLayoutOverride,
    TScanCleanupPageRotation,
} from '@contracts/scan-cleanup/electronApiScanCleanup';
import {
    scanCleanupFindingClassification,
    scanCleanupLayoutFindingAnswers,
    scanCleanupPageAttentionHints,
    scanCleanupPageDiagnosticGroups,
    type IScanCleanupPageFacts,
    type TScanCleanupPageFinding,
} from '@app/modules/scan-cleanup/runtime/describeScanCleanupPage';

// The rail shows a page's findings in two places: the hints that need the
// user's attention at the top of the Pages tab, its technical details at the
// foot. `part` picks which one this instance renders.
const { facts, pageNumber, part } = defineProps<{
    facts: IScanCleanupPageFacts;
    pageNumber: number;
    part: 'hints' | 'details';
}>();
const emit = defineEmits<{
    layout: [value: TScanCleanupPageLayoutOverride];
    rotate: [degrees: TScanCleanupPageRotation];
    'check-crop': [half: TScanCleanupOutputHalf];
    'keep-size': [];
    'keep-half': [suggestion: IScanCleanupKeepHalfSuggestion];
}>();
const { t } = useTypedI18n();
const findingsRoot = useTemplateRef<HTMLElement>('findingsRoot');
const summaryDescriptionId = useId();

interface IFindingAction {
    key: string;
    label: string;
    run: () => void;
}

const FINDING_SUMMARY_KEYS = {
    'cohort-conflict': 'scanCleanup.pages.findingSummary.checkLayout',
    'layout-fallback': 'scanCleanup.pages.findingSummary.checkLayout',
    'low-confidence-layout': 'scanCleanup.pages.findingSummary.checkLayout',
    'layout-size': 'scanCleanup.pages.findingSummary.checkLayout',
    'matched-size': 'scanCleanup.pages.findingSummary.checkCrop',
    'sideways-text': 'scanCleanup.pages.findingSummary.checkRotation',
} as const satisfies Record<TScanCleanupPageFinding, TTranslationKey>;

const MATCHED_SIZE_SUMMARY_KEYS = {
    'fitted-to-canvas': 'scanCleanup.pages.findingSummary.pageReduced',
    'oversized-peer': 'scanCleanup.pages.findingSummary.checkCrop',
    'sets-size': 'scanCleanup.pages.findingSummary.checkCrop',
} as const satisfies Record<NonNullable<IScanCleanupPageFacts['sizeReview']>['role'], TTranslationKey>;

const LAYOUT_ANSWER_KEYS = {
    'keep-left': 'scanCleanup.pages.override.keepLeft',
    'keep-right': 'scanCleanup.pages.override.keepRight',
} as const;

// A layout answer names what it does to this page: an automatic spread is
// kept as a spread or made one page, an automatic single page is kept on
// purpose or split.
function layoutActions(): IFindingAction[] {
    const classification = scanCleanupFindingClassification(facts);
    const automaticSpread = classification === 'two-page-spread';
    const automaticSingle = classification === 'single-uncut-page' || classification === 'page-with-offcut';
    return scanCleanupLayoutFindingAnswers(facts).map((answer) => ({
        key: answer,
        label:
            answer === 'spread'
                ? t(automaticSpread ? 'scanCleanup.pages.keepAsSpread' : 'scanCleanup.pages.override.spread')
                : answer === 'single'
                  ? t(automaticSingle ? 'scanCleanup.pages.keepAsSingle' : 'scanCleanup.pages.override.single')
                  : t(LAYOUT_ANSWER_KEYS[answer]),
        run: () => {
            // A kept half is offered only with the cut it was verified at,
            // and keeps it there rather than at the middle of the sheet.
            const suggestion = facts.suggestedKeepHalf;
            if ((answer === 'keep-left' || answer === 'keep-right') && suggestion !== undefined) {
                emit('keep-half', suggestion);
                return;
            }
            emit('layout', answer);
        },
    }));
}

// Each finding carries the answers that settle it, so the page is fixed where
// the question is asked; an answer clears the finding it came from.
const findingActions = computed<Record<TScanCleanupPageFinding, IFindingAction[]>>(() => {
    const layout = layoutActions();
    const half = facts.sizeReview?.half === 'whole' ? 'full' : (facts.sizeReview?.half ?? 'full');
    return {
        'cohort-conflict': layout,
        'layout-fallback': layout,
        'low-confidence-layout': layout,
        'layout-size': layout,
        'matched-size': [
            {
                key: 'check-crop',
                label: t('scanCleanup.pages.checkCrop'),
                run: () => emit('check-crop', half),
            },
            {
                key: 'keep-size',
                label: t('scanCleanup.pages.keepThisSize'),
                run: () => emit('keep-size'),
            },
        ],
        'sideways-text': [
            {
                key: 'rotate-left',
                label: t('scanCleanup.pages.rotateLeft'),
                run: () => emit('rotate', 270),
            },
            {
                key: 'rotate-right',
                label: t('scanCleanup.pages.rotateRight'),
                run: () => emit('rotate', 90),
            },
        ],
    };
});
const attentionHints = computed(() => (part === 'hints' ? scanCleanupPageAttentionHints(t, facts) : []));
const summaryTopic = computed(() => {
    const lead = attentionHints.value[0];
    if (lead === undefined) {
        return '';
    }
    if (lead.finding === 'matched-size' && facts.sizeReview !== undefined) {
        return t(MATCHED_SIZE_SUMMARY_KEYS[facts.sizeReview.role]);
    }
    return t(FINDING_SUMMARY_KEYS[lead.finding]);
});
const summaryDescription = computed(() =>
    attentionHints.value
        .map((hint) => hint.text)
        .filter(Boolean)
        .join(' '),
);
// Each page opens with its findings summarized; the answers are one click away.
const expanded = ref(false);
watch(
    () => pageNumber,
    () => {
        expanded.value = false;
    },
);
watch(
    () => attentionHints.value.length === 0,
    (none) => {
        if (none) {
            expanded.value = false;
        }
    },
);

// The review jump focuses the findings to show their answers.
function expandFromFocus(event: FocusEvent) {
    if (event.target === event.currentTarget && attentionHints.value.length > 0) {
        expanded.value = true;
    }
}
const diagnosticGroups = computed(() => (part === 'details' ? scanCleanupPageDiagnosticGroups(t, facts) : []));

// An answer usually removes the button that gave it. Focus then lands on the
// page's layout control, the next thing to check, or on what remains of the
// findings, never on the document body. An answer that moves focus on
// purpose, such as Check crop, keeps it where it went.
async function answer(run: () => void) {
    const panel = findingsRoot.value?.closest<HTMLElement>('[data-settings-tab-panel]') ?? null;
    run();
    await nextTick();
    const focused = document.activeElement;
    if (focused instanceof HTMLElement && focused !== document.body && focused.isConnected) {
        return;
    }
    const target =
        panel?.querySelector<HTMLElement>('[data-page-layout-control]') ??
        findingsRoot.value ??
        panel?.querySelector<HTMLElement>('[data-settings-tab="pages"]');
    target?.focus({ preventScroll: false });
}
</script>

<style scoped>
.scan-cleanup-page-findings {
    display: grid;
    gap: var(--app-space-3xl);
    padding-block-start: var(--app-space-9xl);
    font-size: var(--app-text-size-body-sm);
}

/* One line, whatever the findings say: the full sentences open below without
   stacking bordered cards inside the inspector rail. */
.scan-cleanup-page-findings-summary {
    display: flex;
    min-width: 0;
    height: var(--app-control-height-sm);
    align-items: center;
    gap: var(--app-space-sm);
    border: 0;
    border-inline-start: var(--app-drop-indicator-height) solid color-mix(in oklab, var(--app-warning) 70%, transparent);
    border-radius: var(--app-radius-xs);
    background: color-mix(in oklab, var(--app-warning) 8%, transparent);
    padding-inline: var(--app-space-3xl);
    color: var(--app-text);
    cursor: pointer;
    font: inherit;
    text-align: start;
    transition: background-color var(--app-transition-fast);
}

.scan-cleanup-page-findings-summary:hover:not(.is-empty) {
    background: color-mix(in oklab, var(--app-warning) 14%, transparent);
}

.scan-cleanup-page-findings-summary.is-empty {
    border-inline-start-color: transparent;
    background: transparent;
    cursor: default;
}

.scan-cleanup-page-findings-summary:focus-visible {
    outline: var(--app-hairline-height) solid var(--app-primary);
    outline-offset: var(--app-space-xs);

    @media (forced-colors: active) {
        outline: 2px solid Highlight;
        outline-offset: var(--app-space-xs);
    }
}

.scan-cleanup-page-findings-summary-icon {
    flex: none;
    color: var(--app-warning);
}

.scan-cleanup-page-findings-summary-text {
    min-width: 0;
    flex: 1 1 auto;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
}

.scan-cleanup-page-findings-summary-count {
    flex: none;
    color: var(--app-text-muted);
    font-variant-numeric: tabular-nums;
}

.scan-cleanup-page-findings-summary[aria-expanded='true'] .scan-cleanup-page-findings-caret {
    transform: rotate(90deg);
}

/* The review jump focuses the findings themselves, so they show where it landed. */
.scan-cleanup-page-findings:focus-visible {
    border-radius: var(--app-radius-md);
    outline: var(--app-hairline-height) solid var(--app-primary);
    outline-offset: var(--app-space-xs);

    @media (forced-colors: active) {
        outline: 2px solid Highlight;
        outline-offset: var(--app-space-xs);
    }
}

/* Flat quiet warning rows separated by hairlines, no nested box frames. */
.scan-cleanup-page-findings-notice {
    display: flex;
    align-items: start;
    gap: var(--app-space-3xl);
    border-inline-start: var(--app-drop-indicator-height) solid color-mix(in oklab, var(--app-warning) 55%, transparent);
    padding-block: var(--app-space-sm);
    padding-inline: var(--app-space-5xl) 0;
    margin: 0;
    color: var(--app-text);
    line-height: var(--app-line-height-body);
}

.scan-cleanup-page-findings-notice + .scan-cleanup-page-findings-notice {
    border-block-start: var(--app-hairline-height) solid var(--app-sidebar-border);
    padding-block-start: var(--app-space-3xl);
}

.scan-cleanup-page-findings-notice > :first-child {
    flex: none;
    margin-block-start: var(--app-space-2xs);
    color: var(--app-warning);
}

.scan-cleanup-page-findings-body {
    display: grid;
    min-width: 0;
    gap: var(--app-space-3xl);
}

.scan-cleanup-page-findings-actions {
    display: flex;
    flex-wrap: wrap;
    gap: var(--app-space-sm);
}

.scan-cleanup-page-findings-technical {
    font-size: var(--app-text-size-body-sm);
}

/* Disclosure row matching the inspector's sentence-case section rhythm. */
.scan-cleanup-page-findings-technical > summary {
    display: flex;
    min-height: var(--app-control-height-sm);
    align-items: center;
    justify-content: space-between;
    gap: var(--app-space-3xl);
    border-radius: var(--app-radius-md);
    color: var(--app-text-toned);
    cursor: pointer;
    font-size: var(--app-text-size-body-sm);
    font-weight: var(--app-font-weight-semibold);
    list-style: none;
}

.scan-cleanup-page-findings-technical > summary::-webkit-details-marker {
    display: none;
}

.scan-cleanup-page-findings-technical > summary:hover {
    color: var(--app-text);
}

.scan-cleanup-page-findings-technical > summary:focus-visible {
    outline: var(--app-hairline-height) solid var(--app-primary);
    outline-offset: var(--app-space-xs);

    @media (forced-colors: active) {
        outline: 2px solid Highlight;
        outline-offset: var(--app-space-xs);
    }
}

.scan-cleanup-page-findings-caret {
    width: var(--app-icon-size-xs);
    height: var(--app-icon-size-xs);
    flex: none;
    color: var(--app-text-dimmed);
    transition: transform var(--app-transition-standard);
}

.scan-cleanup-page-findings-technical[open] .scan-cleanup-page-findings-caret {
    transform: rotate(90deg);
}

.scan-cleanup-page-findings-technical dl {
    display: grid;
    gap: var(--app-space-9xl);
    padding-block-start: var(--app-space-sm);
    margin: 0;
}

.scan-cleanup-page-findings-group {
    display: grid;
    gap: var(--app-space-sm);
}

.scan-cleanup-page-findings-group h4 {
    margin: 0;
    color: var(--app-text-toned);
    font-size: var(--app-text-size-caption);
    font-weight: var(--app-font-weight-semibold);
}

.scan-cleanup-page-findings-row {
    display: flex;
    justify-content: space-between;
    gap: var(--app-space-3xl);
    font-size: var(--app-text-size-kicker);
    line-height: var(--app-line-height-body);
}

.scan-cleanup-page-findings-row dt {
    color: var(--app-text-muted);
}

.scan-cleanup-page-findings-row dd {
    max-width: 68%;
    margin: 0;
    color: var(--app-text);
    font-variant-numeric: tabular-nums;
    text-align: end;
    overflow-wrap: anywhere;
}

@media (prefers-reduced-motion: reduce) {
    .scan-cleanup-page-findings-summary,
    .scan-cleanup-page-findings-caret {
        transition: none;
    }
}
</style>
