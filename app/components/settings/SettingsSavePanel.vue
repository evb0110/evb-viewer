<template>
    <fieldset class="settings-section">
        <legend class="settings-section-title app-inspector-title">{{ t('settings.pdfSaveAs') }}</legend>
        <div class="settings-save-option">
            <AppSwitch
                class="settings-control"
                :model-value="settings.optimizePdfOnSaveAs"
                :label="t('settings.optimizePdfOnSaveAs')"
                :aria-describedby="optimizeHelpId"
                size="sm"
                @update:model-value="emit('update:optimize-pdf-on-save-as', $event)"
            />
            <p
                :id="optimizeHelpId"
                class="settings-field-hint app-inspector-note"
                >{{ t('settings.optimizePdfOnSaveAsDescription') }}</p
            >
        </div>
        <div class="settings-save-option">
            <AppSwitch
                id="settings-suppress-unencrypted-save-notice"
                class="settings-control"
                :model-value="settings.suppressUnencryptedSaveNotice === true"
                :label="t('settings.suppressUnencryptedSaveNotice')"
                :aria-describedby="protectionHelpId"
                size="sm"
                @update:model-value="emit('update:suppress-unencrypted-save-notice', $event === true)"
            />
            <p
                :id="protectionHelpId"
                class="settings-field-hint app-inspector-note"
                >{{ t('settings.suppressUnencryptedSaveNoticeDescription') }}</p
            >
        </div>
    </fieldset>
</template>

<script setup lang="ts">
import type { ISettingsData } from '@contracts/shared';

defineProps<{ settings: ISettingsData }>();
const emit = defineEmits<{
    'update:optimize-pdf-on-save-as': [value: boolean];
    'update:suppress-unencrypted-save-notice': [value: boolean];
}>();

const { t } = useTypedI18n();
const optimizeHelpId = useId();
const protectionHelpId = useId();
</script>

<style scoped>
.settings-save-option {
    display: grid;
    gap: var(--app-space-xs);
}
</style>
