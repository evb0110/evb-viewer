<template>
    <div
        class="scan-cleanup-activity"
        :class="{ [SCAN_CLEANUP_RUN_METER_CLASS]: activity.run, 'is-compact': compact }"
        :data-phase="activity.phase"
        :data-step="activity.step"
    >
        <span
            class="app-visually-hidden"
            role="status"
            aria-live="polite"
            >{{ announcedSentence }}</span
        >
        <AppTooltip
            :text="statusSentence"
            usefulness="overflow"
            :disabled="detailsOpen"
        >
            <component
                :is="compact ? modalComponent : popoverComponent"
                v-model:open="detailsOpen"
                v-bind="
                    compact
                        ? { fullscreen: true, transition: false, title: t('scanCleanup.activity.title') }
                        : { portal: 'body', content: { side: 'bottom', align: 'center', sideOffset: 6 } }
                "
            >
                <button
                    type="button"
                    class="scan-cleanup-activity-trigger"
                    :aria-label="t('scanCleanup.activity.showDetails', { status: statusSentence })"
                >
                    <span
                        class="scan-cleanup-activity-line"
                        :class="{ 'is-beside-notice': notice }"
                    >
                        <span
                            class="scan-cleanup-activity-detail"
                            :class="{ 'is-notice': notice }"
                            >{{ notice || detailText }}</span
                        >
                        <!-- The dot travels with what it introduces, so a part that
                         wraps out of the line leaves nothing behind. -->
                        <span
                            v-if="countText && !(compact && notice)"
                            class="scan-cleanup-activity-counter"
                        >
                            <span
                                class="scan-cleanup-activity-dot"
                                aria-hidden="true"
                                >·</span
                            >
                            <!-- The label carries the current count alone; the text also
                             holds the reserved widest count. -->
                            <ScanCleanupStableWidthText
                                class="scan-cleanup-activity-count"
                                :class="{ [SCAN_CLEANUP_TOOLBAR_COUNT_CLASS]: !activity.run }"
                                align="start"
                                :aria-label="countText"
                                :text="visibleCountText"
                                :widest="countWidestText"
                            />
                        </span>
                        <span
                            v-if="activity.queuedRun && !notice"
                            class="scan-cleanup-activity-queued"
                        >
                            <span
                                class="scan-cleanup-activity-dot"
                                aria-hidden="true"
                                >·</span
                            >
                            <span>{{ t('scanCleanup.activity.cleanupQueued') }}</span>
                        </span>
                        <ScanCleanupStableWidthText
                            class="scan-cleanup-activity-time"
                            align="end"
                            :text="timeText"
                            :widest="timeWidestText"
                        />
                    </span>
                    <AppIcon
                        name="i-ph-caret-down"
                        class="scan-cleanup-activity-caret"
                        :class="{ 'is-open': detailsOpen }"
                        aria-hidden="true"
                    />
                </button>
                <template #[detailsSlot]>
                    <section
                        class="scan-cleanup-activity-details"
                        :class="{ 'is-compact': compact }"
                        :aria-label="t('scanCleanup.activity.title')"
                        :tabindex="compact ? 0 : undefined"
                    >
                        <header class="scan-cleanup-activity-details-header">
                            <strong>{{ t('scanCleanup.activity.title') }}</strong>
                            <span v-if="totalElapsedText">{{ totalElapsedText }}</span>
                        </header>
                        <p
                            v-if="activity.queuedRun"
                            class="scan-cleanup-activity-queued-hint"
                        >
                            {{ t('scanCleanup.activity.cleanupQueuedHint') }}
                        </p>
                        <p
                            v-if="compact && activity.etaSeconds !== undefined"
                            class="scan-cleanup-activity-eta"
                        >
                            {{ formatScanCleanupEta(activity.etaSeconds, t) }}
                        </p>
                        <p
                            v-if="activity.run && !activity.queuedRun && isInstalledAndroidApp()"
                            class="app-inspector-note"
                        >
                            {{ t('androidShell.foregroundJobHint') }}
                        </p>
                        <ol class="scan-cleanup-activity-steps">
                            <li
                                v-for="step in steps"
                                :key="step.id"
                                class="scan-cleanup-activity-step"
                                :data-step="step.id"
                                :data-state="step.state"
                                :aria-current="step.id === activity.step ? 'step' : undefined"
                            >
                                <AppIcon
                                    :name="STEP_ICONS[step.state]"
                                    class="scan-cleanup-activity-step-icon"
                                    :class="{ 'is-spinning': step.state === 'active' }"
                                    :aria-label="t(`scanCleanup.activity.stepState.${step.state}`)"
                                />
                                <span class="scan-cleanup-activity-step-label">{{ t(`scanCleanup.activity.step.${step.id}`) }}</span>
                                <span
                                    v-if="!compact || step.countText"
                                    class="scan-cleanup-activity-step-count"
                                    >{{ step.countText }}</span
                                >
                                <span
                                    v-if="!compact || step.timeText"
                                    class="scan-cleanup-activity-step-time"
                                    >{{ step.timeText }}</span
                                >
                                <span class="scan-cleanup-activity-step-hint">{{ t(`scanCleanup.activity.stepHint.${step.id}`) }}</span>
                            </li>
                        </ol>
                    </section>
                </template>
            </component>
        </AppTooltip>
        <span
            class="scan-cleanup-activity-track"
            role="progressbar"
            :aria-label="detailText"
            aria-valuemin="0"
            aria-valuemax="100"
            :aria-valuenow="activity.fraction === null ? undefined : Math.round(activity.fraction * 100)"
            :aria-valuetext="announcedSentence"
        >
            <span
                class="scan-cleanup-activity-fill"
                :class="{ 'is-indeterminate': activity.fraction === null }"
                :style="activity.fraction === null ? undefined : { transform: fillTransform }"
            />
        </span>
    </div>
