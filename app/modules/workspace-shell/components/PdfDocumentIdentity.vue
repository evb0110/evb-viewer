<template>
    <!-- A label, as on Android's top app bar: More tools (⋮) is the one way into the
         document's commands and starts with its full name and details. -->
    <div
        v-if="hasDocument"
        class="compact-document-identity"
    >
        <AppTooltip
            :text="title"
            usefulness="overflow"
        >
            <span class="compact-document-name">{{ title }}</span>
        </AppTooltip>
        <span
            v-if="hasSaveStatus"
            class="compact-save-status"
            aria-hidden="true"
        >
            <AppIcon
                v-if="saveState === 'failed'"
                name="i-ph-warning-circle"
                class="pdf-document-identity-error"
            />
            <AppSpinner
                v-else-if="saveState === 'saving'"
                size="xs"
            />
            <span
                v-else
                class="compact-save-dot"
            />
        </span>
        <span
            v-if="hasSaveStatus"
            class="app-visually-hidden"
            >{{ saveLabel }}</span
        >
    </div>
    <span
        v-else
        class="compact-document-identity"
        >{{ t('emptyState.start') }}</span
    >
</template>

<script setup lang="ts">
import AppSpinner from '@app/components/AppSpinner.vue';
import type { TSaveDotState } from '@app/types/workspaceExpose';

const { title, hasDocument, saveState, saveLabel } = defineProps<{
    title: string;
    hasDocument: boolean;
    saveState: TSaveDotState;
    saveLabel: string;
}>();
const { t } = useTypedI18n();
const hasSaveStatus = computed(() => saveState !== 'idle' && saveState !== 'clean');
</script>

<style scoped>
.pdf-document-identity-error {
    color: var(--app-error);
}

.compact-document-identity {
    display: none;
}

/* stylelint-disable-next-line media-feature-range-notation -- Support Safari versions without media range syntax. */
@media (max-width: 640px), (pointer: coarse) and (max-height: 500px) {
    html[data-shell-runtime='browser'] .compact-document-identity {
        display: flex;
        flex: 1;
        container: compact-identity / inline-size;
        align-items: center;
        min-inline-size: 0;
        gap: var(--app-compact-modebar-gap);
        padding-inline: var(--app-compact-topbar-padding-inline);
        font-weight: var(--app-font-weight-semibold);
    }
}

/* A label, not a headline: Android text zoom would double a title-sized name
   beside fixed icons. Undo the zoom, then grow with the icons up to the chrome cap,
   and give long names a second line instead of cutting their middle. */
.compact-document-name {
    display: -webkit-box;
    min-inline-size: 0;
    overflow: hidden;
    font-size: calc(var(--app-text-size-body) * var(--app-chrome-zoom) / var(--app-text-zoom, 1));
    line-height: 1.2;
    text-align: start;
    overflow-wrap: anywhere;
    -webkit-box-orient: vertical;
    -webkit-line-clamp: 2;
    line-clamp: 2;
}

.compact-save-status {
    display: inline-flex;
    flex-shrink: 0;
}

.compact-save-dot {
    inline-size: var(--app-compact-save-dot-size);
    block-size: var(--app-compact-save-dot-size);
    border-radius: 50%;
    background: var(--app-primary);
}
</style>
