<template>
    <div
        class="document-activity-chip"
        :class="{ 'is-reader': surfaceMode === 'reader' }"
        role="group"
        :aria-label="t('activity.regionLabel')"
        :hidden="rows.length === 0"
    >
        <span
            class="app-visually-hidden"
            role="status"
            aria-live="polite"
            aria-atomic="true"
        >
            {{ liveAnnouncement }}
        </span>
        <div
            v-for="activity in rows"
            :key="activity.id"
            class="document-activity-row"
            :data-activity-kind="activity.kind"
        >
            <AppIcon
                v-if="activity.settled"
                :name="activity.settled === 'success' ? 'i-ph-check-circle' : 'i-ph-warning-circle'"
                :class="['document-activity-spinner', `document-activity-outcome-${activity.settled}`]"
                aria-hidden="true"
            />
            <AppSpinner
                v-else
                class="document-activity-spinner"
                size="xs"
                tone="muted"
            />
            <AppTooltip
                :text="activity.label"
                :delay-duration="600"
                usefulness="overflow"
            >
                <span
                    class="document-activity-label"
                    :class="{ 'document-activity-label-only': !activity.detail }"
                >
                    {{ activity.label }}
                </span>
            </AppTooltip>
            <AppTooltip
                :text="activity.detail ?? ''"
                :delay-duration="600"
                usefulness="overflow"
            >
                <span class="document-activity-detail">{{ activity.detail ?? '' }}</span>
            </AppTooltip>
            <div class="document-activity-actions">
                <AppButton
                    v-if="activity.open"
                    class="document-activity-open"
                    :label="t('activity.details')"
                    variant="ghost"
                    color="neutral"
                    size="xs"
                    @click="handleOpenDetails(activity)"
                />
                <AppButton
                    v-if="activity.cancel"
                    class="document-activity-cancel"
                    :label="t('common.cancel')"
                    variant="outline"
                    color="neutral"
                    size="xs"
                    @click="activity.cancel()"
                />
                <AppButton
                    v-if="activity.dismiss"
                    class="document-activity-dismiss"
                    icon="i-ph-x"
                    :aria-label="t('common.dismiss')"
                    variant="ghost"
                    color="neutral"
                    size="xs"
                    @click="activity.dismiss()"
                />
            </div>
            <span
                v-if="typeof activity.percent === 'number'"
                class="document-activity-progress"
                :style="{ '--document-activity-progress': `${clamp(activity.percent, 0, 100)}%` }"
                aria-hidden="true"
            />
        </div>
        <div
            v-if="overflowCount > 0"
            class="document-activity-row document-activity-overflow"
        >
            {{ t('activity.more', { count: overflowCount }) }}
        </div>
    </div>
</template>

<script setup lang="ts">
import { clamp } from 'es-toolkit/math';
import AppSpinner from '@app/components/AppSpinner.vue';
import {
    documentViewActivatePaneKey,
    type IDocumentActivity,
    type IDocumentActivityView,
} from '@app/modules/workspace-shell/documentActivity';
import { useDocumentContext } from '@app/modules/workspace-shell/documentContext';
import { useDocumentViewContext } from '@app/modules/workspace-shell/documentViewContext';

/** A row appears this long after its job starts, so an instant operation never flickers. */
const DISPLAY_DELAY_MS = 400;
const MAX_ROWS = 3;

const { surfaceMode = 'reader' } = defineProps<{
    surfaceMode?: 'reader' | 'scan-cleanup';
}>();

const { t } = useTypedI18n();
const documentContext = useDocumentContext();
const { documentActivity } = documentContext;
// Details activates this pane (for keyboard activation inside an inactive split pane)
// and then opens the owner's dialog or workspace in this pane's view.
const viewContext = useDocumentViewContext();
const { view } = viewContext;
const activatePane = inject(documentViewActivatePaneKey, null);

const activityView: IDocumentActivityView = {
    openDropdown: (dropdown) => view.openDropdown(dropdown),
    openScanCleanup: () => {
        if (documentContext.isMutationLocked?.value || documentContext.isMoving?.value || !documentContext.file?.workingCopyPath?.value) {
            return;
        }
        viewContext.scanCleanup?.openScanCleanup();
    },
};

function handleOpenDetails(activity: IDocumentActivity) {
    activatePane?.();
    activity.open?.(activityView);
}

