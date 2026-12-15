<template>
    <component
        :is="helpSurface"
        v-bind="surfaceProps"
        class="ocr-setting-help"
    >
        <UButton
            type="button"
            class="ocr-setting-help-trigger"
            :class="{ 'is-touch': usesPopover }"
            color="neutral"
            variant="ghost"
            size="xs"
            square
            icon="i-ph-info"
            :ui="triggerUi"
            :aria-label="triggerLabel"
            @click.stop
        />

        <template #content>
            <div
                class="ocr-setting-help-scroll app-floating-scroll-region app-scrollbar"
                :class="{ 'is-popover': usesPopover }"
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
        </template>
    </component>
</template>

<script setup lang="ts">
import { UPopover } from '#components';
import { useMediaQuery } from '@vueuse/core';
import AppTooltip from '@app/components/AppTooltip.vue';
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
const helpSurface = computed(() => (usesPopover.value ? UPopover : AppTooltip));
const surfaceProps = computed(() =>
    usesPopover.value
        ? { ui: { content: 'ocr-setting-help-popover' }, content: { 'aria-label': triggerLabel } }
        : { usefulness: 'always', delayDuration: 150 },
);
const triggerUi = { leadingIcon: 'size-3.5' } as const;
</script>

<style lang="scss" scoped>
.ocr-setting-help-trigger {
    color: var(--ui-text-muted);
}

.ocr-setting-help-trigger.is-touch {
    min-inline-size: var(--app-compact-touch-target);
    min-block-size: var(--app-compact-touch-target);
    justify-content: center;
}

.ocr-setting-help-trigger:hover,
.ocr-setting-help-trigger:focus-visible {
    color: var(--ui-text-highlighted);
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
    @include app.focus-ring-inset;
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
    color: var(--ui-text-highlighted);
}

.ocr-setting-help-description {
    margin: 0;
}
</style>
