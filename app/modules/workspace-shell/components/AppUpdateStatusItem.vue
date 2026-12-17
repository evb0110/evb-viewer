<template>
    <div
        v-if="status.phase !== 'unsupported'"
        class="update-status"
        :class="presentation.kind ? ['is-visible', `update-status--${presentation.kind}`] : null"
    >
        <AppTooltip
            v-if="presentation.kind !== null"
            key="status"
            :text="presentation.tooltip"
            :usefulness="presentation.tooltip === presentation.label ? 'auto' : 'always'"
            :delay-duration="400"
        >
            <button
                v-if="presentation.actionable"
                ref="focusTarget"
                type="button"
                class="update-status-control is-actionable"
                :aria-label="presentation.tooltip"
                @click="handleClick"
            >
                <UIcon
                    :name="presentation.icon"
                    class="update-status-icon"
                    aria-hidden="true"
                />
                <span class="update-status-label">{{ presentation.label }}</span>
            </button>
            <span
                v-else
                ref="focusTarget"
                class="update-status-control"
                tabindex="-1"
            >
                <UIcon
                    :name="presentation.icon"
                    class="update-status-icon update-status-spinner animate-spin motion-reduce:animate-none"
                    aria-hidden="true"
                />
                <span class="update-status-label">{{ presentation.label }}</span>
                <span
                    v-if="presentation.downloadPercent"
                    class="update-status-percent"
                    >{{ presentation.downloadPercent }}</span
                >
            </span>
        </AppTooltip>
        <AppTooltip
            v-else
            key="check"
            :text="checkForUpdatesLabel"
            usefulness="always"
            :delay-duration="400"
            :content="{ align: 'end' }"
        >
            <button
                ref="focusTarget"
                type="button"
                class="update-status-control update-status-check-button is-actionable"
                :aria-label="checkForUpdatesLabel"
                :aria-description="versionDescription"
                @click="handleCheckClick"
            >
                <span
                    v-if="versionLabel"
                    class="update-status-version"
                    >{{ versionLabel }}</span
                >
                <UIcon
                    name="i-ph-arrows-clockwise"
                    class="update-status-icon"
                    aria-hidden="true"
                />
            </button>
        </AppTooltip>
        <!-- Announces stage changes, never each progress tick. -->
        <span
            class="sr-only"
            role="status"
            >{{ presentation.announcement }}</span
        >
    </div>
</template>

<script setup lang="ts">
import type { IAppUpdateStatus } from '@contracts/updatesPlatformFeature';
import { resolveRendererAppVersion } from '@app/utils/appVersion';
import { resolveUpdateStatusPresentation } from '@app/modules/workspace-shell/updateStatusPresentation';

const { status, appVersion = resolveRendererAppVersion() } = defineProps<{
    status: IAppUpdateStatus;
    appVersion?: string;
}>();

const emit = defineEmits<{
    check: [];
    download: [];
    openReady: [];
}>();

const { t, locale } = useTypedI18n();
const focusTarget = useTemplateRef<HTMLElement>('focusTarget');
const presentation = computed(() => resolveUpdateStatusPresentation(status, t, locale));
const normalizedAppVersion = computed(() => appVersion.trim());
const versionLabel = computed(() => (normalizedAppVersion.value ? `v${normalizedAppVersion.value}` : ''));
const versionDescription = computed(() =>
    normalizedAppVersion.value ? t('about.version', { version: normalizedAppVersion.value }) : undefined,
);
const checkForUpdatesLabel = computed(() => t('settings.checkForUpdates'));

function handleCheckClick() {
    emit('check');
}

function handleClick() {
    if (presentation.value.kind === 'ready') {
        emit('openReady');
    } else if (presentation.value.kind === 'available' || presentation.value.kind === 'failed') {
        emit('download');
    }
}

// Keep keyboard focus on the status control when it swaps between the
// idle check button, non-interactive progress span, and actionable status button.
watch(
    () => presentation.value.kind,
    () => {
        const previousTarget = focusTarget.value;
        if (previousTarget === null || typeof document === 'undefined' || !previousTarget.contains(document.activeElement)) {
            return;
        }
        void nextTick(() => {
            const active = document.activeElement;
            const focusStillAvailable = active === null || active === document.body || previousTarget.contains(active);
            if (focusStillAvailable && focusTarget.value && focusTarget.value !== previousTarget) {
                focusTarget.value.focus();
            }
        });
    },
);
</script>

<style scoped>
.update-status {
    display: flex;
    align-items: center;
    flex: 0 0 auto;

    /* Reserve progress text without moving the document metrics when a check starts. */
    inline-size: 29ch;
    justify-content: flex-end;
    padding-inline-end: var(--app-statusbar-gap);
    border-top: 1px solid var(--ui-border);
    background: var(--app-status-bar-bg);
    font-size: var(--app-statusbar-font-size);
}

.update-status-control {
    display: inline-flex;
    align-items: center;
    min-inline-size: 0;
    max-inline-size: 100%;
    gap: var(--app-statusbar-file-gap);
    height: var(--app-control-height-xs);
    padding-inline: var(--app-space-sm);
    border: 1px solid transparent;
    border-radius: var(--app-radius-sm);
    background: transparent;
    color: var(--ui-text-dimmed);
    font-size: var(--app-statusbar-font-size);
    line-height: var(--app-line-height-snug);
    white-space: nowrap;
    outline: none;
    transition:
        color var(--app-transition-standard),
        background-color var(--app-transition-standard),
        border-color var(--app-transition-standard);
}

.update-status-control:focus-visible {
    outline: none;
    box-shadow: inset 0 0 0 var(--app-hairline-height) var(--app-toolbar-focus-ring);

    @media (forced-colors: active) {
        outline: 2px solid Highlight;
        outline-offset: -2px;
    }
}

.update-status-check-button {
    padding-inline: var(--app-space-3xl);
    background: var(--app-status-folder-hover-bg);
    font-variant-numeric: tabular-nums;
}

.update-status-control.is-actionable {
    cursor: pointer;
}

.update-status-control.is-actionable:hover {
    color: var(--ui-text);
    background: var(--app-status-folder-hover-bg);
    border-color: var(--app-status-folder-hover-border);
}

.update-status--available .update-status-control,
.update-status--ready .update-status-control {
    color: var(--ui-primary);
}

.update-status--failed .update-status-control {
    color: var(--ui-warning);
}

.update-status-icon {
    flex: 0 0 auto;
    width: var(--app-icon-size-sm);
    height: var(--app-icon-size-sm);
}

.update-status-version,
.update-status-label {
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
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

    .update-status-label,
    .update-status-version {
        display: none;
    }
}
</style>
