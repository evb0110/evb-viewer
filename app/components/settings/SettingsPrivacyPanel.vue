<template>
    <fieldset class="settings-section">
        <legend class="settings-section-title app-inspector-title">{{ t('settings.privacy') }}</legend>

        <UFormField
            :help="t('settings.clientDiagnosticsDescription')"
            :ui="settingsFormFieldUi"
        >
            <USwitch
                :model-value="settings.clientDiagnosticsPreference === 'granted'"
                :label="t('settings.clientDiagnostics')"
                size="sm"
                :ui="settingsControlUi"
                @update:model-value="emit('update:client-diagnostics-preference', $event ? 'granted' : 'denied')"
            />
        </UFormField>

        <UFormField
            v-if="showUsageCount"
            :help="t('settings.usageCountDescription')"
            :ui="settingsFormFieldUi"
        >
            <USwitch
                :model-value="settings.usageCountEnabled"
                :label="t('settings.usageCount')"
                size="sm"
                :ui="settingsControlUi"
                @update:model-value="emit('update:usage-count-enabled', Boolean($event))"
            />
        </UFormField>

        <NuxtLink
            class="settings-privacy-link"
            to="/privacy"
        >
            {{ t('settings.clientDiagnosticsPrivacyNotice') }}
        </NuxtLink>
    </fieldset>
</template>

<script setup lang="ts">
import type { ISettingsData } from '@contracts/shared';
import type { TClientDiagnosticsPreference } from '@contracts/diagnostics/diagnosticsPreference';

defineProps<{
    settings: ISettingsData;
    showUsageCount?: boolean;
}>();

const emit = defineEmits<{
    'update:client-diagnostics-preference': [value: TClientDiagnosticsPreference];
    'update:usage-count-enabled': [value: boolean];
}>();

const { t } = useTypedI18n();
const settingsControlUi = { label: 'settings-control-label' } as const;
const settingsFormFieldUi = { help: 'settings-field-hint app-inspector-note mt-1' } as const;
</script>

<style scoped>
.settings-privacy-link {
    width: fit-content;
    color: var(--ui-text);
    font-size: var(--app-text-size-kicker);
    text-decoration: underline;
    text-decoration-color: var(--ui-border);
    text-underline-offset: 0.2em;
    transition:
        color var(--app-transition-fast),
        text-decoration-color var(--app-transition-fast);
}

.settings-privacy-link:hover {
    color: var(--ui-text-highlighted);
    text-decoration-color: currentcolor;
}

.settings-privacy-link:focus-visible {
    outline: 2px solid var(--ui-primary);
    outline-offset: 2px;

    @media (forced-colors: active) {
        outline: 2px solid Highlight;
        outline-offset: 2px;
    }
}

@media (pointer: coarse) {
    .settings-privacy-link {
        display: inline-flex;
        align-items: center;
        min-block-size: var(--app-compact-touch-target);
    }
}
</style>
