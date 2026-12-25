<template>
    <fieldset class="settings-section">
        <legend class="settings-section-title app-inspector-title">{{ t('settings.privacy') }}</legend>

        <div class="settings-privacy-field">
            <AppSwitch
                class="settings-control settings-privacy-control"
                :model-value="settings.clientDiagnosticsPreference === 'granted'"
                :label="t('settings.clientDiagnostics')"
                size="sm"
                :aria-describedby="diagnosticsHelpId"
                @update:model-value="emit('update:client-diagnostics-preference', $event ? 'granted' : 'denied')"
            />
            <p
                :id="diagnosticsHelpId"
                class="settings-field-hint app-inspector-note settings-privacy-help"
            >
                {{ t('settings.clientDiagnosticsDescription') }}
            </p>
        </div>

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
}>();

const emit = defineEmits<{
    'update:client-diagnostics-preference': [value: TClientDiagnosticsPreference];
}>();

const { t } = useTypedI18n();
const diagnosticsHelpId = useId();
</script>

<style scoped>
.settings-privacy-field {
    font-size: var(--app-font-size-sm);
    line-height: var(--app-line-height-sm);
}

.settings-privacy-control,
.settings-privacy-help {
    margin-top: var(--app-space-sm);
}

.settings-privacy-link {
    width: fit-content;
    color: var(--app-text);
    font-size: var(--app-text-size-kicker);
    text-decoration: underline;
    text-decoration-color: var(--app-border);
    text-underline-offset: 0.2em;
    transition:
        color var(--app-transition-fast),
        text-decoration-color var(--app-transition-fast);
}

.settings-privacy-link:hover {
    color: var(--app-text-highlighted);
    text-decoration-color: currentcolor;
}

.settings-privacy-link:focus-visible {
    outline: 2px solid var(--app-primary);
    outline-offset: 2px;
}

@media (pointer: coarse) {
    .settings-privacy-link {
        display: inline-flex;
        align-items: center;
        min-block-size: var(--app-compact-touch-target);
    }
}
</style>