function isSuppressedByPresentedSurface(activity: IDocumentActivity) {
    if (activity.kind === 'scan-cleanup' && surfaceMode === 'scan-cleanup') {
        return true;
    }
    if (activity.kind === 'ocr' && documentContext.ocr?.isDialogPresented?.value === true) {
        return true;
    }
    if (activity.kind === 'optimize' && documentContext.save?.optimizeDialog?.isDialogPresented?.value === true) {
        return true;
    }
    return false;
}

const chipActivity = computed(() => documentActivity.value.filter((activity) => activity.surface === 'chip'));
const shownIds = reactive(new Set<string>());
const pendingTimers = new Map<string, ReturnType<typeof setTimeout>>();
let initialized = false;

watch(
    () => chipActivity.value.map((activity) => `${activity.id}:${activity.immediate ? '1' : '0'}`),
    () => {
        const items = chipActivity.value;
        const current = new Set(items.map((activity) => activity.id));
        for (const activity of items) {
            const { id } = activity;
            if (!initialized || activity.immediate) {
                const pending = pendingTimers.get(id);
                if (pending) {
                    clearTimeout(pending);
                    pendingTimers.delete(id);
                }
                shownIds.add(id);
            } else if (!shownIds.has(id) && !pendingTimers.has(id)) {
                pendingTimers.set(
                    id,
                    setTimeout(() => {
                        pendingTimers.delete(id);
                        shownIds.add(id);
                    }, DISPLAY_DELAY_MS),
                );
            }
        }
        initialized = true;
        for (const [id, timer] of pendingTimers) {
            if (!current.has(id)) {
                clearTimeout(timer);
                pendingTimers.delete(id);
            }
        }
        for (const id of shownIds) {
            if (!current.has(id)) {
                shownIds.delete(id);
            }
        }
    },
    { immediate: true },
);

onBeforeUnmount(() => {
    for (const timer of pendingTimers.values()) {
        clearTimeout(timer);
    }
    pendingTimers.clear();
});

const shownActivity = computed(() =>
    chipActivity.value.filter((activity) => shownIds.has(activity.id) && !isSuppressedByPresentedSurface(activity)),
);
const rows = computed(() => shownActivity.value.slice(0, MAX_ROWS));
const overflowCount = computed(() => Math.max(0, shownActivity.value.length - MAX_ROWS));
const liveAnnouncement = ref('');
const announcedStates = new Map<string, string>();

watch(
    () =>
        rows.value.map((activity) => ({
            id: activity.id,
            label: activity.label,
            detail: activity.detail,
            settled: activity.settled ?? '',
        })),
    (nextRows) => {
        const currentIds = new Set(nextRows.map((row) => row.id));
        for (const id of [...announcedStates.keys()]) {
            if (!currentIds.has(id)) {
                announcedStates.delete(id);
            }
        }
        for (const row of nextRows) {
            const stateKey = row.settled ? `settled:${row.settled}:${row.detail ?? ''}` : 'running';
            if (announcedStates.get(row.id) !== stateKey) {
                announcedStates.set(row.id, stateKey);
                liveAnnouncement.value = row.settled && row.detail ? `${row.label}: ${row.detail}` : row.label;
            }
        }
    },
    { immediate: true },
);
</script>

<style scoped>
.document-activity-chip {
    position: absolute;
    inset-block-end: var(--app-activity-chip-gutter);
    inset-inline-end: var(--app-activity-chip-gutter);
    z-index: var(--app-z-progress);
    display: flex;
    flex-direction: column;
    inline-size: min(var(--app-activity-chip-max-inline-size), 100% - 2 * var(--app-activity-chip-gutter));
    box-sizing: border-box;
    overflow: hidden;
    border: 1px solid var(--app-border);
    border-radius: var(--app-radius-md);
    background: var(--app-bg);
    box-shadow: var(--app-shadow-popup);
}

/* stylelint-disable-next-line media-feature-range-notation -- Support Safari versions without media range syntax. */
@media (max-width: 640px), (pointer: coarse) and (max-height: 500px) {
    html[data-shell-runtime='browser'] .document-activity-chip {
        inset-block-end: calc(var(--app-activity-chip-gutter) + var(--app-bottom-lane-inset));
    }
}

.document-activity-chip[hidden] {
    display: none;
}

.document-activity-row {
    position: relative;
    display: grid;
    grid-template:
        'spinner label actions' 1fr
        'spinner detail actions' 1fr / auto minmax(0, 1fr) auto;
    align-items: center;
    column-gap: var(--app-space-md);
    block-size: var(--app-activity-row-block-size);
    padding-inline: var(--app-space-lg);
    box-sizing: border-box;
}

