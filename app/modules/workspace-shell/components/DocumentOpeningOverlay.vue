<template>
    <div
        v-if="showProgress"
        class="workspace-host__opening-progress"
    >
        <AppProgressBar
            variant="edge"
            :aria-label="t('common.loading')"
        />
    </div>
    <div
        v-if="showIndicator"
        class="workspace-host__opening-indicator"
        data-testid="document-opening-indicator"
        role="status"
        aria-live="polite"
    >
        <div class="workspace-host__opening-status">
            <span
                class="workspace-host__opening-spinner animate-spin motion-reduce:animate-none"
                aria-hidden="true"
            />
            <span class="workspace-host__opening-label">{{ indicatorLabel }}</span>
        </div>
    </div>
</template>

<script setup lang="ts">
import AppProgressBar from '@app/components/AppProgressBar.vue';

defineProps<{
    showProgress: boolean;
    showIndicator: boolean;
    indicatorLabel: string;
}>();

const { t } = useTypedI18n();
</script>

<style scoped>
.workspace-host__opening-progress {
    position: absolute;
    inset: 0 0 auto;
    z-index: var(--app-workspace-transition-overlay-z-index);
    pointer-events: none;
}

/* stylelint-disable-next-line media-feature-range-notation -- Support Safari versions without media range syntax. */
@media (max-width: 640px), (pointer: coarse) and (max-height: 500px) {
    html[data-shell-runtime='browser'] .workspace-host__opening-progress {
        inset-block-start: var(--app-compact-topbar-inset);
    }
}

.workspace-host__opening-indicator {
    --opening-indicator-reveal-delay: 0.3s;
    --opening-indicator-reveal-duration: 0.15s;

    position: absolute;
    inset: 0;
    z-index: var(--app-workspace-transition-overlay-z-index);
    display: flex;
    align-items: center;
    justify-content: center;
    padding: var(--app-space-6xl);
    pointer-events: none;
    animation: document-opening-indicator-reveal var(--opening-indicator-reveal-duration) ease-out var(--opening-indicator-reveal-delay)
        both;
}

.workspace-host__opening-status {
    display: inline-flex;
    align-items: center;
    gap: var(--app-space-3xl);
    max-width: min(100%, var(--app-content-width-lg));
    min-width: 0;
}

.workspace-host__opening-spinner {
    flex: 0 0 auto;
    width: var(--app-icon-size-sm);
    height: var(--app-icon-size-sm);
    border: var(--app-space-3xs) solid color-mix(in oklab, var(--ui-text-muted) 24%, transparent);
    border-top-color: var(--ui-text-muted);
    border-radius: var(--app-radius-full);
}

.workspace-host__opening-label {
    min-width: 0;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
    color: var(--ui-text-muted);
    font-size: var(--app-text-size-body-sm);
}

@keyframes document-opening-indicator-reveal {
    from {
        opacity: 0;
    }

    to {
        opacity: 1;
    }
}

html.app-low-graphics .workspace-host__opening-indicator {
    animation-timing-function: step-start;
}

html.app-low-graphics .workspace-host__opening-spinner {
    animation: none;
}

@media (prefers-reduced-motion: reduce) {
    .workspace-host__opening-indicator {
        animation-timing-function: step-start;
    }
}
</style>
