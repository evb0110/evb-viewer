<template>
    <aside
        :ref="setPanelRef"
        class="agent-assistant-panel"
        :style="panelStyle"
        :aria-label="t('assistant.title')"
        @keydown.capture="handleAssistantCopyShortcut"
    >
        <div
            class="agent-assistant-resizer"
            :class="{ 'is-active': isResizing }"
            role="separator"
            aria-orientation="vertical"
            :aria-label="t('sidebar.resize')"
            @pointerdown.prevent="emit('resize-start', $event)"
        />
        <header class="agent-assistant-header">
            <AppIcon
                name="i-ph-chat-circle-dots"
                class="agent-assistant-symbol"
            />
            <AppTooltip
                :text="documentTitle || t('assistant.title')"
                usefulness="overflow"
                ><span class="agent-assistant-title">{{ documentTitle || t('assistant.title') }}</span></AppTooltip
            >
            <AppTooltip
                :text="t('assistant.newChat')"
                usefulness="no-text"
            >
                <AppButton
                    :aria-label="t('assistant.newChat')"
                    icon="i-ph-plus"
                    color="neutral"
                    variant="ghost"
                    size="xs"
                    :disabled="!scope || !!busyAction"
                    @click="reset"
                />
            </AppTooltip>
            <AppButton
                :aria-label="t('assistant.close')"
                icon="i-ph-x"
                color="neutral"
                variant="ghost"
                size="xs"
                @click="emit('close')"
            />
        </header>
        <AssistantProviderBanner
            :instance="instance"
            :busy="!!busyAction"
            @refresh="refresh(true)"
        />
        <DefinePresets>
            <div class="assistant-presets">
                <AppButton
                    v-for="preset in presets"
                    :key="preset.id"
                    class="assistant-preset"
                    :label="presetLabel(preset.id)"
                    :icon="preset.icon"
                    color="neutral"
                    variant="outline"
                    size="xs"
                    wrap-label
                    :disabled="!!providerDisabledReason || sending"
                    @click="sendPreset(preset.id)"
                />
            </div>
        </DefinePresets>
        <AssistantTimeline
            :session-key="sessionKey"
            :items="chat?.items ?? []"
            :turn="chat?.turn ?? null"
            :running="running"
            :has-document="!!scope"
            :document-name="documentTitle"
            :saved-scroll="scrollState"
            :copy-icon="copyMessageIcon"
            :copy-label="copyMessageTooltip"
            :copied-id="copiedMessageId"
            @copy="handleCopyMessageText"
            @preview="expandImage"
            @retry="retry"
            @change-model="composer?.openPicker()"
            @update:scroll="updateScrollState"
        >
            <template #empty><ReusePresets /></template>
        </AssistantTimeline>
        <div
            v-if="chat?.items.length"
            class="assistant-presets-footer"
            ><ReusePresets
        /></div>
        <AssistantComposer
            ref="composer"
            v-model="draft"
            :images="composerImages"
            :instances="state.instances"
            :selection="selection"
            :send-disabled-reason="sendDisabledReason"
            :running="running"
            :interrupting="interrupting || chat?.turn?.phase === 'interrupting'"
            :has-document="!!scope"
            :error="composerError"
            @select="selection = $event"
            @submit="send()"
            @interrupt="interrupt"
            @paste="handleComposerPaste"
            @remove-image="removeComposerImage"
            @preview="expandImage"
        />
        <Teleport to="body">
            <div
                v-if="expandedImage && expandedImageItem"
                class="assistant-image-overlay"
                role="dialog"
                aria-modal="true"
                :aria-label="t('assistant.expandedImagePreview')"
                tabindex="-1"
                @click.self="closeExpandedImage"
            >
                <AppButton
                    class="image-close"
                    :aria-label="t('assistant.closeImagePreview')"
                    icon="i-ph-x"
                    color="neutral"
                    @click="closeExpandedImage"
                />
                <AppButton
                    v-if="expandedImage.images.length > 1"
                    :aria-label="t('assistant.previousImage')"
                    icon="i-ph-caret-left"
                    color="neutral"
                    @click="navigateExpandedImage(-1)"
                />
                <figure
                    ><img
                        :src="expandedImageItem.src"
                        :alt="expandedImageItem.name"
                    /><figcaption>{{ expandedImageCaption }}</figcaption></figure
                >
                <AppButton
                    v-if="expandedImage.images.length > 1"
                    :aria-label="t('assistant.nextImage')"
                    icon="i-ph-caret-right"
                    color="neutral"
                    @click="navigateExpandedImage(1)"
                />
            </div>
        </Teleport>
    </aside>
</template>