</template>

<script setup lang="ts">
import { useIntervalFn, useNow } from '@vueuse/core';
import { resolveComponent } from 'vue';
import { useBackDismissal } from '@app/composables/androidBackStack';
import { isInstalledAndroidApp } from '@app/utils/platform';
import ScanCleanupStableWidthText from '@app/modules/scan-cleanup/components/ScanCleanupStableWidthText.vue';
import type { IScanCleanupActivityTimeline } from '@app/modules/scan-cleanup/composables/useScanCleanupActivityTimeline';
import {
    formatScanCleanupActivityCount,
    formatScanCleanupActivityStatus,
    formatScanCleanupDuration,
    formatScanCleanupEta,
    resolveScanCleanupTimeWidestText,
} from '@app/modules/scan-cleanup/runtime/formatScanCleanupProgress';
import type { IScanCleanupActivity, TScanCleanupActivityStepState } from '@app/modules/scan-cleanup/runtime/resolveScanCleanupActivity';
import { SCAN_CLEANUP_RUN_METER_CLASS, SCAN_CLEANUP_TOOLBAR_COUNT_CLASS } from '@contracts/scan-cleanup/toolbarSelectors';

const {
    activity,
    timeline = null,
    notice = '',
    compact = false,
} = defineProps<{
    activity: IScanCleanupActivity;
    compact?: boolean;
    timeline?: IScanCleanupActivityTimeline | null;
    /** Replaces the activity sentence, such as a refused cancellation. */
    notice?: string;
}>();
const { t } = useTypedI18n();
const detailsOpen = ref(false);
const modalComponent = resolveComponent('AppModal');
const popoverComponent = resolveComponent('AppPopover');
const detailsSlot = computed(() => (compact ? 'body' : 'content'));
useBackDismissal(
    () => compact && detailsOpen.value,
    () => {
        detailsOpen.value = false;
    },
);
const now = useNow({ scheduler: (callback) => useIntervalFn(callback, 1000) });

const STEP_ICONS: Record<TScanCleanupActivityStepState, string> = {
    done: 'i-ph-check-circle',
    active: 'i-ph-circle-notch',
    waiting: 'i-ph-circle',
};

