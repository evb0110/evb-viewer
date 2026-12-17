<template>
    <div
        class="annotation-toolbar"
        role="group"
        :aria-label="t('annotations.annotations')"
    >
        <div class="tool-grid">
            <AppTooltip
                v-for="toolItem in toolItems"
                :key="toolItem.id"
                :text="toolItem.label"
                :delay-duration="400"
            >
                <button
                    type="button"
                    class="tool-button"
                    :class="{ 'is-active': tool === toolItem.id }"
                    :data-tool="toolItem.id"
                    :aria-label="toolItem.label"
                    :aria-pressed="tool === toolItem.id"
                    @click="setTool(toolItem.id)"
                >
                    <AppIcon
                        :name="toolItem.icon"
                        class="tool-button-icon"
                    />
                </button>
            </AppTooltip>
        </div>
    </div>
</template>

<script setup lang="ts">
import type { TAnnotationTool } from '@app/types/annotations';

interface IToolItem {
    id: TAnnotationTool;
    label: string;
    icon: string;
}

interface IProps {
    tool: TAnnotationTool;
}

const { t } = useTypedI18n();

const { tool: toolProp } = defineProps<IProps>();

const emit = defineEmits<{ 'set-tool': [tool: TAnnotationTool] }>();

const tool = computed(() => toolProp);

const toolItems = computed<IToolItem[]>(() => [
    {
        id: 'select',
        label: t('annotations.select'),
        icon: 'i-ph-scan',
    },
    {
        id: 'draw',
        label: t('annotations.draw'),
        icon: 'i-ph-pen-nib',
    },
    {
        id: 'text',
        label: t('annotations.text'),
        icon: 'i-ph-text-t',
    },
    {
        id: 'note',
        label: t('annotations.stickyNoteLabel'),
        icon: 'i-ph-chat-circle-dots',
    },
    {
        id: 'highlight',
        label: t('annotations.highlight'),
        icon: 'i-ph-highlighter',
    },
    {
        id: 'underline',
        label: t('annotations.underline'),
        icon: 'i-ph-text-underline',
    },
    {
        id: 'strikethrough',
        label: t('annotations.strikethrough'),
        icon: 'i-ph-text-strikethrough',
    },
    {
        id: 'squiggly',
        label: t('annotations.squiggly'),
        icon: 'i-ph-waves',
    },
    {
        id: 'rectangle',
        label: t('annotations.rectangle'),
        icon: 'i-ph-square',
    },
    {
        id: 'circle',
        label: t('annotations.circle'),
        icon: 'i-ph-circle',
    },
    {
        id: 'line',
        label: t('annotations.line'),
        icon: 'i-ph-minus',
    },
    {
        id: 'arrow',
        label: t('annotations.arrow'),
        icon: 'i-ph-arrow-up-right',
    },
]);

function setTool(toolId: TAnnotationTool) {
    emit('set-tool', tool.value === toolId ? 'select' : toolId);
}
</script>

<style scoped>
.annotation-toolbar {
    display: block;
}

.tool-grid {
    display: grid;
    grid-template-columns: repeat(6, minmax(0, 1fr));
    gap: var(--app-sidebar-row-gap);
}

.tool-button {
    position: relative;
    display: inline-flex;
    align-items: center;
    justify-content: center;
    border: 1px solid transparent;
    border-radius: var(--app-radius-md);
    background: transparent;
    color: var(--app-text-muted);
    min-width: 0;
    width: 100%;
    height: var(--app-control-height-md);
    cursor: pointer;
    transition:
        background-color var(--app-transition-quick),
        border-color var(--app-transition-quick),
        color var(--app-transition-quick);
}

.tool-button:focus-visible {
    outline: 2px solid var(--app-toolbar-focus-ring);
    outline-offset: 2px;
}

.tool-button:hover {
    background: var(--app-sidebar-control-hover-bg);
    color: var(--app-text);
}

.tool-button.is-active {
    border-color: var(--app-control-active-border);
    background: var(--app-control-active-bg);
    color: var(--app-text);
}

.tool-button-icon {
    font-size: var(--app-text-size-control);
}
</style>
