<template>
    <UModal
        v-model:open="open"
        :title="t('mobile.annotate')"
        :fullscreen="isCompactViewport"
        :transition="!isCompactViewport"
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
const { isCompactViewport } = useCompactViewport();
</script>

<style lang="scss" scoped>
.compact-tool-grid {
    display: grid;
    grid-template-columns: repeat(auto-fit, minmax(min(100%, 5.5rem), 1fr));
    gap: var(--app-compact-modebar-gap);
    padding-block-end: env(safe-area-inset-bottom, 0);
}

.compact-tool-grid button {
    display: flex;
    flex-direction: column;
    align-items: center;
    justify-content: flex-start;
    gap: var(--app-space-sm);
    min-inline-size: var(--app-compact-touch-target);
    min-block-size: var(--app-compact-sheet-tool-size);
    padding-block: var(--app-space-sm);
    border-radius: var(--app-radius-sm);
    font-size: var(--app-text-size-caption);
    overflow-wrap: anywhere;
    hyphens: auto;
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
</style>
