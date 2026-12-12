<template>
    <fieldset class="settings-section flex flex-col gap-2.5">
        <legend class="settings-section-title">{{ t('settings.performance') }}</legend>
        <p class="settings-field-hint">{{ t('settings.performanceDescription') }}</p>

        <UFormField
            :label="t('settings.performanceMode')"
            :help="t('settings.performanceModeDescription')"
            :ui="settingsFormFieldUi"
        >
            <USelectMenu
                :model-value="settings.performanceMode"
                :items="performanceModeItems"
                value-key="value"
                icon="i-ph-gauge"
                :search-input="false"
                @update:model-value="emit('update:performance-mode', $event)"
            />
        </UFormField>

        <!-- A persistent status line: the notice fills it instead of pushing later cards down. -->
        <div
            class="settings-performance-status"
            role="status"
            aria-live="polite"
        >
            <p
                v-if="showRestartNotice"
                class="settings-performance-restart-notice"
            >
                <UIcon
                    name="i-ph-arrows-clockwise"
                    class="settings-performance-restart-icon"
                />
                <span>{{ t('settings.performanceRestartNotice') }}</span>
            </p>
        </div>
    </fieldset>
</template>

<script setup lang="ts">
import type { ISettingsData } from '@contracts/shared';
import type { TPerformanceMode } from '@contracts/hostResourceProfile';
import { getPerformanceProfile } from '@app/utils/performanceProfile';

const PERFORMANCE_MODE_OPTION_DEFINITIONS = [
    {
        value: 'auto',
        labelKey: 'settings.performanceModeAuto',
    },
    {
        value: 'low',
        labelKey: 'settings.performanceModeLow',
    },
    {
        value: 'medium',
        labelKey: 'settings.performanceModeMedium',
    },
    {
        value: 'high',
        labelKey: 'settings.performanceModeHigh',
    },
] as const satisfies ReadonlyArray<{
    value: TPerformanceMode;
    labelKey: string;
}>;

const { settings } = defineProps<{ settings: ISettingsData }>();

const emit = defineEmits<{ 'update:performance-mode': [value: string | { value: string }] }>();

const { t } = useTypedI18n();

const showRestartNotice = computed(() => settings.performanceMode !== getPerformanceProfile().performanceMode);

const settingsFormFieldUi = {
    label: 'settings-field-label',
    help: 'settings-field-hint mt-1',
};

const performanceModeItems = computed(() =>
    PERFORMANCE_MODE_OPTION_DEFINITIONS.map((option) => ({
        value: option.value,
        label: t(option.labelKey),
    })),
);
</script>

<style lang="scss" scoped>
.settings-performance-status {
    min-block-size: calc(var(--app-line-height-text) * 1em);
    font-size: var(--app-text-size-kicker);
    line-height: var(--app-line-height-text);
}

.settings-performance-restart-notice {
    display: flex;
    align-items: center;
    gap: var(--app-space-sm);
    margin: 0;
    font-size: var(--app-text-size-kicker);
    line-height: var(--app-line-height-text);
    color: var(--ui-warning);
}

.settings-performance-restart-icon {
    flex-shrink: 0;
}
</style>
