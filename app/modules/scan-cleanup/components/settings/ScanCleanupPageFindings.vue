<template>
    <div
        v-if="part === 'hints' && attentionHints.length > 0"
        class="scan-cleanup-page-findings"
        :data-page-findings="pageNumber"
    >
        <div
            v-for="hint in attentionHints"
            :key="hint.finding"
            class="scan-cleanup-page-findings-notice"
            :data-page-finding="hint.finding"
        >
            <UIcon
                name="i-ph-warning"
                aria-hidden="true"
            />
            <div class="scan-cleanup-page-findings-body">
                <span>{{ hint.text }}</span>
                <div class="scan-cleanup-page-findings-actions">
                    <UButton
                        v-for="action in findingActions[hint.finding]"
                        :key="action.key"
                        type="button"
                        color="neutral"
                        variant="outline"
                        size="xs"
                        :label="action.label"
                        :data-page-finding-action="action.key"
                        @click="action.run()"
                    />
                </div>
            </div>
        </div>
    </div>
    <details
        v-else-if="part === 'details' && diagnosticGroups.length > 0"
        class="scan-cleanup-page-findings-technical"
        :data-page-technical-details="pageNumber"
    >
        <summary>
            <span>{{ t('scanCleanup.pages.technicalDetails') }}</span>
            <UIcon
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
                    class="scan-cleanup-page-findings-note"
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
import type {TScanCleanupPageLayoutOverride, TScanCleanupPageRotation} from '@contracts/scan-cleanup/electronApiScanCleanup';
import {
    scanCleanupPageAttentionHints,
    scanCleanupPageDiagnosticGroups,
    type IScanCleanupPageFacts,
    type TScanCleanupPageFinding,
} from '@app/modules/scan-cleanup/runtime/describeScanCleanupPage';

// The rail shows a page's findings in two places: the hints that need the
// user's attention at the top of the Pages tab, its technical details at the
// foot. `part` picks which one this instance renders.
const {facts, pageNumber, part} = defineProps<{
    facts: IScanCleanupPageFacts;
    pageNumber: number;
    part: 'hints' | 'details';
}>();
const emit = defineEmits<{
    layout: [value: TScanCleanupPageLayoutOverride];
    rotate: [degrees: TScanCleanupPageRotation];
}>();
const {t} = useTypedI18n();
// Each finding carries the answers that settle it, so the page is fixed where
// the question is asked; an answer clears the finding it came from.
const findingActions = computed<Record<TScanCleanupPageFinding, Array<{key: string; label: string; run: () => void}>>>(() => ({
    'low-confidence-layout': [
        {
            key: 'single',
            label: t('scanCleanup.pages.classification.single'),
            run: () => emit('layout', 'single'),
        },
        {
            key: 'spread',
            label: t('scanCleanup.pages.classification.spread'),
            run: () => emit('layout', 'spread'),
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
}));
const attentionHints = computed(() => (part === 'hints' ? scanCleanupPageAttentionHints(t, facts) : []));
const diagnosticGroups = computed(() => (part === 'details' ? scanCleanupPageDiagnosticGroups(t, facts) : []));
</script>

<style scoped>
.scan-cleanup-page-findings {
    display: grid;
    gap: var(--app-space-3xl);
    padding-block-start: var(--app-space-12xl);
    font-size: var(--app-text-size-body-sm);
}

/* A finding is a quiet warning card: its sentence, then the answers that
   settle it. */
.scan-cleanup-page-findings-notice {
    display: flex;
    align-items: start;
    gap: var(--app-space-3xl);
    border: var(--app-hairline-height) solid color-mix(in oklab, var(--ui-warning) 30%, var(--ui-border));
    border-radius: var(--app-radius-lg);
    background: color-mix(in oklab, var(--ui-warning) 10%, var(--ui-bg));
    padding: var(--app-space-3xl) var(--app-space-5xl);
    margin: 0;
    color: var(--ui-text);
    line-height: var(--app-line-height-body);
}

.scan-cleanup-page-findings-notice > :first-child {
    flex: none;
    margin-block-start: var(--app-space-2xs);
    color: var(--ui-warning);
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

/* The same disclosure row as Advanced: a caps title and a turning chevron. */
.scan-cleanup-page-findings-technical > summary {
    display: flex;
    min-height: var(--app-control-height-sm);
    align-items: center;
    justify-content: space-between;
    gap: var(--app-space-3xl);
    border-radius: var(--app-radius-md);
    color: var(--ui-text-toned);
    cursor: pointer;
    font-size: var(--app-text-size-caption);
    font-weight: var(--app-font-weight-semibold);
    letter-spacing: var(--app-letter-spacing-caps);
    list-style: none;
    text-transform: uppercase;
}

.scan-cleanup-page-findings-technical > summary::-webkit-details-marker {
    display: none;
}

.scan-cleanup-page-findings-technical > summary:hover {
    color: var(--ui-text);
}

.scan-cleanup-page-findings-technical > summary:focus-visible {
    outline: var(--app-hairline-height) solid var(--ui-primary);
    outline-offset: var(--app-space-xs);
}

.scan-cleanup-page-findings-caret {
    width: var(--app-icon-size-xs);
    height: var(--app-icon-size-xs);
    flex: none;
    color: var(--ui-text-dimmed);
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
    color: var(--ui-text-dimmed);
    font-size: var(--app-text-size-caption);
    font-weight: var(--app-font-weight-semibold);
    letter-spacing: var(--app-letter-spacing-caps);
    text-transform: uppercase;
}

.scan-cleanup-page-findings-row {
    display: flex;
    justify-content: space-between;
    gap: var(--app-space-3xl);
    font-size: var(--app-text-size-kicker);
    line-height: var(--app-line-height-body);
}

.scan-cleanup-page-findings-row dt,
.scan-cleanup-page-findings-note {
    color: var(--ui-text-muted);
}

.scan-cleanup-page-findings-row dd {
    max-width: 68%;
    margin: 0;
    color: var(--ui-text);
    font-variant-numeric: tabular-nums;
    text-align: end;
    overflow-wrap: anywhere;
}

.scan-cleanup-page-findings-note {
    font-size: var(--app-text-size-kicker);
}

@media (prefers-reduced-motion: reduce) {
    .scan-cleanup-page-findings-caret {
        transition: none;
    }
}
</style>
