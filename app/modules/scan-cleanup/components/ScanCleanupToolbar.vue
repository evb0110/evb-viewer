<template>
    <header
        class="toolbar scan-cleanup-toolbar"
        :class="{ 'is-compact-scan-toolbar': compact }"
        :aria-label="t('scanCleanup.workspaceTitle')"
    >
        <div class="scan-cleanup-toolbar-zone scan-cleanup-toolbar-zone-left">
            <!-- On a phone the toolbar buttons show only their icons; the
                 name stays for assistive tech and the tooltip says it. -->
            <AppTooltip
                :text="compact ? (isRunning ? t('common.hide') : t('mobile.modeDone')) : t('common.back')"
                usefulness="no-text"
            >
                <AppButton
                    class="scan-cleanup-toolbar-done"
                    type="button"
                    color="neutral"
                    variant="ghost"
                    size="sm"
                    :icon="compact ? 'i-ph-x' : 'i-ph-caret-left'"
                    icon-class="compact-topbar-icon"
                    :label="compact ? (isRunning ? t('common.hide') : t('mobile.modeDone')) : t('common.back')"
                    :aria-label="compact ? (isRunning ? t('common.hide') : t('mobile.modeDone')) : t('common.back')"
                    @click="emit('done')"
                />
            </AppTooltip>
            <AppTooltip
                :text="titleTooltip"
                usefulness="always"
            >
                <h2 class="scan-cleanup-toolbar-title">{{ t('scanCleanup.workspaceTitle') }}</h2>
            </AppTooltip>
        </div>

        <div class="scan-cleanup-toolbar-zone scan-cleanup-toolbar-zone-center">
            <!-- Analysis and a run share this slot and its size, so clicking
                 Clean up while pages are analyzed continues the same meter. -->
            <div class="scan-cleanup-toolbar-main-slot">
                <ScanCleanupActivityMeter
                    v-if="meterVisible && activity"
                    :activity="activity"
                    :compact="compact"
                    :timeline="activityTimeline"
                    :notice="cancelStatusText"
                />
                <template v-else>
                    <div class="scan-cleanup-toolbar-status-slot">
                        <template v-if="runError">
                            <AppTooltip
                                :text="runError"
                                usefulness="overflow"
                            >
                                <span
                                    class="scan-cleanup-toolbar-error"
                                    role="alert"
                                    tabindex="0"
                                >
                                    {{ runError }}
                                </span>
                            </AppTooltip>
                            <AppButton
                                class="scan-cleanup-toolbar-dismiss-error"
                                type="button"
                                color="neutral"
                                variant="ghost"
                                size="xs"
                                square
                                icon="i-ph-x"
                                :aria-label="t('common.close')"
                                @click="emit('dismiss-run-error')"
                            />
                        </template>
                        <!-- The window holds one cleanup. Another document's run is
                             named with what the reader can do about it, and stays
                             reachable even when this view's own analysis failed. -->
                        <div
                            v-else-if="otherDocumentRun"
                            class="scan-cleanup-toolbar-other-run"
                            role="status"
                            data-other-document-run
                        >
                            <AppTooltip
                                :text="otherDocumentRunLabel"
                                usefulness="overflow"
                            >
                                <span class="scan-cleanup-toolbar-estimate">{{ otherDocumentRunLabel }}</span>
                            </AppTooltip>
                            <AppButton
                                v-if="otherDocumentRun.showable"
                                type="button"
                                color="primary"
                                variant="link"
                                size="xs"
                                :label="t('scanCleanup.otherDocumentRun.show')"
                                :aria-label="t('scanCleanup.otherDocumentRun.showLabel', { document: otherDocumentRun.documentName })"
                                data-other-document-run-show
                                @click="emit('show-other-document-run')"
                            />
                            <AppButton
                                type="button"
                                color="neutral"
                                variant="link"
                                size="xs"
                                :label="
                                    otherDocumentRun.finishing
                                        ? t('scanCleanup.finishing')
                                        : otherDocumentRun.canceling
                                          ? t('scanCleanup.canceling')
                                          : t('common.cancel')
                                "
                                :aria-label="t('scanCleanup.otherDocumentRun.cancelLabel', { document: otherDocumentRun.documentName })"
                                :disabled="!otherDocumentRun.cancelable || otherDocumentRun.canceling || otherDocumentRun.finishing"
                                data-other-document-run-cancel
                                @click="emit('cancel-other-document-run')"
                            />
                        </div>
                        <AppTooltip
                            v-else-if="detectionError"
                            :text="detectionError"
                            usefulness="overflow"
                        >
                            <span
                                class="scan-cleanup-toolbar-error"
                                role="alert"
                                tabindex="0"
                            >
                                {{ detectionError }}
                            </span>
                        </AppTooltip>
                        <!-- A disabled button shows no tooltip, so the reason it is
                             disabled is said where the estimate would be. -->
                        <AppTooltip
                            v-else-if="!canRun && runDisabledReason"
                            :text="runDisabledReason"
                            usefulness="overflow"
                        >
                            <span
                                class="scan-cleanup-toolbar-estimate"
                                data-run-disabled-reason
                                >{{ runDisabledReason }}</span
                            >
                        </AppTooltip>
                        <AppTooltip
                            v-else-if="outputEstimate && !compact"
                            :text="outputEstimate"
                            usefulness="overflow"
                        >
                            <span class="scan-cleanup-toolbar-estimate">
                                {{ outputEstimate }}
                            </span>
                        </AppTooltip>
                        <span
                            v-else
                            class="scan-cleanup-toolbar-status-placeholder"
                            aria-hidden="true"
                            >&nbsp;</span
                        >
                    </div>
                </template>
            </div>
            <div
                v-if="!compact || showDetectionCancel"
                class="scan-cleanup-toolbar-trailing-slot"
            >
                <AppTooltip
                    v-if="showDetectionCancel"
                    :text="detectionCancelLabel"
                    usefulness="always"
                >
                    <AppButton
                        :class="SCAN_CLEANUP_TOOLBAR_CANCEL_DETECTION_CLASS"
                        type="button"
                        color="neutral"
                        variant="ghost"
                        size="xs"
                        square
                        :icon="detectionCancelRequested ? 'i-ph-circle-notch' : 'i-ph-x'"
                        :aria-label="detectionCancelLabel"
                        :disabled="detectionCancelRequested"
                        @click="emit('cancel-detection')"
                    />
                </AppTooltip>
            </div>
        </div>

        <div class="scan-cleanup-toolbar-zone scan-cleanup-toolbar-zone-right">
            <div class="scan-cleanup-toolbar-primary-slot">
                <AppTooltip
                    v-if="isRunning"
                    :text="cancelLabel"
                    usefulness="no-text"
                >
                    <AppButton
                        :class="[
                            SCAN_CLEANUP_TOOLBAR_PRIMARY_ACTION_CLASS,
                            'scan-cleanup-toolbar-cancel-run',
                            { 'is-canceling': cancelRequested && !finishing },
                        ]"
                        type="button"
                        color="neutral"
                        variant="outline"
                        size="sm"
                        :icon="cancelRequested || finishing ? 'i-ph-circle-notch' : 'i-ph-x'"
                        :label="cancelLabel"
                        :aria-label="cancelLabel"
                        :disabled="cancelRequested || finishing"
                        @click="emit('cancel')"
                    />
                </AppTooltip>
                <AppTooltip
                    v-else
                    :text="runDisabledReason || runLabel"
                    :usefulness="runDisabledReason ? 'always' : 'auto'"
                >
                    <AppButton
                        :class="SCAN_CLEANUP_TOOLBAR_PRIMARY_ACTION_CLASS"
                        type="button"
                        color="primary"
                        size="sm"
                        icon="i-ph-play"
                        :label="runLabel"
                        :aria-label="runLabel"
                        :disabled="!canRun"
                        @click="emit('run')"
                    />
                </AppTooltip>
            </div>
        </div>
    </header>
