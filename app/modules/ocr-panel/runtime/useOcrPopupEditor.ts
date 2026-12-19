import type { Ref } from 'vue';
import { DEFAULT_OCR_RECOGNITION_OPTIONS } from '@contracts/electronApiOcr';
import { OCR_MAX_LANGUAGES_PER_PAGE, type TOcrLanguageCode } from '@contracts/ocrLanguages';
import type { IOcrLanguage } from '@contracts/shared';
import { useTypedI18n } from '@app/composables/useTypedI18n';
import type { IOcrSettings } from '@app/utils/ocr/ocrTypes';
import { buildOcrLanguagePickerItems, OCR_LANGUAGE_NAME_KEYS } from '@app/modules/ocr-panel/runtime/ocrPopupLanguagePicker';
import {
    normalizeSelectedOcrLanguages,
    promoteOcrPrimaryLanguage,
    resolveOcrPageSegmentationModeFromSelectValue,
    resolveOcrPageSegmentationSelectValue,
    resolveQualityProfileSettings,
} from '@app/modules/ocr-panel/runtime/ocrPopupSettings';

type TOcrEditorPage = 'languages' | 'options';

interface IOcrEditorSource {
    settings: Ref<IOcrSettings>;
    availableLanguages: Readonly<Ref<readonly IOcrLanguage[]>>;
    availableLanguageCodes: Readonly<Ref<ReadonlySet<string>>>;
    failedLanguageCodes: Readonly<Ref<ReadonlySet<string>>>;
    locked: Readonly<Ref<boolean>>;
}

/** A secondary page stages only its own edits until Done. The document and other views keep their settings meanwhile. */
export function useOcrPopupEditor({ settings, availableLanguages, availableLanguageCodes, failedLanguageCodes, locked }: IOcrEditorSource) {
    const { locale, t } = useTypedI18n();
    const editor = shallowRef<{ page: TOcrEditorPage; changes: Partial<IOcrSettings> } | null>(null);
    const editorPage = computed(() => editor.value?.page ?? null);
    const form = computed(() => (editor.value ? { ...settings.value, ...editor.value.changes } : settings.value));
    const languageSearchQueryModel = ref('');

    function openEditor(page: TOcrEditorPage) {
        editor.value = { page, changes: {} };
    }

    function closeEditor(save = false) {
        if (save && editor.value && !locked.value) {
            settings.value = form.value;
        }
        editor.value = null;
        languageSearchQueryModel.value = '';
    }

    function update(changes: Partial<IOcrSettings>) {
        if (locked.value) {
            return;
        }
        if (editor.value) {
            editor.value = { page: editor.value.page, changes: { ...editor.value.changes, ...changes } };
        } else {
            settings.value = { ...settings.value, ...changes };
        }
    }

    const selectedLanguagesModel = computed(() =>
        normalizeSelectedOcrLanguages(form.value.selectedLanguages, availableLanguageCodes.value),
    );
    const languagePickerItems = computed(() =>
        buildOcrLanguagePickerItems(
            availableLanguages.value,
            selectedLanguagesModel.value,
            locale.value,
            languageSearchQueryModel.value,
            failedLanguageCodes.value,
            (code) => t(OCR_LANGUAGE_NAME_KEYS[code], undefined),
        ),
    );
    const selectedLanguageItems = computed(() => languagePickerItems.value.filter((item) => item.isSelected));
    const languagePickerGroups = computed(() =>
        (['installed', 'missing', 'unavailable'] as const)
            .map((group) => ({
                key: group,
                label: group === 'installed' ? t('ocr.languagePicker.groups.installed') : t(`ocr.languageModelState.${group}`, undefined),
                items: languagePickerItems.value.filter((item) => item.group === group),
            }))
            .filter((group) => group.items.length > 0),
    );

    function toggleLanguageSelection(code: TOcrLanguageCode) {
        const current = selectedLanguagesModel.value;
        if (current.includes(code)) {
            if (current.length > 1) {
                update({ selectedLanguages: current.filter((entry) => entry !== code) });
            }
        } else if (current.length < OCR_MAX_LANGUAGES_PER_PAGE && availableLanguageCodes.value.has(code)) {
            update({ selectedLanguages: [...current, code] });
        }
    }

    function promotePrimaryLanguage(code: TOcrLanguageCode) {
        update({ selectedLanguages: promoteOcrPrimaryLanguage(selectedLanguagesModel.value, code) });
    }

    const pageSegmentationModeSelectValue = computed({
        get: () => resolveOcrPageSegmentationSelectValue(form.value.pageSegmentationMode),
        set: (value: string) => update({ pageSegmentationMode: resolveOcrPageSegmentationModeFromSelectValue(value) }),
    });

    const qualityProfileModel = computed({
        get: () => form.value.qualityProfile,
        set: (qualityProfile: IOcrSettings['qualityProfile']) => {
            const { preprocessingMode } = resolveQualityProfileSettings(form.value, qualityProfile, form.value.qualityProfile);
            update({ qualityProfile, preprocessingMode });
        },
    });

    function resetOptions() {
        update({ ...DEFAULT_OCR_RECOGNITION_OPTIONS, pageSegmentationMode: null });
    }

    return {
        editorPage,
        openEditor,
        closeEditor,
        resetOptions,
        languageSearchQueryModel,
        languagePickerItems,
        selectedLanguageItems,
        languagePickerGroups,
        selectedLanguagesModel,
        hasMultipleSelectedLanguages: computed(() => selectedLanguagesModel.value.length > 1),
        maxLanguagesPerPage: OCR_MAX_LANGUAGES_PER_PAGE,
        toggleLanguageSelection,
        promotePrimaryLanguage,
        pageSegmentationModeSelectValue,
        qualityProfileModel,
        preprocessingModeModel: computed({
            get: () => form.value.preprocessingMode,
            set: (preprocessingMode: IOcrSettings['preprocessingMode']) => update({ preprocessingMode }),
        }),
    };
}
