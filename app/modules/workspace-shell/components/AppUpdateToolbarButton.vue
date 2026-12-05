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
            :aria-label="tooltip"
            @click="handleClick"
        >
            <span
                v-if="buttonKind === 'downloaded'"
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
import type {IAppUpdateStatus} from '@contracts/updatesPlatformFeature';

const {status} = defineProps<{status: IAppUpdateStatus}>();

const emit = defineEmits<{
    download: [];
    openReady: [];
}>();

const {t} = useTypedI18n();

// Only states the user can act on; download progress lives in the status bar.
const buttonKind = computed<'available' | 'downloaded' | null>(() => {
    if (status.phase === 'available') {
        return 'available';
    }
    if (status.phase === 'downloaded') {
        return 'downloaded';
    }
    if (status.phase === 'error' && status.reason === 'download-failed' && status.version) {
        return 'available';
    }
    return null;
});

const tooltip = computed(() => {
    const version = status.version ?? t('updates.unknownVersion');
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

.update-toolbar-btn:hover {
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
</style>