</template>

<script setup lang="ts">
import ScanCleanupActivityMeter from '@app/modules/scan-cleanup/components/ScanCleanupActivityMeter.vue';
import type { IScanCleanupActivityTimeline } from '@app/modules/scan-cleanup/composables/useScanCleanupActivityTimeline';
import type { IScanCleanupActivity } from '@app/modules/scan-cleanup/runtime/resolveScanCleanupActivity';
import { resolveScanCleanupCancelStateKey } from '@app/modules/scan-cleanup/runtime/formatScanCleanupProgress';

interface IScanCleanupOtherDocumentRun {
    cancelable: boolean;
    canceling: boolean;
    documentName: string;
    finishing: boolean;
    showable: boolean;
}
import {
    SCAN_CLEANUP_TOOLBAR_CANCEL_DETECTION_CLASS,
    SCAN_CLEANUP_TOOLBAR_PRIMARY_ACTION_CLASS,
} from '@contracts/scan-cleanup/toolbarSelectors';

const {
    activity = null,
    activityTimeline = null,
    compact = false,
    canRun,
    cancelRequested,
    cancelStatusText = '',
    detectionCancelRequested,
    detectionError,
    finishing = false,
    isDetecting,
    isRunning,
    otherDocumentRun = null,
    outputEstimate,
    runError = '',
    runLabel,
    runDisabledReason,
} = defineProps<{
    activity?: IScanCleanupActivity | null;
    activityTimeline?: IScanCleanupActivityTimeline | null;
    compact?: boolean;
    canRun: boolean;
    cancelRequested: boolean;
    cancelStatusText?: string;
    detectionCancelRequested: boolean;
    detectionError: string;
    finishing?: boolean;
    isDetecting: boolean;
    isRunning: boolean;
    /** Another document's run, which holds the window's one cleanup. */
    otherDocumentRun?: IScanCleanupOtherDocumentRun | null;
    outputEstimate: string;
    runError?: string;
    runLabel: string;
    runDisabledReason: string;
}>();
const emit = defineEmits<{
    cancel: [];
    'cancel-detection': [];
    'cancel-other-document-run': [];
    'dismiss-run-error': [];
    done: [];
    run: [];
    'show-other-document-run': [];
}>();
const { t } = useTypedI18n();
// A failed run stays readable until dismissed, even while analysis restarts.
const meterVisible = computed(() => activity !== null && (activity.run || runError === ''));
const showDetectionCancel = computed(() => meterVisible.value && isDetecting && !isRunning);
const cancelLabel = computed(() => t(resolveScanCleanupCancelStateKey(finishing, cancelRequested) ?? 'scanCleanup.cancel'));
const titleTooltip = computed(() => `${t('scanCleanup.workspaceTitle')} · ${t('scanCleanup.description')}`);
const otherDocumentRunLabel = computed(() =>
    otherDocumentRun ? t('scanCleanup.otherDocumentRun.label', { document: otherDocumentRun.documentName }) : '',
);
// Cancelling detection keeps pages already detected, so name that outcome.
const detectionCancelLabel = computed(() =>
    t(detectionCancelRequested ? 'scanCleanup.detectAll.canceling' : 'scanCleanup.detectAll.cancelDetection'),
);
</script>

