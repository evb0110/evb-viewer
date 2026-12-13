<template>
    <UModal
        v-model:open="open"
        :title="t('mobile.annotate')"
        :ui="{ content: 'top-auto bottom-0 translate-y-0 w-full max-w-lg rounded-b-none' }"
    >
        <template #body>
            <div class="compact-tool-grid">
                <button
                    v-for="{ tool, label, icon } in COMPACT_ANNOTATION_TOOLS"
                    :key="tool"
                    type="button"
                    :aria-label="t(label)"
                    :aria-pressed="activeTool === tool"
                    @click="emit('select', tool)"
                >
                    <UIcon :name="icon" />
                    <span>{{ t(label) }}</span>
                </button>
            </div>
        </template>
    </UModal>
</template>

<script setup lang="ts">
import { COMPACT_ANNOTATION_TOOLS } from '@app/modules/workspace-shell/composables/compactAnnotationTools';
import type { TAnnotationTool } from '@app/types/annotations';

const open = defineModel<boolean>('open', { required: true });
const { activeTool } = defineProps<{ activeTool: TAnnotationTool }>();
const emit = defineEmits<{ select: [tool: TAnnotationTool] }>();
const { t } = useTypedI18n();
</script>

<style lang="scss" scoped>
.compact-tool-grid {
    display: grid;
    grid-template-columns: repeat(6, minmax(0, 1fr));
    gap: var(--app-compact-modebar-gap);
    padding-block-end: env(safe-area-inset-bottom, 0);
}

.compact-tool-grid button {
    display: flex;
    flex-direction: column;
    align-items: center;
    justify-content: center;
    min-block-size: var(--app-compact-sheet-tool-size);
    border-radius: var(--app-radius-sm);
    font-size: var(--app-text-size-caption);
    overflow-wrap: anywhere;
}

.compact-tool-grid button > span:first-child {
    font-size: var(--app-compact-topbar-icon-size);
}

.compact-tool-grid button[aria-pressed='true'] {
    background: var(--app-choice-selected-bg);
}

.compact-tool-grid button:focus-visible {
    @include app.focus-ring-inset;
}
/* stylelint-disable-next-line media-feature-range-notation -- Support Safari versions without media range syntax. */
@media (max-width: 339px) {
    .compact-tool-grid {
        grid-template-columns: repeat(4, minmax(0, 1fr));
    }
}
</style>