const detailText = computed(() => t(`scanCleanup.activity.detail.${activity.detail}`));
const countText = computed(() => (activity.count === null ? '' : formatScanCleanupActivityCount(activity.count, t)));
const visibleCountText = computed(() =>
    compact && activity.count?.total !== undefined
        ? t('mobile.pageProgress', { current: activity.count.completed, total: activity.count.total })
        : countText.value,
);
// The count reserves the width of the most it can reach: its total, or for a
// count without one, such as pages re-checked, the job's page bound.
const countWidestText = computed(() => {
    const count = activity.count;
    if (count === null) {
        return '';
    }
    if (count.total !== undefined) {
        if (compact) {
            return t('mobile.pageProgress', { current: count.total, total: count.total });
        }
        return formatScanCleanupActivityCount(
            {
                completed: count.total,
                total: count.total,
            },
            t,
        );
    }
    return count.bound === undefined ? countText.value : formatScanCleanupActivityCount({ completed: count.bound }, t);
});
const fillTransform = computed(() => `scaleX(${String(Math.round(Math.min(1, Math.max(0, activity.fraction ?? 0)) * 1000) / 1000)})`);
function elapsedSince(startedAtMs: number | undefined, endedAtMs?: number) {
    return startedAtMs === undefined ? '' : formatScanCleanupDuration((endedAtMs ?? now.value.getTime()) - startedAtMs);
}
// How long the current step has been running, so the meter moves every second
// even between progress reports (I4), followed by the job's own estimate for
// the rest of the step once it has measured enough work.
const timeText = computed(() => {
    const elapsed = elapsedSince(timeline?.steps[activity.step]?.startedAtMs);
    if (activity.etaSeconds !== undefined) {
        const eta = formatScanCleanupEta(activity.etaSeconds, t);
        return elapsed === '' ? eta : `${elapsed} · ${eta}`;
    }
    return elapsed === '' ? '' : t('scanCleanup.activity.elapsed', { time: elapsed });
});
const timeWidestText = computed(() =>
    resolveScanCleanupTimeWidestText(t, {
        hasEta: activity.etaSeconds !== undefined,
        etaSeconds: activity.etaSeconds,
    }),
);
// What assistive tech announces: the step, its count and a queued cleanup. The
// clock is left out so a ticking time does not produce an announcement every
// second.
const announcedSentence = computed(() =>
    [notice || formatScanCleanupActivityStatus(activity, t), activity.queuedRun && !notice ? t('scanCleanup.activity.cleanupQueued') : '']
        .filter(Boolean)
        .join('. '),
);
const statusSentence = computed(() => [announcedSentence.value, timeText.value].filter(Boolean).join('. '));
const totalElapsedText = computed(() =>
    timeline === null ? '' : t('scanCleanup.activity.totalElapsed', { time: elapsedSince(timeline.startedAtMs) }),
);

const steps = computed(() =>
    activity.steps.map((step) => {
        const timing = timeline?.steps[step.id];
        return {
            ...step,
            countText: step.count === undefined ? '' : formatScanCleanupActivityCount(step.count, t),
            timeText: step.state === 'waiting' ? '' : elapsedSince(timing?.startedAtMs, timing?.endedAtMs),
        };
    }),
);
</script>

<style scoped>
.scan-cleanup-activity {
    --app-scan-toolbar-indeterminate-opacity: 0.55;
    --app-scan-activity-details-width: 26rem;
    --app-scan-activity-time-width: 3rem;
}

.scan-cleanup-activity {
    display: flex;
    width: 100%;
    min-width: 0;
    flex-direction: column;
    gap: var(--app-space-xs);
}

/* One sentence: what is happening, how far and how long. The whole line
   opens the step list. */
.scan-cleanup-activity-trigger {
    display: flex;
    min-width: 0;
    align-items: center;
    padding: 0 var(--app-space-xs);
    border: 0;
    border-radius: var(--app-toolbar-button-radius);
    margin: 0 calc(var(--app-space-xs) * -1);
    background: transparent;
    color: var(--app-text-muted);
    cursor: pointer;
    font: inherit;
    font-size: var(--app-text-size-body-sm);
    gap: var(--app-space-md);
    text-align: start;
    white-space: nowrap;
    transition:
        background-color var(--app-transition-fast),
        color var(--app-transition-fast);
}

.scan-cleanup-activity-trigger:hover {
    background: var(--app-toolbar-control-hover-bg);
}

.scan-cleanup-activity-trigger:focus-visible {
    outline: none;
    box-shadow: inset 0 0 0 var(--app-hairline-height) var(--app-toolbar-focus-ring);
}

/* A part that does not fit wraps onto a hidden second row as a whole, so the
   clock goes before the count, and nothing paints into the cancel button
   beside the meter. The step name takes what width is left. */
