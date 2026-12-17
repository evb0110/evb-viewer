<template>
    <DefineHelpContent>
        <div
            class="ocr-setting-help-scroll"
            :class="{ 'is-popover app-floating-scroll-region app-scrollbar': usesPopover && !isCompactViewport }"
            :role="usesPopover ? 'region' : undefined"
            :aria-label="usesPopover ? triggerLabel : undefined"
            :tabindex="usesPopover ? 0 : undefined"
        >
            <dl class="ocr-setting-help-options">
                <div
                    v-for="option in options"
                    :key="option.id"
                    class="ocr-setting-help-option"
                >
                    <dt class="ocr-setting-help-term">{{ option.label }}</dt>
                    <dd class="app-inspector-note ocr-setting-help-description">{{ option.description }}</dd>
                </div>
            </dl>
        </div>
    </DefineHelpContent>
    <details
        v-if="isCompactViewport"
        class="ocr-setting-help-inline"
    >
        <summary :aria-label="triggerLabel"><AppIcon name="i-ph-info" /></summary>
        <ReuseHelpContent />
    </details>
    <AppPopover
        v-else-if="usesPopover"
        :content="popoverContent"
        content-class="ocr-setting-help-popover"
    >
        <AppButton
            v-bind="triggerProps"
            class="ocr-setting-help-trigger is-touch"
            :aria-label="triggerLabel"
        />
        <template #content><ReuseHelpContent /></template>
    </AppPopover>
    <AppTooltip
        v-else
        usefulness="always"
        :delay-duration="150"
        class="ocr-setting-help"
    >
        <AppButton
            v-bind="triggerProps"
            class="ocr-setting-help-trigger"
            :aria-label="triggerLabel"
            @click.stop.prevent
        />
        <template #content><ReuseHelpContent /></template>
    </AppTooltip>
</template>

<script setup lang="ts">
import { createReusableTemplate, useMediaQuery } from '@vueuse/core';
import { useCompactViewport } from '@app/composables/useCompactViewport';

interface IOcrSettingHelpOption {
    id: string;
    label: string;
    description: string;
}

interface IProps {
    triggerLabel: string;
    options: IOcrSettingHelpOption[];
}

const { triggerLabel, options } = defineProps<IProps>();
const { isCompactViewport } = useCompactViewport();
const isTouch = useMediaQuery('(pointer: coarse)');
const usesPopover = computed(() => isCompactViewport.value || isTouch.value);
const popoverContent = computed(() => ({ side: 'bottom' as const, align: 'center' as const, 'aria-label': triggerLabel }));
const [DefineHelpContent, ReuseHelpContent] = createReusableTemplate();
const triggerProps = {
    type: 'button',
    color: 'neutral',
    variant: 'ghost',
    size: 'xs',
    square: true,
    icon: 'i-ph-info',
} as const;
</script>

<style scoped>
.ocr-setting-help-trigger :deep([data-slot='leadingIcon']) {
    width: var(--app-icon-size-xs);
    height: var(--app-icon-size-xs);
}

.ocr-setting-help-inline summary {
    display: flex;
    align-items: center;
    justify-content: center;
    min-inline-size: var(--app-compact-touch-target);
    min-block-size: var(--app-compact-touch-target);
    cursor: pointer;
}

.ocr-setting-help-trigger {
    color: var(--app-text-muted);
}

.ocr-setting-help-trigger.is-touch {
    min-inline-size: var(--app-compact-touch-target);
    min-block-size: var(--app-compact-touch-target);
    justify-content: center;
}

.ocr-setting-help-trigger:hover,
.ocr-setting-help-trigger:focus-visible {
    color: var(--app-text-highlighted);
}

:global(.ocr-setting-help-popover) {
    max-inline-size: min(24rem, var(--reka-popover-content-available-width, var(--app-overlay-viewport-width)));
}

.ocr-setting-help-scroll {
    max-inline-size: min(24rem, var(--reka-popover-content-available-width, var(--app-overlay-viewport-width)));
    overflow-wrap: anywhere;
}

.ocr-setting-help-scroll.is-popover {
    padding: var(--app-space-3xl);
}

.ocr-setting-help-scroll:focus-visible {
    outline: none;
    box-shadow: inset 0 0 0 var(--app-hairline-height) var(--app-toolbar-focus-ring);

    @media (forced-colors: active) {
        outline: 2px solid Highlight;
        outline-offset: -2px;
    }
}

.ocr-setting-help-options {
    display: flex;
    flex-direction: column;
    gap: var(--app-space-3xl);
    text-transform: none;
    letter-spacing: normal;
}

.ocr-setting-help-option {
    display: flex;
    flex-direction: column;
    gap: calc(var(--app-space-3xs) / 2);
}

.ocr-setting-help-term {
    font-size: var(--app-text-size-kicker);
    font-weight: var(--app-font-weight-semibold);
    color: var(--app-text-highlighted);
}

.ocr-setting-help-description {
    margin: 0;
}
</style>
