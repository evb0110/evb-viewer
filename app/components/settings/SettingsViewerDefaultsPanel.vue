<template>
    <fieldset class="settings-section">
        <legend class="settings-section-title app-inspector-title">{{ t('settings.viewerDefaults') }}</legend>

        <SettingsFormField :label="t('settings.defaultZoom')">
            <USelectMenu
                class="settings-select-trigger"
                :model-value="settings.defaultZoomPreset"
                :items="zoomPresetItems"
                value-key="value"
                :search-input="false"
                @update:model-value="emit('update:zoom-preset', $event)"
            />
        </SettingsFormField>

        <SettingsFormField :label="t('settings.defaultViewMode')">
            <USelectMenu
                class="settings-select-trigger"
                :model-value="settings.defaultViewMode"
                :items="viewModeItems"
                value-key="value"
                :search-input="false"
                @update:model-value="emit('update:view-mode', $event)"
            />
        </SettingsFormField>

        <SettingsFormField :label="t('settings.defaultScrollMode')">
            <USelectMenu
                class="settings-select-trigger"
                :model-value="settings.defaultContinuousScroll"
                :items="scrollModeItems"
                value-key="value"
                :search-input="false"
                @update:model-value="emit('update:scroll-mode', $event)"
            />
        </SettingsFormField>

        <div class="settings-field-row settings-field-row--offset app-inspector-row">
            <div class="settings-field-control-col">
                <USwitch
                    id="settings-remember-document-view"
                    :model-value="settings.rememberDocumentView"
                    :label="t('settings.rememberDocumentView')"
                    size="sm"
                    :ui="settingsControlUi"
                    @update:model-value="emit('update:remember-document-view', $event)"
                />
            </div>
        </div>

        <SettingsFormField :label="t('settings.defaultAnnotationColor')">
            <div
                ref="swatchGroup"
                class="settings-swatch-track"
                role="radiogroup"
                :aria-label="t('settings.defaultAnnotationColor')"
            >
                <button
                    v-for="(swatch, index) in annotationColorSwatches"
                    :key="swatch"
                    type="button"
                    class="settings-swatch"
                    :class="{ 'is-active': settings.defaultAnnotationColor === swatch }"
                    :style="{ '--swatch-color': swatch }"
                    :aria-label="t('settings.annotationColorLabel', { color: swatch })"
                    :aria-checked="settings.defaultAnnotationColor === swatch"
                    :tabindex="settings.defaultAnnotationColor === swatch || (!hasSelectedAnnotationColor && index === 0) ? 0 : -1"
                    role="radio"
                    @click="emit('update:annotation-color', swatch)"
                    @keydown="handleSwatchKeydown($event, index)"
                />
            </div>
        </SettingsFormField>

        <SettingsFormField :label="t('settings.tabMemoryPolicy')">
            <USelectMenu
                class="settings-select-trigger"
                :model-value="settings.tabMemoryPolicy"
                :items="tabMemoryPolicyItems"
                value-key="value"
                :search-input="false"
                @update:model-value="emit('update:tab-memory-policy', $event)"
            />
        </SettingsFormField>

        <SettingsFormField
            :label="t('settings.pdfSaveAs')"
            :help="t('settings.optimizePdfOnSaveAsDescription')"
        >
            <USwitch
                :model-value="settings.optimizePdfOnSaveAs"
                :label="t('settings.optimizePdfOnSaveAs')"
                size="sm"
                :ui="settingsControlUi"
                @update:model-value="emit('update:optimize-pdf-on-save-as', $event)"
            />
        </SettingsFormField>
    </fieldset>
</template>

<script setup lang="ts">
import type { ISettingsData, TDefaultZoomPreset, TTabMemoryPolicy, TPdfViewMode } from '@contracts/shared';
import { handleRadioGroupKeydown } from '@app/utils/radioGroupKeyboard';
import SettingsFormField from './SettingsFormField.vue';

