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
        >
            <span class="compact-name-start">{{ name.start }}</span><span class="compact-name-end"
                ><span>{{ name.end }}</span></span
            >
        </span>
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
import { truncateMiddleFileName } from '@app/utils/truncateMiddleFileName';

const { title, hasDocument, saveState, saveLabel } = defineProps<{
    title: string;
    hasDocument: boolean;
    saveState: TSaveDotState;
    saveLabel: string;
}>();
const emit = defineEmits<{ open: [] }>();
const { t } = useTypedI18n();
const name = computed(() => truncateMiddleFileName(title));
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

.compact-document-name {
    display: flex;
    min-inline-size: 0;
    overflow: hidden;
}

.compact-name-start {
    @include app.truncate-single-line;
}

.compact-name-end {
    flex-shrink: 0;
    white-space: nowrap;
}

@container compact-identity (max-width: 8rem) {
    .compact-document-name {
        display: block;

        @include app.truncate-single-line;
    }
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
