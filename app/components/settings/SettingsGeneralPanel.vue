<template>
    <fieldset class="settings-section">
        <legend class="settings-section-title app-inspector-title">{{ t('settings.general') }}</legend>

        <SettingsFormField
            :label="t('settings.author')"
            :help="t('settings.authorDescription')"
        >
            <UInput
                id="settings-author"
                class="settings-text-input"
                :model-value="settings.authorName"
                :placeholder="t('settings.authorPlaceholder')"
                icon="i-ph-user"
                @update:model-value="updateAuthorName"
            />
        </SettingsFormField>

        <div class="settings-field-row settings-field-row--offset app-inspector-row">
            <div class="settings-field-control-col">
                <USwitch
                    id="settings-suppress-unencrypted-save-notice"
                    class="settings-suppress-switch"
                    :model-value="settings.suppressUnencryptedSaveNotice === true"
                    :label="t('settings.suppressUnencryptedSaveNotice')"
                    size="sm"
                    :ui="settingsControlUi"
                    @update:model-value="emit('update:suppress-unencrypted-save-notice', $event === true)"
                />
                <p class="settings-field-hint app-inspector-note">{{ t('settings.suppressUnencryptedSaveNoticeDescription') }}</p>
            </div>
        </div>

        <SettingsFormField :label="t('settings.theme')">
            <URadioGroup
                class="settings-choice-group settings-theme-options"
                :aria-label="t('settings.theme')"
                :model-value="settings.theme"
                :items="themeOptions"
                value-key="value"
                variant="table"
                orientation="horizontal"
                indicator="hidden"
                :ui="settingsRadioGroupUi"
                @update:model-value="updateTheme"
            />
        </SettingsFormField>

        <SettingsFormField :label="t('settings.language')">
            <USelectMenu
                class="settings-select-trigger"
                :model-value="settings.locale"
                :items="localeItems"
                value-key="value"
                :icon="selectedFlagIcon"
                :search-input="false"
                :ui="localeSelectUi"
                @update:model-value="emit('update:locale', $event)"
            />
        </SettingsFormField>

        <SettingsFormField
            :label="t('settings.uiScale')"
            v-bind="showWindowsScaleHelp ? { help: t('settings.uiScaleDescription') } : {}"
        >
            <URadioGroup
                class="settings-choice-group settings-scale-options"
                :aria-label="t('settings.uiScale')"
                :model-value="settings.uiScale"
                :items="uiScaleOptions"
                value-key="value"
                variant="table"
                :orientation="isCompactViewport ? 'vertical' : 'horizontal'"
                indicator="hidden"
                :ui="settingsRadioGroupUi"
                @update:model-value="updateUiScale"
            />
        </SettingsFormField>
    </fieldset>
</template>

<script setup lang="ts">
import type { ISettingsData, TAppTheme, TUiScalePreference } from '@contracts/shared';
import SettingsFormField from './SettingsFormField.vue';

const { isCompactViewport } = useCompactViewport();

interface ILocaleItem {
    value: string;
    label: string;
    icon: string;
}

interface IThemeOption {
    value: TAppTheme;
    label: string;
    icon: string;
}

interface IUiScaleOption {
    value: TUiScalePreference;
    label: string;
}

defineProps<{
    settings: ISettingsData;
    localeItems: ILocaleItem[];
    selectedFlagIcon: string;
    showWindowsScaleHelp?: boolean;
}>();

const emit = defineEmits<{
    'update:author-name': [value: string];
    'update:suppress-unencrypted-save-notice': [value: boolean];
    'update:theme': [value: TAppTheme];
    'update:locale': [value: string | { value: string }];
    'update:ui-scale': [value: TUiScalePreference];
}>();

const { t } = useTypedI18n();

const settingsControlUi = { label: 'settings-control-label' } as const;
const settingsRadioGroupUi = {
    fieldset: 'settings-radio-fieldset w-full',
    item: 'settings-radio-item',
    wrapper: 'settings-radio-wrapper',
    label: 'settings-radio-label',
} as const;
const localeSelectContent = ['settings-locale-select-content', 'w-auto min-w-(--reka-combobox-trigger-width)'].join(' ');
const localeSelectUi = { content: localeSelectContent };
const themeOptions = computed<IThemeOption[]>(() => [
    {
        value: 'light',
        label: t('settings.themeLight'),
        icon: 'i-ph-sun',
    },
    {
        value: 'dark',
        label: t('settings.themeDark'),
        icon: 'i-ph-moon',
    },
]);
const uiScaleOptions = computed<IUiScaleOption[]>(() => [
    {
        value: 'auto',
        label: t('settings.uiScaleAuto'),
    },
    {
        value: 'compact',
        label: t('settings.uiScaleCompact'),
    },
    {
        value: 'default',
        label: t('settings.uiScaleDefault'),
    },
    {
        value: 'comfortable',
        label: t('settings.uiScaleComfortable'),
    },
    {
        value: 'large',
        label: t('settings.uiScaleLarge'),
    },
]);

function updateAuthorName(value: string | number) {
    emit('update:author-name', String(value));
}

function updateTheme(value: TAppTheme) {
    emit('update:theme', value);
}

function updateUiScale(value: TUiScalePreference) {
    emit('update:ui-scale', value);
}
</script>

<style scoped>
.settings-choice-group {
    inline-size: 100%;
    max-inline-size: 100%;
}

:deep(.settings-radio-fieldset) {
    flex-wrap: wrap;
    gap: 0;
    padding-block-start: var(--app-hairline-height);
}

:deep(.settings-radio-item) {
    flex: 1 0 auto;
    max-inline-size: 100%;
    min-block-size: var(--app-control-height-sm);
    margin-block-start: calc(var(--app-hairline-height) * -1);
    align-items: center;
    justify-content: center;
    padding: var(--app-space-sm) var(--app-space-6xl);
    overflow-wrap: anywhere;
    cursor: pointer;
}

.settings-theme-options :deep(.settings-radio-item) {
    flex: 1 1 0%;
}

.settings-scale-options :deep(.settings-radio-item) {
    padding-inline: var(--app-space-3xl);
}

:deep(.settings-radio-wrapper) {
    flex-direction: row;
    align-items: center;
    justify-content: center;
    gap: var(--app-space-lg);
}

:deep(.settings-radio-label) {
    text-align: center;
    font-size: var(--app-text-size-body-sm);
    line-height: var(--app-line-height-text);
}

/* stylelint-disable-next-line media-feature-range-notation -- Support Safari versions without media range syntax. */
@media (max-width: 640px), (pointer: coarse) and (max-height: 500px) {
    html[data-shell-runtime='browser'] .settings-section {
        /* Stacked rows already share one border through the vertical table variant. */
        & :deep(.settings-scale-options .settings-radio-item) {
            min-inline-size: var(--app-compact-touch-target);
            min-block-size: var(--app-compact-touch-target);
            margin-block-start: 0;
        }

        .settings-suppress-switch :deep(label[data-slot='label']) {
            display: flex;
            min-block-size: var(--app-compact-touch-target);
            align-items: center;
        }
    }
}

@media (pointer: coarse) {
    :deep(.settings-radio-item) {
        min-block-size: var(--app-compact-touch-target);
    }
}
</style>
