<template>
    <AppTooltip
        usefulness="always"
        :delay-duration="150"
        class="ocr-setting-help"
    >
        <UButton
            type="button"
            class="ocr-setting-help-trigger"
            color="neutral"
            variant="ghost"
            size="xs"
            square
            icon="i-ph-info"
            :ui="triggerUi"
            :aria-label="triggerLabel"
            @click.stop.prevent
        />

        <template #content>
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
        </template>
    </AppTooltip>
</template>

<script setup lang="ts">
interface IOcrSettingHelpOption {
    id: string;
    label: string;
    description: string;
}

interface IProps {
    triggerLabel: string;
    options: IOcrSettingHelpOption[];
}

const triggerUi = { leadingIcon: 'size-3.5' } as const;
const { triggerLabel, options } = defineProps<IProps>();
</script>

<style scoped>
.ocr-setting-help-trigger {
    color: var(--ui-text-muted);
}

.ocr-setting-help-trigger:hover,
.ocr-setting-help-trigger:focus-visible {
    color: var(--ui-text-highlighted);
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
