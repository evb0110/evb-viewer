<template>
    <AppPopover
        v-model:open="open"
        :content="{ align: 'end' }"
    >
        <AppButton
            class="pane-split-trigger"
            data-pane-split
            icon="i-ph-square-split-horizontal"
            :aria-label="t('tabs.splitView')"
            :title="t('tabs.splitView')"
            :disabled="disabled"
            color="neutral"
            variant="ghost"
            size="sm"
        />
        <template #content>
            <div
                class="pane-split-menu"
                :inert="!open"
            >
                <div class="pane-split-heading">
                    <strong>{{ t('tabs.splitView') }}</strong>
                    <div
                        class="app-toolbar-group"
                        role="group"
                        :aria-label="t('tabs.splitView')"
                    >
                        <ToolbarButton
                            v-for="item in directions"
                            :key="item.side"
                            variant="segmented"
                            :icon="item.icon"
                            :tooltip="t(item.label)"
                            :active="side === item.side"
                            @click="side = item.side"
                        />
                    </div>
                </div>
                <AppButton
                    v-if="canLink"
                    data-split-view
                    icon="i-ph-copy"
                    :label="t('tabs.anotherView')"
                    color="neutral"
                    variant="ghost"
                    @click="choose({ kind: 'view', direction: side })"
                />
                <AppButton
                    data-split-file
                    icon="i-ph-folder-open"
                    :label="t('menu.openFile')"
                    color="neutral"
                    variant="ghost"
                    @click="choose({ kind: 'file', direction: side })"
                />
                <AppButton
                    data-split-board
                    icon="i-ph-chalkboard-simple"
                    :label="t('menu.newWhiteboard')"
                    color="neutral"
                    variant="ghost"
                    @click="choose({ kind: 'whiteboard', direction: side })"
                />
                <template v-if="otherTabs.length">
                    <div class="pane-split-label">{{ t('tabs.moveOpenTab') }}</div>
                    <AppButton
                        v-for="tab in otherTabs"
                        :key="tab.id"
                        :data-split-move="tab.id"
                        :label="tab.label"
                        :title="tab.title"
                        icon="i-ph-file-text"
                        color="neutral"
                        variant="ghost"
                        @click="choose({ kind: 'move', tabId: tab.id, direction: side })"
                    />
                </template>
                <div
                    v-if="canJoin"
                    class="pane-split-footer"
                >
                    <AppButton
                        data-join-panes
                        icon="i-ph-stack-plus"
                        :label="t('tabs.joinPanes')"
                        color="neutral"
                        variant="ghost"
                        @click="choose({ kind: 'join' })"
                    />
                </div>
            </div>
        </template>
    </AppPopover>
</template>

<script setup lang="ts">
import type { TPaneDirection } from '@contracts/editorPanes';
import type { ICompactTabRow } from '@app/types/tabs';
import type { TPaneAction } from '@app/modules/workspace-shell/composables/useAppShellDirectionalTabs';

const { tabs, canLink, canJoin, disabled } = defineProps<{
    tabs: readonly ICompactTabRow[];
    canLink: boolean;
    canJoin: boolean;
    disabled: boolean;
}>();
const emit = defineEmits<{ choose: [action: TPaneAction] }>();
const { t } = useTypedI18n();
const open = ref(false);
const side = ref<TPaneDirection>('right');
const otherTabs = computed(() => tabs.filter((tab) => !tab.isActive));
const directions = [
    { side: 'left', icon: 'i-ph-arrow-left', label: 'menu.splitEditorLeft' },
    { side: 'right', icon: 'i-ph-arrow-right', label: 'menu.splitEditorRight' },
    { side: 'up', icon: 'i-ph-arrow-up', label: 'menu.splitEditorUp' },
    { side: 'down', icon: 'i-ph-arrow-down', label: 'menu.splitEditorDown' },
] as const satisfies readonly { readonly side: TPaneDirection; readonly icon: string; readonly label: string }[];
function choose(action: TPaneAction) {
    open.value = false;
    emit('choose', action);
}
</script>

<style scoped>
.pane-split-trigger {
    flex: none;
    align-self: center;
    margin-inline-end: var(--app-space-sm);
    color: var(--app-text-dimmed);
    -webkit-app-region: no-drag;
}

.pane-split-trigger[aria-expanded='true'] {
    color: var(--app-primary);
    background: var(--app-chrome-subtle-hover);
}

.pane-split-menu {
    display: flex;
    flex-direction: column;
    width: min(var(--app-content-width-xs), var(--app-floating-panel-viewport-width));
    max-height: var(--reka-popover-content-available-height);
    overflow: auto;
    padding: var(--app-space-sm);
    gap: var(--app-space-3xs);
    font-size: var(--app-text-size-body-sm);
}

.pane-split-heading {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: var(--app-space-sm);
    padding-inline-start: var(--app-space-md);
    padding-block-end: var(--app-space-sm);
    border-block-end: var(--app-hairline-height) solid var(--app-border);
}

.pane-split-menu > .app-button,
.pane-split-footer > .app-button {
    justify-content: flex-start;
    width: 100%;
}

.pane-split-label,
.pane-split-footer {
    margin-block-start: var(--app-space-sm);
    padding-block-start: var(--app-space-sm);
    border-block-start: var(--app-hairline-height) solid var(--app-border);
}

.pane-split-label {
    color: var(--app-text-muted);
    padding-inline: var(--app-space-md);
}
</style>
