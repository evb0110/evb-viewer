<template>
    <div
        class="compact-mode-bar"
        :aria-label="t('toolbar.moreTools')"
        role="group"
    >
        <template v-if="mode === 'annotation'">
            <button
                type="button"
                aria-haspopup="dialog"
                :aria-label="toolLabel"
                @click="emit('tools')"
            >
                <AppIcon :name="toolIcon" />
                <AppTooltip
                    :text="toolLabel"
                    usefulness="overflow"
                >
                    <span class="compact-current-tool">{{ toolLabel }}</span>
                </AppTooltip>
                <AppIcon name="i-ph-caret-down" />
            </button>
            <button
                type="button"
                :aria-label="t('toolbar.undo')"
                :disabled="!canUndo"
                @click="emit('undo')"
                ><AppIcon name="i-ph-arrow-u-up-left"
            /></button>
            <button
                type="button"
                :aria-label="t('toolbar.redo')"
                :disabled="!canRedo"
                @click="emit('redo')"
                ><AppIcon name="i-ph-arrow-u-up-right"
            /></button>
            <button
                type="button"
                :aria-label="t('mobile.annotationStyle')"
                @click="emit('style')"
                ><AppIcon name="i-ph-sliders-horizontal"
            /></button>
        </template>
        <template v-else-if="mode === 'text-review'">
            <AppSegmentedControl
                :model-value="reviewPane"
                :group-label="t('textReview.title')"
                :items="reviewChoices"
                @update:model-value="selectReviewPane"
            />
        </template>
        <span v-else-if="mode === 'crop' || mode === 'capture'">{{ t(mode === 'crop' ? 'mobile.cropHint' : 'mobile.captureHint') }}</span>
        <button
            type="button"
            class="compact-mode-exit"
            @click="emit('exit')"
        >
            {{ t(mode === 'crop' || mode === 'capture' ? 'common.cancel' : 'mobile.modeDone') }}
        </button>
    </div>
</template>

<script setup lang="ts">
import AppSegmentedControl from '@app/components/AppSegmentedControl.vue';
import { COMPACT_ANNOTATION_TOOLS } from '@app/modules/workspace-shell/composables/compactAnnotationTools';
import type { TAnnotationTool } from '@app/types/annotations';
import type { TCompactMode } from '@app/modules/workspace-shell/composables/useCompactModeState';
const { tool } = defineProps<{
    mode: TCompactMode;
    tool: TAnnotationTool;
    canUndo: boolean;
    canRedo: boolean;
    reviewPane: 'page' | 'text';
}>();
const emit = defineEmits<{
    tools: [];
    style: [];
    undo: [];
    redo: [];
    exit: [];
    'update:review-pane': [pane: 'page' | 'text'];
}>();
const { t } = useTypedI18n();
const selectedTool = computed(() => COMPACT_ANNOTATION_TOOLS.find((entry) => entry.tool === tool));
const toolLabel = computed(() => t(selectedTool.value?.label ?? 'mobile.annotate'));
const toolIcon = computed(() => selectedTool.value?.icon ?? 'i-ph-pen-nib');
const reviewChoices = computed(() => [
    { value: 'page', label: t('mobile.viewPage') },
    { value: 'text', label: t('mobile.viewText') },
]);
function selectReviewPane(value: string) {
    if (value === 'page' || value === 'text') {
        emit('update:review-pane', value);
    }
}
</script>

<style scoped>
.compact-mode-bar {
    display: flex;
    flex-wrap: wrap;
    align-items: stretch;
    justify-content: center;
    gap: var(--app-compact-modebar-gap);
    min-block-size: var(--app-compact-modebar-height);
    padding-block: var(--app-space-sm);
    padding-inline: var(--app-compact-topbar-padding-inline);
    background: var(--app-toolbar-bg);
    border-block-start: var(--app-hairline-height) solid var(--app-toolbar-border);
    color: var(--app-text);
}

.compact-mode-bar > span {
    align-self: center;
    padding-inline: calc(var(--app-compact-page-inset) - var(--app-compact-topbar-padding-inline));
    text-align: center;
}

.compact-mode-bar button {
    display: inline-flex;
    align-items: center;
    justify-content: center;
    gap: var(--app-compact-modebar-gap);
    min-inline-size: var(--app-compact-touch-target);
    min-block-size: var(--app-compact-touch-target);
    padding-inline: var(--app-space-xs);
    white-space: normal;
    overflow-wrap: break-word;
    line-height: var(--app-line-height-text);
}

.compact-mode-bar button:focus-visible {
    outline: none;
    box-shadow: inset 0 0 0 var(--app-hairline-height) var(--app-toolbar-focus-ring);

    @media (forced-colors: active) {
        outline: 2px solid Highlight;
        outline-offset: -2px;
    }
}

.compact-mode-bar button:disabled {
    color: var(--app-text-muted);
}

.compact-mode-bar button[aria-pressed='true'] {
    background: var(--app-choice-selected-bg);
}

.compact-mode-exit {
    color: var(--app-primary);
    font-weight: var(--app-font-weight-semibold);
}

.compact-current-tool {
    max-inline-size: clamp(40px, 20vw, 110px);
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
}

.compact-mode-bar :deep(.app-segmented-option) {
    min-block-size: var(--app-compact-touch-target);
}
</style>