<style scoped>
.scan-cleanup-toolbar {
    --app-scan-toolbar-activity-width: 44rem;
    --app-scan-toolbar-meter-width: 48rem;
    --app-scan-toolbar-primary-width: 11.5rem;
}

.scan-cleanup-toolbar {
    display: grid;

    /* One row, as tall as the reader's, so switching tabs leaves the tab
       strip in place. The sides never shrink below Done and the primary
       action (#967, #976), and bounding the center track leaves room for the
       title at compact desktop widths without shifting across states. */
    grid-template-columns:
        minmax(min-content, 1fr)
        minmax(0, min(var(--app-scan-toolbar-meter-width), 52%))
        minmax(min-content, 1fr);
    gap: var(--app-space-7xl);
    overflow: hidden;
    padding: var(--app-space-3xl) var(--app-space-7xl);
}

.scan-cleanup-toolbar-zone,
.scan-cleanup-toolbar-status-slot,
.scan-cleanup-toolbar-primary-slot {
    display: flex;
    min-width: 0;
    align-items: center;
}

.scan-cleanup-toolbar-zone-left {
    gap: var(--app-space-5xl);
    overflow: hidden;
}

.scan-cleanup-toolbar-zone-center {
    justify-content: center;
    gap: var(--app-space-5xl);
    overflow: hidden;
}

