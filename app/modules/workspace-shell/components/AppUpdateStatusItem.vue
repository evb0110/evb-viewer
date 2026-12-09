<template>
    <div
        v-if="status.phase !== 'unsupported'"
        class="update-status"
        :class="[
            presentation.kind ? ['is-visible', `update-status--${presentation.kind}`] : null,
            {'has-version': presentation.kind === null && Boolean(versionLabel)},
        ]"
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
            v-else-if="versionLabel"
            key="version"
            :text="versionTooltip"
            usefulness="auto"
            :delay-duration="400"
        >
            <span class="update-status-version">{{ versionLabel }}</span>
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
import type {IAppUpdateStatus} from '@contracts/updatesPlatformFeature';
import {resolveUpdateStatusPresentation} from '@app/modules/workspace-shell/updateStatusPresentation';

const {status, appVersion} = defineProps<{
    status: IAppUpdateStatus;
    appVersion: string;
}>();

const emit = defineEmits<{
    download: [];
    openReady: [];
}>();

const {t, locale} = useTypedI18n();
const focusTarget = useTemplateRef<HTMLElement>('focusTarget');
const presentation = computed(() => resolveUpdateStatusPresentation(status, t, locale));
const normalizedAppVersion = computed(() => appVersion.trim());
const versionLabel = computed(() => (normalizedAppVersion.value ? `v${normalizedAppVersion.value}` : ''));
const versionTooltip = computed(() => (normalizedAppVersion.value ? t('about.version', {version: normalizedAppVersion.value}) : ''));

function handleClick() {
    if (presentation.value.kind === 'ready') {
        emit('openReady');
    } else if (presentation.value.kind === 'available' || presentation.value.kind === 'failed') {
        emit('download');
    }
}

// Keep keyboard focus on the status control when it swaps between the
// non-interactive progress span and the actionable Available / Restart / Retry button.
watch(
    () => presentation.value.kind,
    (nextKind, previousKind) => {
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
    },
);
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

.update-status.is-visible,
.update-status.has-version {
    border-inline-start-color: var(--app-status-bar-divider);
}

.update-status-version {
    min-inline-size: 0;
    max-inline-size: 100%;
    padding-inline: var(--app-space-sm);
    border: 1px solid transparent;
    color: var(--ui-text-dimmed);
    font-variant-numeric: tabular-nums;
    line-height: var(--app-line-height-snug);

    @include app.truncate-single-line;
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

.update-status--available .update-status-control,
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

    .update-status:not(.is-visible) {
        border-inline-start-color: transparent;
    }

    .update-status-label,
    .update-status-version {
        display: none;
    }
}
</style>
