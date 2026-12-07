<template>
    <div
        v-if="status.phase !== 'unsupported'"
        class="update-status"
        :class="kind ? ['is-visible', `update-status--${kind}`] : null"
    >
        <AppTooltip
            v-if="kind !== null"
            :text="tooltip"
            :usefulness="tooltip === label ? 'auto' : 'always'"
            :delay-duration="400"
        >
            <button
                v-if="kind === 'ready' || kind === 'failed'"
                ref="focusTarget"
                type="button"
                class="update-status-control is-actionable"
                :aria-label="tooltip"
                @click="handleClick"
            >
                <UIcon
                    :name="kind === 'ready' ? 'i-ph-arrows-clockwise' : 'i-ph-warning'"
                    class="update-status-icon"
                    aria-hidden="true"
                />
                <span class="update-status-label">{{ label }}</span>
            </button>
            <span
                v-else
                ref="focusTarget"
                class="update-status-control"
                tabindex="-1"
            >
                <UIcon
                    name="i-ph-circle-notch"
                    class="update-status-icon update-status-spinner animate-spin motion-reduce:animate-none"
                    aria-hidden="true"
                />
                <span class="update-status-label">{{ label }}</span>
                <span
                    v-if="downloadPercent"
                    class="update-status-percent"
                    >{{ downloadPercent }}</span
                >
            </span>
        </AppTooltip>
        <!-- Announces stage changes, never each progress tick. -->
        <span
            class="sr-only"
            role="status"
            >{{ announcement }}</span
        >
    </div>
</template>

<script setup lang="ts">
import {clamp} from 'es-toolkit/math';
import type {IAppUpdateStatus} from '@contracts/updatesPlatformFeature';
import {formatBytes} from '@app/utils/formatters';

type TUpdateStatusKind = 'checking' | 'preparing' | 'downloading' | 'ready' | 'restarting' | 'failed';

const {status} = defineProps<{status: IAppUpdateStatus}>();

const emit = defineEmits<{
    download: [];
    openReady: [];
}>();

const {t, locale} = useTypedI18n();
const focusTarget = useTemplateRef<HTMLElement>('focusTarget');

const kind = computed<TUpdateStatusKind | null>(() => {
    switch (status.phase) {
        case 'checking':
            return status.origin === 'manual' ? 'checking' : null;
        case 'downloading':
            return status.percent === null ? 'preparing' : 'downloading';
        case 'downloaded':
            return 'ready';
        case 'installing':
            return 'restarting';
        case 'error':
            return status.reason === 'download-failed' && status.version ? 'failed' : null;
        default:
            return null;
    }
});

const version = computed(() => status.version ?? t('updates.unknownVersion'));
const percent = computed(() => clamp(Math.round(status.percent ?? 0), 0, 100));
const downloadPercent = computed(() => (kind.value === 'downloading' ? `${percent.value}%` : null));

const label = computed(() => {
    switch (kind.value) {
        case 'checking':
            return t('updates.checkingStatus');
        case 'preparing':
            return t('updates.preparingStatus');
        case 'downloading':
            return t('updates.downloadingTitle');
        case 'ready':
            return t('updates.restartStatus');
        case 'restarting':
            return t('updates.restartingStatus');
        case 'failed':
            return t('updates.retryStatus');
        default:
            return '';
    }
});

const tooltip = computed(() => {
    if (kind.value === 'downloading') {
        const detail = t('updates.downloadingStatus', {version: version.value, percent: percent.value});
        return status.bytes
            ? `${detail} · ${t('updates.downloadedBytes', {
                  transferred: formatBytes(status.bytes.transferred, {t, locale}),
                  total: formatBytes(status.bytes.total, {t, locale}),
              })}`
            : detail;
    }
    if (kind.value === 'ready') {
        return t('updates.toolbarReadyTooltip', {version: version.value});
    }
    if (kind.value === 'failed') {
        return t('updates.toolbarDownloadFailedTooltip', {version: version.value});
    }
    return label.value;
});

const announcement = computed(() => {
    switch (kind.value) {
        case 'checking':
            return t('updates.checkingStatus');
        case 'preparing':
            return t('updates.preparingStatus');
        case 'downloading':
            return t('updates.downloadingTitle');
        case 'ready':
            return t('updates.readyTitle');
        case 'restarting':
            return t('updates.restartingStatus');
        case 'failed':
            return t('updates.errorTitle');
        default:
            return '';
    }
});

function handleClick() {
    if (kind.value === 'ready') {
        emit('openReady');
    } else if (kind.value === 'failed') {
        emit('download');
    }
}

// Keep keyboard focus on the status control when it swaps between the
// non-interactive progress span and the actionable Restart / Retry button.
watch(kind, (nextKind, previousKind) => {
    const previousTarget = focusTarget.value;
    if (
        nextKind === null ||
        previousKind === null ||
        previousTarget === null ||
        typeof document === 'undefined' ||
        !previousTarget.contains(document.activeElement)
    ) {
        return;
    }
    void nextTick(() => {
        if (focusTarget.value && focusTarget.value !== previousTarget) {
            focusTarget.value.focus();
        }
    });
});

defineExpose({
    focus: () => focusTarget.value?.focus(),
});
</script>

<style lang="scss" scoped>
.update-status {
    display: flex;
    align-items: center;
    flex: 0 0 auto;
    inline-size: 34ch;
    padding: var(--app-statusbar-padding);
    border-top: 1px solid var(--ui-border);
    border-inline-start: 1px solid transparent;
    background: var(--app-status-bar-bg);
    font-size: var(--app-statusbar-font-size);
}

.update-status.is-visible {
    border-inline-start-color: var(--app-status-bar-divider);
}

.update-status-control {
    display: inline-flex;
    align-items: center;
    min-inline-size: 0;
    max-inline-size: 100%;
    gap: var(--app-statusbar-file-gap);
    height: var(--app-statusbar-action-size);
    padding-inline: var(--app-space-sm);
    border: 1px solid transparent;
    border-radius: var(--app-statusbar-folder-radius);
    background: transparent;
    color: var(--ui-text-dimmed);
    font-size: var(--app-statusbar-font-size);
    line-height: var(--app-line-height-snug);
    white-space: nowrap;
    outline: none;

    @include transition-properties($ease-standard, color, background-color, border-color);
}

.update-status-control:focus-visible {
    box-shadow: inset 0 0 0 1px var(--app-toolbar-focus-ring);
}

.update-status-control.is-actionable {
    cursor: pointer;
}

.update-status-control.is-actionable:hover {
    color: var(--ui-text);
    background: var(--app-status-folder-hover-bg);
    border-color: var(--app-status-folder-hover-border);
}

.update-status--ready .update-status-control {
    color: var(--ui-primary);
}

.update-status--failed .update-status-control {
    color: var(--ui-warning);
}

.update-status-icon {
    flex: 0 0 auto;
    width: var(--app-statusbar-folder-icon-size);
    height: var(--app-statusbar-folder-icon-size);
}

.update-status-label {
    @include app.truncate-single-line;
}

.update-status-percent {
    flex: 0 0 auto;
    inline-size: 4ch;
    font-variant-numeric: tabular-nums;
    text-align: end;
}

html.app-low-graphics .update-status-spinner {
    animation: none;
}

/* A phone keeps the icon, with the percentage while downloading. */
@media (width <= 640px) {
    .update-status {
        inline-size: 12ch;
    }

    .update-status-label {
        display: none;
    }
}
</style>