.scan-cleanup-toolbar-zone-right {
    position: relative;
    z-index: var(--app-z-floating-chrome);
    flex-wrap: nowrap;
    justify-content: flex-end;
    gap: var(--app-space-3xl);
    overflow: visible;
}

.scan-cleanup-toolbar-done {
    flex: none;
    border-radius: var(--app-toolbar-button-radius);
    color: var(--app-toolbar-control-inactive-fg);
}

.scan-cleanup-toolbar-done:hover:not(:disabled),
.scan-cleanup-toolbar-cancel-detection:hover:not(:disabled),
.scan-cleanup-toolbar-dismiss-error:hover:not(:disabled) {
    background: var(--app-toolbar-control-hover-bg);
    color: var(--app-toolbar-control-hover-fg);
}

.scan-cleanup-toolbar-done:focus-visible,
.scan-cleanup-toolbar-cancel-detection:focus-visible,
.scan-cleanup-toolbar-dismiss-error:focus-visible,
.scan-cleanup-toolbar-error:focus-visible {
    outline: none;
    box-shadow: inset 0 0 0 var(--app-hairline-height) var(--app-toolbar-focus-ring);
}

.scan-cleanup-toolbar-cancel-detection,
.scan-cleanup-toolbar-dismiss-error {
    border-radius: var(--app-toolbar-button-radius);
    color: var(--app-toolbar-control-inactive-fg);
}

.scan-cleanup-toolbar-cancel-detection:disabled {
    color: var(--app-text-dimmed);
}

/* The title adds nothing to the side's minimum, so it is the first text
   to yield in a narrow window. */
.scan-cleanup-toolbar-title {
    width: 0;
    min-width: 0;
    flex-grow: 1;
    color: var(--app-text);
    font-size: var(--app-text-size-body);
    font-weight: var(--app-font-weight-semibold);
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
}

.scan-cleanup-toolbar-main-slot {
    display: flex;
    min-width: 0;
    max-width: var(--app-scan-toolbar-activity-width);
    flex: 1 1 var(--app-scan-toolbar-activity-width);
    align-items: center;
    gap: var(--app-space-5xl);
}

.scan-cleanup-toolbar-status-slot {
    height: var(--app-control-height-xs);
    flex: 1 1 auto;
    justify-content: center;
    gap: var(--app-space-sm);
    overflow: hidden;
}

.scan-cleanup-toolbar-trailing-slot {
    display: flex;
    width: var(--app-control-height-xs);
    flex: none;
    align-items: center;
}

.scan-cleanup-toolbar-primary-slot {
    width: var(--app-scan-toolbar-primary-width);
    min-width: var(--app-scan-toolbar-primary-width);
    flex-direction: column;
    align-items: stretch;
    gap: var(--app-space-sm);
}

.scan-cleanup-toolbar-primary-action {
    width: 100%;
    justify-content: center;
}

/* The running Cancel shows its icon only where its label is hidden. */
@media (width >= 37.5rem) {
    .scan-cleanup-toolbar-cancel-run :deep([data-slot='leadingIcon']) {
        display: none;
    }
}

/* Canceling has no notice in the meter, so on a phone too the disabled
   Cancel says “Canceling…” in words. */
.scan-cleanup-toolbar-cancel-run.is-canceling :deep([data-slot='leadingIcon']) {
    display: none;
}

/* Below tablet width (or at large UI scale on compact desktop), hide the title
   before it collapses to a stub and let the center meter reclaim the freed width. */
@container (width < 54rem) {
    .scan-cleanup-toolbar {
        grid-template-columns:
            minmax(min-content, 1fr)
            minmax(0, var(--app-scan-toolbar-meter-width))
            minmax(min-content, 1fr);
    }

    .scan-cleanup-toolbar-title {
        display: none;
    }
}

/* On a phone the buttons keep their icons and give the meter the width, so
   the bar stays one row, as tall as the reader's. */