.scan-cleanup-activity-line {
    display: flex;
    min-width: 0;
    height: var(--app-line-height-control);
    line-height: var(--app-line-height-control);
    flex: 1;
    flex-wrap: wrap;
    align-items: center;
    overflow: hidden;
    gap: var(--app-space-md);
}

/* The floor stays under the shortest step name shown beside a count, and a
   line that cannot keep it sends the clock to the hidden row instead. */
.scan-cleanup-activity-detail {
    min-width: min(100%, 5rem);
    max-width: max-content;
    flex: 1 1 0;
    overflow: hidden;
    color: var(--app-text);
    font-weight: var(--app-font-weight-medium);
    text-overflow: ellipsis;
}

.scan-cleanup-activity-dot {
    flex: none;
    color: var(--app-text-dimmed);
}

.scan-cleanup-activity-count,
.scan-cleanup-activity-time {
    flex: none;
    font-variant-numeric: tabular-nums;
}

.scan-cleanup-activity-counter,
.scan-cleanup-activity-queued {
    display: flex;
    flex: none;
    gap: var(--app-space-md);
}

.scan-cleanup-activity-queued {
    color: var(--app-text-dimmed);
}

.scan-cleanup-activity-time {
    margin-inline-start: auto;
    padding-inline-start: var(--app-space-sm);
}

/* On a phone the step name shrinks first and the queued note goes. A
   cancellation notice says why Cancel cannot be pressed, so it stays and the
   count and clock yield to it until it clears. */
@media (width < 37.5rem) {
    .scan-cleanup-activity-queued,
    .scan-cleanup-activity-line.is-beside-notice .scan-cleanup-activity-counter,
    .scan-cleanup-activity-line.is-beside-notice .scan-cleanup-activity-time {
        display: none;
    }
}

.scan-cleanup-activity-caret {
    flex: none;
    color: var(--app-text-dimmed);
    transition: transform var(--app-transition-standard);
}

.scan-cleanup-activity-caret.is-open {
    transform: rotate(180deg);
}

/* One flat bar for the current job: it fills with the counted work, and sweeps
   while the work has no measured size. */
.scan-cleanup-activity-track {
    position: relative;
    display: block;
    overflow: hidden;
    height: var(--app-activity-progress-block-size);
    border-radius: 0;
    background: var(--app-progress-track);
}

.scan-cleanup-activity-fill {
    position: absolute;
    inset: 0;
    display: block;
    transform-origin: left center;
    background: var(--app-progress-indicator);
    transition: transform var(--app-transition-standard);
}

.scan-cleanup-activity-fill.is-indeterminate {
    inset: 0 auto 0 0;
    width: 40%;
    background: var(--app-progress-edge-sweep);
    animation: scan-cleanup-activity-indeterminate 1.5s ease-in-out infinite;
}

@keyframes scan-cleanup-activity-indeterminate {
    0% {
        transform: translateX(-100%);
    }

    100% {
        transform: translateX(350%);
    }
}

@media (prefers-reduced-motion: reduce) {
    .scan-cleanup-activity-fill {
        transition: none;
    }

    .scan-cleanup-activity-fill.is-indeterminate {
        width: 100%;
        background: var(--app-progress-indicator);
        animation: none;
        opacity: var(--app-scan-toolbar-indeterminate-opacity);
    }
}

@media (forced-colors: active) {
    .scan-cleanup-activity-track {
        background: linear-gradient(to bottom, Canvas 50%, CanvasText 50%);
        forced-color-adjust: none;
    }

    .scan-cleanup-activity-fill,
    .scan-cleanup-activity-fill.is-indeterminate {
        background: Highlight;
        forced-color-adjust: none;
    }
}

@media (forced-colors: active) and (prefers-reduced-motion: reduce) {
    .scan-cleanup-activity-fill.is-indeterminate {
        background: repeating-linear-gradient(
            90deg,
            Highlight 0 var(--app-space-3xl),
            transparent var(--app-space-3xl) calc(var(--app-space-3xl) + var(--app-space-sm))
        );
        opacity: 1;
    }
}

.scan-cleanup-activity-details {
    display: flex;
    width: var(--app-scan-activity-details-width);
    max-width: calc(100vw - var(--app-space-7xl) * 2);
    flex-direction: column;
    padding: var(--app-space-5xl) var(--app-space-7xl);
    font-size: var(--app-text-size-body-sm);
    gap: var(--app-space-5xl);
}

