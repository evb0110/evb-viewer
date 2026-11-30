<template>
    <AppTooltip
        v-if="buttonKind !== null"
        :text="tooltip"
        :delay-duration="400"
    >
        <button
            type="button"
            class="update-toolbar-btn"
            :class="`update-toolbar-btn--${buttonKind}`"
            :data-update-phase="status.phase"
            :disabled="buttonKind === 'downloading'"
            :aria-label="tooltip"
            @click="handleClick"
        >
            <span
                v-if="buttonKind === 'downloading'"
                class="update-toolbar-progress"
                aria-hidden="true"
            >
                <svg
                    class="update-toolbar-progress-ring"
                    viewBox="0 0 32 32"
                >
                    <circle
                        cx="16"
                        cy="16"
                        :r="PROGRESS_RING_RADIUS"
                        fill="none"
                        class="update-toolbar-progress-track"
                    />
                    <circle
                        cx="16"
                        cy="16"
                        :r="PROGRESS_RING_RADIUS"
                        fill="none"
                        class="update-toolbar-progress-fill"
                        :stroke-dasharray="PROGRESS_RING_CIRCUMFERENCE"
                        :stroke-dashoffset="progressDashOffset"
                    />
                </svg>
                <UIcon
                    name="i-ph-download-simple"
                    class="update-toolbar-icon update-toolbar-icon--downloading"
                />
            </span>
            <span
                v-else-if="buttonKind === 'downloaded'"
                class="update-toolbar-icon-wrap"
                aria-hidden="true"
            >
                <UIcon
                    name="i-ph-arrows-clockwise"
                    class="update-toolbar-icon"
                />
                <span class="update-toolbar-ready-badge">
                    <UIcon
                        name="i-ph-check"
                        class="update-toolbar-ready-check"
                    />
                </span>
            </span>
            <span
                v-else
                class="update-toolbar-icon-wrap"
                aria-hidden="true"
            >
                <UIcon
                    name="i-ph-download-simple"
                    class="update-toolbar-icon"
                />
                <span class="update-toolbar-available-dot" />
            </span>
        </button>
    </AppTooltip>
</template>

<script setup lang="ts">
import {clamp} from 'es-toolkit/math';
import type {IAppUpdateStatus} from '@contracts/updatesPlatformFeature';

const PROGRESS_RING_RADIUS = 13;
const PROGRESS_RING_CIRCUMFERENCE = 2 * Math.PI * PROGRESS_RING_RADIUS;

const {status} = defineProps<{status: IAppUpdateStatus}>();

const emit = defineEmits<{
    download: [];
    openReady: [];
}>();

const {t} = useTypedI18n();

const buttonKind = computed<'available' | 'downloading' | 'downloaded' | null>(() => {
    if (status.phase === 'available') {
        return 'available';
    }
    if (status.phase === 'downloading') {
        return 'downloading';
    }
    if (status.phase === 'downloaded') {
        return 'downloaded';
    }
    if (status.phase === 'error' && status.reason === 'download-failed' && status.version) {
        return 'available';
    }
    return null;
});

const normalizedPercent = computed(() => {
    if (typeof status.percent !== 'number' || !Number.isFinite(status.percent)) {
        return 0;
    }
    return clamp(Math.round(status.percent), 0, 100);
});

const progressDashOffset = computed(() => PROGRESS_RING_CIRCUMFERENCE * (1 - normalizedPercent.value / 100));

const tooltip = computed(() => {
    const version = status.version ?? t('updates.unknownVersion');
    if (status.phase === 'downloading') {
        return t('updates.downloadingDescription', {
            version,
            percent: normalizedPercent.value,
        });
    }
    if (status.phase === 'downloaded') {
        return t('updates.toolbarReadyTooltip', {version});
    }
    if (status.phase === 'error' && status.reason === 'download-failed') {
        return t('updates.toolbarDownloadFailedTooltip', {version});
    }
    return t('updates.toolbarAvailableTooltip', {version});
});