.document-activity-row + .document-activity-row {
    border-top: 1px solid var(--app-border);
}

.document-activity-spinner {
    width: var(--app-icon-size-xs);
    height: var(--app-icon-size-xs);
    grid-area: spinner;
}

.document-activity-outcome-success {
    color: var(--app-success);
}

.document-activity-outcome-warning {
    color: var(--app-warning);
}

.document-activity-label {
    grid-area: label;
    align-self: end;
    min-inline-size: 0;
    overflow: hidden;
    color: var(--app-text);
    font-size: var(--app-text-size-kicker);
    font-weight: 500;
    white-space: nowrap;
    text-overflow: ellipsis;
}

.document-activity-label-only {
    grid-row: 1 / -1;
    align-self: center;
}

.document-activity-detail {
    display: block;
    grid-area: detail;
    align-self: start;
    min-inline-size: 0;
    overflow: hidden;
    color: var(--app-text-muted);
    font-size: var(--app-activity-detail-font-size);
    font-variant-numeric: tabular-nums;
    white-space: nowrap;
    text-overflow: ellipsis;
}

.document-activity-actions {
    display: flex;
    grid-area: actions;
    align-items: center;
    gap: var(--app-space-sm);
}

.document-activity-progress {
    position: absolute;
    inset-inline-start: 0;
    inset-block-end: 0;
    inline-size: var(--document-activity-progress);
    block-size: var(--app-activity-progress-block-size);
    background: var(--app-primary);
}

.document-activity-overflow {
    display: flex;
    justify-content: center;
    color: var(--app-text-muted);
    font-size: var(--app-activity-detail-font-size);
}

/* stylelint-disable-next-line media-feature-range-notation -- Support Safari versions without media range syntax. */
@media (max-width: 640px), (pointer: coarse) and (max-height: 500px) {
    html[data-shell-runtime='browser'] .document-activity-chip.is-reader {
        position: static;
        inline-size: 100%;
        max-block-size: 33dvh;
        flex: none;
        overflow-y: auto;
        border: 0;
        border-block-start: 1px solid var(--app-border);
        border-radius: 0;
        margin-block-end: var(--app-bottom-lane-inset);
        box-shadow: none;
    }

    html[data-shell-runtime='browser'] .document-activity-chip.is-reader .document-activity-row {
        block-size: auto;
        min-block-size: var(--app-activity-row-block-size);
        grid-template-rows: auto auto;
        padding-block: var(--app-space-sm);
    }

    html[data-shell-runtime='browser'] .document-activity-chip.is-reader :is(.document-activity-label, .document-activity-detail) {
        overflow: visible;
        overflow-wrap: anywhere;
        white-space: normal;
        line-height: var(--app-line-height-text);
    }

    html[data-shell-runtime='browser'] .document-activity-chip.is-reader .document-activity-actions {
        flex-wrap: wrap;
        align-items: stretch;
    }
}

.document-activity-chip.is-reader .document-activity-actions:empty {
    display: none;
}

/* stylelint-disable-next-line media-feature-range-notation -- Support Safari versions without media range syntax. */
@media (max-width: 640px), (pointer: coarse) and (max-height: 500px) {
    html[data-shell-runtime='browser'] .document-activity-chip.is-reader .document-activity-actions :deep(button) {
        min-inline-size: var(--app-compact-touch-target);
        min-block-size: var(--app-compact-touch-target);
        flex: 1 1 min-content;
        justify-content: center;
    }

    html[data-shell-runtime='browser'] .document-activity-chip.is-reader .document-activity-actions :deep(button [data-slot='label']) {
        overflow: visible;
        white-space: normal;
        overflow-wrap: break-word;
        line-height: var(--app-line-height-text);
    }
}

/* stylelint-disable-next-line media-feature-range-notation -- Support Safari versions without media range syntax. */
@media (max-width: 400px) {
    /* stylelint-disable-next-line media-feature-range-notation -- Support Safari versions without media range syntax. */
    @media (max-width: 640px), (pointer: coarse) and (max-height: 500px) {
        html[data-shell-runtime='browser'] .document-activity-chip.is-reader .document-activity-label-only {
            grid-row: 1 / 3;
        }

        html[data-shell-runtime='browser'] .document-activity-chip.is-reader .document-activity-row:not(.document-activity-overflow) {
            grid-template: 'spinner label' auto 'spinner detail' auto 'actions actions' auto / auto minmax(0, 1fr);
        }
    }
}
</style>