<script setup lang="ts">
import type { ComponentPublicInstance } from 'vue';
import type { IAgentAssistantPanelControllerProps } from '@app/modules/agent-panel/composables/useAgentAssistantPanelController';
import { useAgentAssistantPanelController } from '@app/modules/agent-panel/composables/useAgentAssistantPanelController';
import { useAssistantPanelClipboard } from '@app/modules/agent-panel/composables/useAssistantPanelClipboard';
import AssistantProviderBanner from '@app/modules/agent-panel/components/AssistantProviderBanner.vue';
import AssistantTimeline from '@app/modules/agent-panel/components/AssistantTimeline.vue';
import AssistantComposer from '@app/modules/agent-panel/components/AssistantComposer.vue';
import { createReusableTemplate } from '@vueuse/core';
const props = defineProps<IAgentAssistantPanelControllerProps>();
const emit = defineEmits<{
    close: [];
    'resize-start': [event: PointerEvent];
}>();
const {
    t,
    state,
    scope,
    documentTitle,
    sessionKey,
    selection,
    instance,
    chat,
    draft,
    composerImages,
    composerError,
    busyAction,
    sending,
    interrupting,
    running,
    providerDisabledReason,
    sendDisabledReason,
    scrollState,
    updateScrollState,
    refresh,
    send,
    retry,
    interrupt,
    reset,
    presetLabel,
    sendPreset,
    presets,
    closeExpandedImage,
    expandImage,
    expandedImage,
    expandedImageItem,
    expandedImageCaption,
    handleComposerPaste,
    navigateExpandedImage,
    removeComposerImage,
} = useAgentAssistantPanelController(props);
const { panelRef, copiedMessageId, copyMessageIcon, copyMessageTooltip, handleCopyMessageText, handleAssistantCopyShortcut } =
    useAssistantPanelClipboard({ t });
function setPanelRef(element: Element | ComponentPublicInstance | null) {
    panelRef.value = element instanceof HTMLElement ? element : null;
}
// Presets render once, as icon chips, in the empty state and above the composer alike.
const [DefinePresets, ReusePresets] = createReusableTemplate();
const composer = useTemplateRef<{ openPicker: () => void }>('composer');
const panelStyle = computed(() => ({
    '--assistant-panel-width': props.width ? `${props.width}px` : undefined,
}));
</script>

<style scoped>
.agent-assistant-panel {
    position: relative;
    display: flex;
    flex: 0 0 auto;
    flex-direction: column;
    width: var(--assistant-panel-width, var(--app-assistant-panel-default-width));
    min-width: 0;
    height: 100%;
    border-inline-start: 1px solid var(--app-border);
    background: var(--app-sidebar-bg, var(--app-bg));
}

.agent-assistant-resizer {
    position: absolute;
    inset: 0 auto 0 0;
    z-index: var(--app-z-local-raised);
    width: var(--app-space-sm);
    cursor: col-resize;
    touch-action: none;
}

.agent-assistant-resizer:hover,
.agent-assistant-resizer.is-active {
    background: var(--app-primary);
}

.agent-assistant-header {
    display: flex;
    align-items: center;
    gap: var(--app-space-3xl);
    min-width: 0;
    padding: var(--app-space-3xl) var(--app-space-9xl);
    border-bottom: 1px solid var(--app-border);
}

.agent-assistant-symbol {
    flex: none;
    color: var(--app-primary);
}

.agent-assistant-title {
    min-width: 0;
    flex: 1;
    color: var(--app-text);
    font-size: var(--app-text-size-body);
    font-weight: var(--app-font-weight-semibold);
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
}

.assistant-presets {
    display: flex;
    flex-wrap: wrap;
    justify-content: center;
    gap: var(--app-space-sm);
}

.assistant-preset {
    text-align: start;
}

.assistant-presets-footer {
    padding: var(--app-space-lg) var(--app-space-9xl) 0;
}

.assistant-image-overlay {
    position: fixed;
    inset: 0;
    z-index: var(--app-assistant-image-preview-z-index);
    display: flex;
    align-items: center;
    justify-content: center;
    gap: var(--app-space-9xl);
    padding: var(--app-assistant-image-preview-padding);
    background: var(--app-assistant-image-overlay-bg);
}

.assistant-image-overlay figure {
    min-width: 0;
    max-width: var(--app-assistant-image-preview-max-width);
}

/* A portrait image narrower than its caption sits centred above it. */
.assistant-image-overlay img {
    display: block;
    max-width: 100%;
    margin-inline: auto;
    max-height: var(--app-assistant-image-preview-image-max-height);
    object-fit: contain;
}

.assistant-image-overlay figcaption {
    color: var(--app-assistant-image-overlay-text);
    text-align: center;
    overflow-wrap: anywhere;
}

.image-close {
    position: absolute;
    top: var(--app-space-9xl);
    right: var(--app-space-9xl);
}
</style>
