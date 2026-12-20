<template>
    <fieldset class="settings-section">
        <legend class="settings-section-title app-inspector-title">{{ t('settings.penTablet') }}</legend>
        <div class="settings-pen-option">
            <AppSwitch
                id="settings-pen-tablet-mode"
                class="settings-control"
                :model-value="settings.penTabletMode === true"
                :label="t('annotations.penTabletMode')"
                :aria-describedby="modeHelpId"
                size="sm"
                @update:model-value="emit('update:pen-tablet-mode', $event === true)"
            />
            <p
                :id="modeHelpId"
                class="settings-field-hint app-inspector-note"
                >{{ t('annotations.penTabletModeDescription') }}</p
            >
        </div>
        <SettingsFormField :label="t('settings.penPressure')">
            <AppSelect
                class="settings-select-trigger"
                :model-value="settings.penPressure ?? 'normal'"
                :items="pressureItems"
                @update:model-value="emit('update:pen-pressure', $event)"
            />
        </SettingsFormField>
    </fieldset>
</template>

<script setup lang="ts">
import type { ISettingsData, TPenPressureResponse } from '@contracts/shared';
import SettingsFormField from './SettingsFormField.vue';

defineProps<{ settings: ISettingsData }>();
const emit = defineEmits<{
    'update:pen-tablet-mode': [value: boolean];
    'update:pen-pressure': [value: TPenPressureResponse];
}>();

const { t } = useTypedI18n();
const modeHelpId = useId();
const pressureItems = computed(
    () =>
        [
            { label: t('settings.penPressureOff'), value: 'off' },
            { label: t('settings.penPressureNormal'), value: 'normal' },
            { label: t('settings.penPressureStrong'), value: 'strong' },
        ] as const satisfies ReadonlyArray<{ readonly label: string; readonly value: TPenPressureResponse }>,
);
</script>

<style scoped>
.settings-pen-option {
    display: grid;
    gap: var(--app-space-xs);
}
</style>