function handleClick() {
    if (buttonKind.value === 'available') {
        emit('download');
    } else if (buttonKind.value === 'downloaded') {
        emit('openReady');
    }
}
</script>

<style lang="scss" scoped>
.update-toolbar-btn {
    position: relative;
    display: inline-flex;
    align-items: center;
    justify-content: center;
    width: var(--toolbar-control-height, var(--app-toolbar-control-size));
    height: var(--toolbar-control-height, var(--app-toolbar-control-size));
    padding: 0;
    border: 1px solid transparent;
    border-radius: var(--app-toolbar-button-radius);
    background: transparent;
    color: var(--app-toolbar-control-inactive-fg);
    cursor: pointer;

    @include transition-properties($ease-fast, background-color, border-color, color, box-shadow);
}

.update-toolbar-btn:hover:not(:disabled) {
    background: var(--app-toolbar-control-hover-bg);
    border-color: var(--app-toolbar-control-hover-border);
    color: var(--app-toolbar-control-hover-fg);
}

.update-toolbar-btn:focus {
    outline: none;
}

.update-toolbar-btn:focus-visible {
    box-shadow: inset 0 0 0 1px var(--app-toolbar-focus-ring);
    z-index: var(--app-z-local-raised);
}

.update-toolbar-btn--downloading {
    cursor: default;
    color: var(--ui-primary);
}

.update-toolbar-btn--downloaded {
    color: var(--ui-primary);
}

.update-toolbar-icon-wrap {
    position: relative;
    display: inline-flex;
    align-items: center;
    justify-content: center;
}

.update-toolbar-icon {
    width: var(--app-toolbar-icon-size);
    height: var(--app-toolbar-icon-size);
}

.update-toolbar-icon--downloading {
    width: var(--app-icon-size-xs);
    height: var(--app-icon-size-xs);
}

.update-toolbar-available-dot {
    position: absolute;
    inset-block-start: calc(var(--app-space-xs) * -1);
    inset-inline-end: calc(var(--app-space-xs) * -1);
    width: var(--app-space-3xl);
    height: var(--app-space-3xl);
    border: 1px solid var(--ui-bg);
    border-radius: var(--app-radius-full);
    background: var(--ui-primary);
    pointer-events: none;
}

.update-toolbar-ready-badge {
    position: absolute;
    inset-block-end: calc(var(--app-space-sm) * -1);
    inset-inline-end: calc(var(--app-space-sm) * -1);
    display: inline-flex;
    align-items: center;
    justify-content: center;
    width: var(--app-space-6xl);
    height: var(--app-space-6xl);
    border: 1px solid var(--ui-bg);
    border-radius: var(--app-radius-full);
    background: var(--ui-primary);
    color: var(--ui-bg);
    pointer-events: none;
}

.update-toolbar-ready-check {
    width: var(--app-space-4xl);
    height: var(--app-space-4xl);
}

.update-toolbar-progress {
    position: relative;
    display: grid;
    place-items: center;
    width: calc(var(--toolbar-control-height, var(--app-toolbar-control-size)) - var(--app-space-3xl));
    height: calc(var(--toolbar-control-height, var(--app-toolbar-control-size)) - var(--app-space-3xl));
}

.update-toolbar-progress-ring {
    position: absolute;
    inset: 0;
    width: 100%;
    height: 100%;
    transform: rotate(-90deg);
    pointer-events: none;
}

.update-toolbar-progress-track {
    stroke: var(--app-progress-track);
    stroke-width: 2;
}

.update-toolbar-progress-fill {
    stroke: var(--app-progress-indicator);
    stroke-width: 2;
    stroke-linecap: round;
    transition: stroke-dashoffset 0.25s ease-out;
}

@media (prefers-reduced-motion: reduce) {
    .update-toolbar-progress-fill {
        transition: none;
    }
}
</style>
