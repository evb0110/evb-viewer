<template>
    <button
        v-if="hasDocument"
        type="button"
        class="compact-document-identity compact-document-button"
        :aria-label="title"
        :aria-describedby="hasSaveStatus ? saveDescriptionId : undefined"
        aria-haspopup="menu"
        @click="emit('open')"
    >
        <span
            class="compact-document-name"
            aria-hidden="true"
            >{{ title }}</span
        >
        <UIcon
            name="i-ph-caret-down"
            class="compact-document-caret"
            aria-hidden="true"
        />
        <span
            v-if="hasSaveStatus"
            class="compact-save-status"
            aria-hidden="true"
        >
            <UIcon
                v-if="saveState === 'failed'"
                name="i-ph-warning-circle"
                class="text-error"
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
            :id="saveDescriptionId"
            class="sr-only"
            >{{ saveLabel }}</span
        >
    </button>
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
const emit = defineEmits<{ open: [] }>();
const { t } = useTypedI18n();
const hasSaveStatus = computed(() => saveState !== 'idle' && saveState !== 'clean');
const saveDescriptionId = useId();
</script>

<style lang="scss" scoped>
.compact-document-identity {
    display: none;

    @include app.compact-browser {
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

.compact-document-button:focus-visible {
    @include app.focus-ring-inset;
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

.compact-document-caret {
    flex: none;
    inline-size: calc(var(--app-icon-size-sm) * var(--app-chrome-zoom));
    block-size: calc(var(--app-icon-size-sm) * var(--app-chrome-zoom));
    color: var(--ui-text-muted);
}

.compact-save-status {
    display: inline-flex;
    flex-shrink: 0;
}

.compact-save-dot {
    inline-size: var(--app-compact-save-dot-size);
    block-size: var(--app-compact-save-dot-size);
    border-radius: 50%;
    background: var(--ui-primary);
}
</style>
