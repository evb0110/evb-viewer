<template>
    <div
        class="annotation-toolbar"
        role="group"
        :aria-label="t('annotations.annotations')"
    >
        <div class="tool-grid">
            <AppTooltip
                v-for="toolItem in toolItems"
                :key="toolItem.tool"
                :text="t(toolItem.label)"
                :delay-duration="400"
            >
                <button
                    type="button"
                    class="tool-button"
                    :class="{ 'is-active': tool === toolItem.tool }"
                    :data-tool="toolItem.tool"
                    :aria-label="t(toolItem.label)"
                    :aria-pressed="tool === toolItem.tool"
                    @click="setTool(toolItem.tool)"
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
import { ANNOTATION_MENU_TOOLS } from '@app/utils/annotationMenuTools';

const { t } = useTypedI18n();
const { tool } = defineProps<{ tool: TAnnotationTool }>();
const emit = defineEmits<{ 'set-tool': [tool: TAnnotationTool] }>();

const toolItems = [
    { tool: 'select', label: 'annotations.select', icon: 'i-ph-cursor' },
    ...ANNOTATION_MENU_TOOLS,
] as const satisfies readonly { readonly tool: TAnnotationTool; readonly label: string; readonly icon: string }[];

function setTool(toolId: TAnnotationTool) {
    emit('set-tool', tool === toolId ? 'select' : toolId);
}
</script>

<style scoped>
.annotation-toolbar {
    container-type: inline-size;
}

.tool-grid {
    display: grid;
    grid-template-columns: repeat(6, minmax(0, 1fr));
    gap: var(--app-space-sm);
}

.tool-button {
    position: relative;
    display: inline-flex;
    align-items: center;
    justify-content: center;
    border: 1px solid transparent;
    border-radius: var(--app-control-radius);
    background: transparent;
    color: var(--app-text);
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
    outline-offset: calc(-1 * var(--app-hairline-height));
}

.tool-button:hover {
    background: var(--app-sidebar-control-hover-bg);
    color: var(--app-text);
}

.tool-button.is-active {
    border-color: var(--app-control-active-border);
    background: var(--app-control-active-bg);
    color: var(--app-primary);
}

.tool-button-icon {
    width: var(--app-space-14xl);
    height: var(--app-space-14xl);
}

@container (max-width: 12rem) {
    .tool-grid {
        grid-template-columns: repeat(4, minmax(0, 1fr));
    }
}

@media (pointer: coarse) {
    /* Keep the twelve tools in complete rows at touch sizes. */
    @container (max-width: max(308px, 19.25rem)) {
        .tool-grid {
            grid-template-columns: repeat(4, minmax(0, 1fr));
        }
    }

    @container (max-width: max(204px, 12.75rem)) {
        .tool-grid {
            grid-template-columns: repeat(3, minmax(0, 1fr));
        }
    }

    .tool-button {
        min-height: var(--app-compact-touch-target);
    }
}

@media (forced-colors: active) {
    .tool-button.is-active::after {
        content: '';
        position: absolute;
        inset-inline: var(--app-space-3xl);
        inset-block-end: var(--app-space-sm);
        border-block-end: var(--app-drop-indicator-height) solid currentcolor;
    }
}
</style>