@media (width < 37.5rem) {
    .scan-cleanup-toolbar {
        gap: var(--app-space-sm);
    }

    /* The detection Cancel keeps a compact slot of its own, so it never takes
       its width from the meter when it appears. */
    .scan-cleanup-toolbar-zone-center {
        gap: var(--app-space-sm);
    }

    .scan-cleanup-toolbar-done :deep([data-slot='label']),
    .scan-cleanup-toolbar-primary-action:not(.is-canceling) :deep([data-slot='label']) {
        display: none;
    }

    .scan-cleanup-toolbar-primary-slot {
        width: auto;
        min-width: 0;
    }
}

.scan-cleanup-toolbar-estimate,
.scan-cleanup-toolbar-error,
.scan-cleanup-toolbar-status-placeholder {
    min-width: 0;
    font-size: var(--app-text-size-body-sm);
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
}

.scan-cleanup-toolbar-estimate,
.scan-cleanup-toolbar-status-placeholder {
    color: var(--app-text-muted);
}

.scan-cleanup-toolbar-error {
    border-radius: var(--app-radius-xs);
    color: var(--app-error);
}

.scan-cleanup-toolbar-dismiss-error {
    flex: none;
}

/* The document name yields; Show and Cancel keep their full labels. */
.scan-cleanup-toolbar-other-run {
    display: flex;
    min-width: 0;
    align-items: center;
    gap: var(--app-space-sm);
}

.scan-cleanup-toolbar-other-run > :deep(button) {
    flex: none;
}

.scan-cleanup-toolbar.is-compact-scan-toolbar {
    display: flex;
    justify-content: center;
    padding-block-start: env(safe-area-inset-top, 0);
    min-block-size: var(--app-compact-topbar-height);
    height: auto;
    overflow: visible;
    white-space: normal;
}

.scan-cleanup-toolbar.is-compact-scan-toolbar > .scan-cleanup-toolbar-zone-right {
    display: none;
}

.is-compact-scan-toolbar .scan-cleanup-toolbar-done :deep([data-slot='label']) {
    display: none;
}

/* While no meter or message needs the bar, the phone's top app bar names the
   page beside its Close icon, as task pages do. */
.is-compact-scan-toolbar .scan-cleanup-toolbar-zone-left {
    flex: 1 1 auto;
    min-inline-size: 0;
}

.is-compact-scan-toolbar:has(.scan-cleanup-toolbar-status-placeholder) > .scan-cleanup-toolbar-zone-center {
    display: none;
}

.is-compact-scan-toolbar:has(.scan-cleanup-toolbar-status-placeholder) .scan-cleanup-toolbar-title {
    display: block;
}

.is-compact-scan-toolbar .scan-cleanup-toolbar-title {
    min-inline-size: 0;
    font-size: var(--app-compact-title-size);
    line-height: 1.2;
    white-space: normal;
    overflow-wrap: anywhere;
}

.is-compact-scan-toolbar .scan-cleanup-toolbar-done {
    min-inline-size: var(--app-compact-touch-target);
    min-block-size: var(--app-compact-touch-target);
}

.scan-cleanup-toolbar.is-compact-scan-toolbar > .scan-cleanup-toolbar-zone-center {
    flex: 0 1 auto;
}

.is-compact-scan-toolbar :is(.scan-cleanup-toolbar-zone-center, .scan-cleanup-toolbar-status-slot) {
    height: auto;
    overflow: visible;
}

.is-compact-scan-toolbar :is(.scan-cleanup-toolbar-estimate, .scan-cleanup-toolbar-error) {
    overflow: visible;
    overflow-wrap: anywhere;
    white-space: normal;
    line-height: var(--app-line-height-text);
}

.is-compact-scan-toolbar .scan-cleanup-toolbar-other-run {
    flex-wrap: wrap;
}

.is-compact-scan-toolbar :is(.scan-cleanup-toolbar-cancel-detection, .scan-cleanup-toolbar-dismiss-error) {
    min-width: var(--app-compact-touch-target);
    min-height: var(--app-compact-touch-target);
}

.is-compact-scan-toolbar .scan-cleanup-toolbar-trailing-slot {
    width: auto;
}
</style>