interface ISelectItem<T> {
    value: T;
    label: string;
}

const { settings, zoomPresetItems, viewModeItems, scrollModeItems, tabMemoryPolicyItems, annotationColorSwatches } = defineProps<{
    settings: ISettingsData;
    zoomPresetItems: Array<ISelectItem<TDefaultZoomPreset>>;
    viewModeItems: Array<ISelectItem<TPdfViewMode>>;
    scrollModeItems: Array<ISelectItem<boolean>>;
    tabMemoryPolicyItems: Array<ISelectItem<TTabMemoryPolicy>>;
    annotationColorSwatches: readonly string[];
}>();

const emit = defineEmits<{
    'update:zoom-preset': [value: string | { value: string }];
    'update:view-mode': [value: string | { value: string }];
    'update:scroll-mode': [value: boolean | { value: boolean }];
    'update:remember-document-view': [value: boolean];
    'update:tab-memory-policy': [value: string | { value: string }];
    'update:annotation-color': [value: string];
    'update:optimize-pdf-on-save-as': [value: boolean];
}>();

const { t } = useTypedI18n();
const settingsControlUi = { label: 'settings-control-label' } as const;
const swatchGroup = useTemplateRef<HTMLElement>('swatchGroup');
const hasSelectedAnnotationColor = computed(() => annotationColorSwatches.includes(settings.defaultAnnotationColor));

function handleSwatchKeydown(event: KeyboardEvent, index: number) {
    handleRadioGroupKeydown({
        count: annotationColorSwatches.length,
        event,
        group: swatchGroup.value,
        index,
        onSelect: (nextIndex) => {
            const swatch = annotationColorSwatches[nextIndex];
            if (swatch) {
                emit('update:annotation-color', swatch);
            }
        },
    });
}
</script>

<style scoped>
.settings-swatch {
    width: var(--app-space-16xl);
    height: var(--app-space-16xl);
    border-radius: var(--app-radius-full);
    border: var(--app-hairline-height) solid var(--app-pdf-color-swatch-border);
    background: var(--swatch-color);
    cursor: pointer;
    box-shadow: 0 0 0 0 transparent;
    transition:
        transform var(--app-transition-quick),
        box-shadow var(--app-transition-quick);
}

.settings-swatch:hover {
    transform: scale(1.1);
}

.settings-swatch.is-active {
    box-shadow:
        0 0 0 2px var(--app-start-bg),
        0 0 0 4px var(--app-toolbar-control-active-border);
}

.settings-swatch.is-active:hover {
    box-shadow:
        0 0 0 2px var(--app-start-bg),
        0 0 0 4px var(--app-toolbar-control-active-hover-border);
}

.settings-swatch:focus-visible {
    outline: 2px solid var(--ui-primary);
    outline-offset: 2px;

    @media (forced-colors: active) {
        outline: 2px solid Highlight;
        outline-offset: 2px;
    }
}

.settings-swatch-track {
    display: inline-flex;
    flex-wrap: wrap;
    align-items: center;
    min-block-size: var(--app-control-height-sm);
    max-inline-size: 100%;
    gap: var(--app-space-3xl);
    padding: var(--app-space-xs) 0;
}

@media (pointer: coarse) {
    .settings-swatch {
        width: var(--app-compact-touch-target);
        height: var(--app-compact-touch-target);
    }

    .settings-swatch-track {
        gap: var(--app-space-6xl);
    }
}

@media (forced-colors: active) {
    .settings-swatch {
        forced-color-adjust: none;
        border: var(--app-hairline-height) solid ButtonText;
    }

    .settings-swatch.is-active {
        box-shadow: none;
        border: 3px solid ButtonText;
        outline: 2px solid ButtonText;
        outline-offset: 2px;
    }

    .settings-swatch.is-active:focus-visible {
        outline: 2px solid Highlight;
        outline-offset: 3px;
    }
}
</style>