.scan-cleanup-activity-details:focus-visible {
    outline: none;
    box-shadow: inset 0 0 0 var(--app-hairline-height) var(--app-toolbar-focus-ring);
}

.scan-cleanup-activity-details-header {
    display: flex;
    align-items: baseline;
    justify-content: space-between;
    color: var(--app-text-highlighted);
    gap: var(--app-space-5xl);
}

.scan-cleanup-activity-details-header span {
    color: var(--app-text-muted);
    font-variant-numeric: tabular-nums;
}

.scan-cleanup-activity-queued-hint {
    margin: 0;
    color: var(--app-text-muted);
}

.scan-cleanup-activity-steps {
    display: flex;
    flex-direction: column;
    padding: 0;
    margin: 0;
    gap: var(--app-space-md);
    list-style: none;
}

.scan-cleanup-activity-step {
    display: grid;
    align-items: center;
    column-gap: var(--app-space-md);
    grid-template-columns: auto minmax(0, 1fr) auto var(--app-scan-activity-time-width);
}

.scan-cleanup-activity-step-icon {
    color: var(--app-text-dimmed);
}

.scan-cleanup-activity-step[data-state='done'] .scan-cleanup-activity-step-icon {
    color: var(--app-success);
}

.scan-cleanup-activity-step[data-state='active'] .scan-cleanup-activity-step-icon {
    color: var(--app-primary);
}

@media (prefers-reduced-motion: no-preference) {
    .is-spinning {
        animation: scan-cleanup-activity-spin 1s linear infinite;
    }
}

@keyframes scan-cleanup-activity-spin {
    to {
        transform: rotate(1turn);
    }
}

.scan-cleanup-activity-step-label {
    color: var(--app-text);
}

.scan-cleanup-activity-step[data-state='waiting'] .scan-cleanup-activity-step-label {
    color: var(--app-text-muted);
}

.scan-cleanup-activity-step[aria-current='step'] .scan-cleanup-activity-step-label {
    color: var(--app-text-highlighted);
    font-weight: var(--app-font-weight-semibold);
}

.scan-cleanup-activity-step-count,
.scan-cleanup-activity-step-time {
    color: var(--app-text-muted);
    font-variant-numeric: tabular-nums;
    text-align: end;
    white-space: nowrap;
}

.scan-cleanup-activity-step-hint {
    color: var(--app-text-dimmed);
    font-size: var(--app-text-size-caption);
    grid-column: 2 / -1;
}

.scan-cleanup-activity.is-compact .scan-cleanup-activity-trigger {
    min-block-size: var(--app-compact-touch-target);
    white-space: normal;
}

.scan-cleanup-activity.is-compact .scan-cleanup-activity-line {
    height: auto;
    overflow: visible;
    line-height: var(--app-line-height-text);
}

.scan-cleanup-activity.is-compact .scan-cleanup-activity-detail {
    min-width: 0;
    overflow: visible;
    overflow-wrap: anywhere;
}

.scan-cleanup-activity.is-compact .scan-cleanup-activity-counter {
    margin-inline-start: auto;
}

.scan-cleanup-activity.is-compact :is(.scan-cleanup-activity-dot, .scan-cleanup-activity-time) {
    display: none;
}

.scan-cleanup-activity-details.is-compact {
    width: 100%;
    max-width: none;
}

.scan-cleanup-activity-details.is-compact .scan-cleanup-activity-details-header {
    flex-wrap: wrap;
}

.scan-cleanup-activity-details.is-compact .scan-cleanup-activity-step {
    grid-template-columns: auto minmax(0, 1fr) auto;
}

.scan-cleanup-activity-details.is-compact .scan-cleanup-activity-step-label {
    grid-column: 2 / -1;
    overflow-wrap: anywhere;
}

.scan-cleanup-activity-details.is-compact .scan-cleanup-activity-step-count {
    grid-column: 2;
    grid-row: 2;
    text-align: start;
    white-space: normal;
    overflow-wrap: anywhere;
}

.scan-cleanup-activity-details.is-compact .scan-cleanup-activity-step-time {
    grid-column: 3;
    grid-row: 2;
}

.scan-cleanup-activity-eta {
    margin: 0;
    color: var(--app-text-muted);
}
</style>
