import {useBrowserToolPanelPrewarm} from '@app/composables/useBrowserToolPanelPrewarm';
import type {TDocumentRef} from '@contracts/documentRef';
import type {TDocumentCommitReceipt} from '@contracts/documentRevision';
import type {IDebugLogEntry} from '@contracts/electronApiCommon';
import type {TOcrProgressPhase} from '@contracts/electronApiOcr';
import {
    isAvailableOcrLanguageCode,
    OCR_MAX_LANGUAGES_PER_PAGE,
    validateOcrLanguageSelection,
    type TOcrLanguageCode,
    type TOcrModelCode,
} from '@contracts/ocrLanguages';
import type {IOcrLanguage} from '@contracts/shared';
import type {TLocale, TTranslationKey} from '@i18n-app';
import {useClipboard, useTimeoutFn} from '@vueuse/core';
import type {MaybeRefOrGetter} from 'vue';
import {useOcr} from '@app/composables/useOcr';
import {useTypedI18n} from '@app/composables/useTypedI18n';
import {parseAgentOcrRunOptions, type IAgentOcrRunOptions} from '@contracts/agentOcr';
import type {IAgentOcrRunAdmission} from '@app/types/ocrPopupAgentExpose';
import {BrowserLogger} from '@app/utils/browserLogger';
import {getErrorMessage} from '@app/utils/error';
import {getSettingsCapability} from '@app/utils/getSettingsCapability';
import type {IOcrRunReport, IOcrSearchablePdfResult, IOcrSettings} from '@app/utils/ocr/ocrTypes';
import {resolveOcrExportLanguages} from '@app/utils/ocr/resolveOcrExportLanguages';
import {
    applyAgentOcrOptionsToSettings,
    findAgentOcrRunProblem,
    cloneOcrSettingsSnapshot,
    normalizeSelectedOcrLanguages,
    promoteOcrPrimaryLanguage,
    resolveOcrPageSegmentationModeFromSelectValue,
    resolveOcrPageSegmentationSelectValue,
    resolveQualityProfileSettings,
} from '@app/modules/ocr-panel/runtime/ocrPopupSettings';

type TOcrViewState = 'configure' | 'running' | 'applying' | 'results' | 'error';
type TOcrLanguagePickerGroup = 'selected' | 'installed' | 'missing' | 'unavailable';
type TOcrSupersessionChoice = 'missing-only' | 'repeat';
export type TOcrLanguageModelDisplayState = 'ready' | 'missing' | 'downloading' | 'error' | 'unavailable';

const OCR_LANGUAGE_BCP47_OVERRIDES: Partial<Record<TOcrLanguageCode, string>> = {
    grc: 'grc',
    kmr: 'kmr',
    nor: 'no',
    srp: 'sr-Cyrl',
    syr: 'syr',
} as const satisfies Partial<Record<TOcrLanguageCode, string>>;

export const OCR_LANGUAGE_ENGLISH_FALLBACK_NAMES = {
    ara: 'Arabic',
    bul: 'Bulgarian',
    ces: 'Czech',
    dan: 'Danish',
    deu: 'German',
    ell: 'Greek',
    eng: 'English',
    fin: 'Finnish',
    fra: 'French',
    grc: 'Ancient Greek',
    heb: 'Hebrew',
    hrv: 'Croatian',
    hun: 'Hungarian',
    ind: 'Indonesian',
    isl: 'Icelandic',
    ita: 'Italian',
    kat: 'Georgian',
    kmr: 'Kurdish (Kurmanji)',
    lat: 'Latin',
    lav: 'Latvian',
    lit: 'Lithuanian',
    nld: 'Dutch',
    nor: 'Norwegian',
    pol: 'Polish',
    por: 'Portuguese',
    ron: 'Romanian',
    rus: 'Russian',
    slk: 'Slovak',
    spa: 'Spanish',
    sqi: 'Albanian',
    srp: 'Serbian (Cyrillic)',
    swe: 'Swedish',
    syr: 'Syriac',
    tur: 'Turkish',
    ukr: 'Ukrainian',
    vie: 'Vietnamese',
} as const satisfies Record<TOcrLanguageCode, string>;

const OCR_LANGUAGE_NAME_KEYS = {
    ara: 'ocr.languagePicker.names.ara',
    bul: 'ocr.languagePicker.names.bul',
    ces: 'ocr.languagePicker.names.ces',
    dan: 'ocr.languagePicker.names.dan',
    deu: 'ocr.languagePicker.names.deu',
    ell: 'ocr.languagePicker.names.ell',
    eng: 'ocr.languagePicker.names.eng',
    fin: 'ocr.languagePicker.names.fin',
    fra: 'ocr.languagePicker.names.fra',
    grc: 'ocr.languagePicker.names.grc',
    heb: 'ocr.languagePicker.names.heb',
    hrv: 'ocr.languagePicker.names.hrv',
    hun: 'ocr.languagePicker.names.hun',
    ind: 'ocr.languagePicker.names.ind',
    isl: 'ocr.languagePicker.names.isl',
    ita: 'ocr.languagePicker.names.ita',
    kat: 'ocr.languagePicker.names.kat',
    kmr: 'ocr.languagePicker.names.kmr',
    lat: 'ocr.languagePicker.names.lat',
    lav: 'ocr.languagePicker.names.lav',
    lit: 'ocr.languagePicker.names.lit',
    nld: 'ocr.languagePicker.names.nld',
    nor: 'ocr.languagePicker.names.nor',
    pol: 'ocr.languagePicker.names.pol',
    por: 'ocr.languagePicker.names.por',
    ron: 'ocr.languagePicker.names.ron',
    rus: 'ocr.languagePicker.names.rus',
    slk: 'ocr.languagePicker.names.slk',
    spa: 'ocr.languagePicker.names.spa',
    sqi: 'ocr.languagePicker.names.sqi',
    srp: 'ocr.languagePicker.names.srp',
    swe: 'ocr.languagePicker.names.swe',
    syr: 'ocr.languagePicker.names.syr',
    tur: 'ocr.languagePicker.names.tur',
    ukr: 'ocr.languagePicker.names.ukr',
    vie: 'ocr.languagePicker.names.vie',
    ita_old: 'ocr.languagePicker.names.ita',
    lat_dictionary: 'ocr.languagePicker.names.lat',
    spa_old: 'ocr.languagePicker.names.spa',
} as const satisfies Record<TOcrModelCode, TTranslationKey>;

function createLanguageDisplayNames(locale: TLocale) {
    try {
        return new Intl.DisplayNames(locale, {type: 'language'});
    } catch {
        return null;
    }
}

export function resolveOcrLanguageDisplayName(
    code: string,
    locale: TLocale,
    displayNames: Intl.DisplayNames | null = createLanguageDisplayNames(locale),
) {
    const fallbackName = code in OCR_LANGUAGE_ENGLISH_FALLBACK_NAMES ? OCR_LANGUAGE_ENGLISH_FALLBACK_NAMES[code as TOcrLanguageCode] : code;
    const languageTag = isAvailableOcrLanguageCode(code) ? (OCR_LANGUAGE_BCP47_OVERRIDES[code] ?? code) : code;
    try {
        const localizedName = displayNames?.of(languageTag)?.trim();
        if (
            localizedName &&
            localizedName.toLocaleLowerCase(locale) !== languageTag.toLocaleLowerCase(locale) &&
            localizedName.toLocaleLowerCase(locale) !== code.toLocaleLowerCase(locale)
        ) {
            return localizedName;
        }
    } catch {
        // Fall through to the canonical English name when ICU rejects a tag.
    }
    return fallbackName;
}

export function resolveOcrLanguageShortCode(code: string) {
    try {
        const shortCode = Intl.getCanonicalLocales(code)[0]?.split('-')[0];
        return shortCode && shortCode !== code ? shortCode : null;
    } catch {
        return null;
    }
}

function matchesOcrLanguageQuery(
    haystack: ReadonlyArray<string | null>,
    normalizedQuery: string,
    canonicalQuery: string | null,
    locale: TLocale,
) {
    return haystack.some(
        (candidate) =>
            candidate !== null &&
            (candidate.toLocaleLowerCase(locale).includes(normalizedQuery) || (canonicalQuery !== null && candidate === canonicalQuery)),
    );
}

export function findFailedOcrLanguageCodes(languages: readonly IOcrLanguage[], error: string | null) {
    if (!error) {
        return new Set<string>();
    }
    const normalizedError = error.toLocaleLowerCase();
    return new Set(languages.map((language) => language.code).filter((code) => normalizedError.includes(`"${code}"`)));
}

export function buildOcrLanguagePickerItems(
    languages: readonly IOcrLanguage[],
    groupingSelection: readonly string[],
    locale: TLocale,
    searchQuery: string,
    failedLanguageCodes: ReadonlySet<string>,
    displayNameResolver?: (code: TOcrLanguageCode) => string,
) {
    const selectedOrder = new Map(groupingSelection.map((code, index) => [code, index]));
    const isLimitReached = selectedOrder.size >= OCR_MAX_LANGUAGES_PER_PAGE;
    const displayNames = createLanguageDisplayNames(locale);
    const normalizedQuery = searchQuery.trim().toLocaleLowerCase(locale);
    const canonicalQuery = normalizedQuery.length === 0 ? null : (resolveOcrLanguageShortCode(normalizedQuery) ?? normalizedQuery);
    const groupOrder: Record<TOcrLanguagePickerGroup, number> = {
        selected: 0,
        installed: 1,
        missing: 2,
        unavailable: 3,
    };
    return languages
        .map((language) => {
            const label = displayNameResolver?.(language.code) ?? resolveOcrLanguageDisplayName(language.code, locale, displayNames);
            const selectedIndex = selectedOrder.get(language.code);
            const isSelected = selectedIndex !== undefined;
            const group: TOcrLanguagePickerGroup = isSelected
                ? 'selected'
                : language.modelState === 'installed'
                  ? 'installed'
                  : language.modelState === undefined
                    ? 'unavailable'
                    : 'missing';
            return {
                value: language.code,
                label,
                shortCode: resolveOcrLanguageShortCode(language.code),
                group,
                isSelected,
                isPrimary: selectedIndex === 0,
                isDisabled: !isSelected && isLimitReached,
                isLastSelected: isSelected && selectedOrder.size <= 1,
                modelState: failedLanguageCodes.has(language.code)
                    ? ('error' as const)
                    : language.modelState === 'installed'
                      ? ('ready' as const)
                      : (language.modelState ?? 'unavailable'),
            };
        })
        .filter(
            (item) =>
                normalizedQuery.length === 0 ||
                matchesOcrLanguageQuery(
                    [
                        item.value,
                        item.shortCode,
                        item.label,
                        item.value in OCR_LANGUAGE_ENGLISH_FALLBACK_NAMES ? OCR_LANGUAGE_ENGLISH_FALLBACK_NAMES[item.value] : null,
                    ],
                    normalizedQuery,
                    canonicalQuery,
                    locale,
                ),
        )
        .sort((left, right) => {
            const groupDelta = groupOrder[left.group] - groupOrder[right.group];
            if (groupDelta !== 0) {
                return groupDelta;
            }
            if (left.group === 'selected') {
                return (selectedOrder.get(left.value) ?? 0) - (selectedOrder.get(right.value) ?? 0);
            }
            return left.label.localeCompare(right.label, locale) || left.value.localeCompare(right.value);
        });
}

export function shouldShowOcrLanguageSearch(languageCount: number) {
    return languageCount > 12;
}

interface IOcrPopupCompletePayload extends IOcrSearchablePdfResult {
    sourceWorkingCopyPath: TDocumentRef;
    sourcePageToRestore: number;
}

interface IOcrPopupPresenterContext {
    currentPage: MaybeRefOrGetter<number>;
    totalPages: MaybeRefOrGetter<number>;
    workingCopyPath: MaybeRefOrGetter<TDocumentRef | null>;
    /** The document is being saved, changed or exported, so a run must not start. */
    busy: MaybeRefOrGetter<boolean>;
}

export interface IOcrPopupPresenterOptions {
    context: IOcrPopupPresenterContext;
    /** Applies a finished run to the document. */
    applyResult: (payload: IOcrPopupCompletePayload, onCommitted?: TDocumentCommitReceipt) => Promise<boolean>;
}

const OCR_COPY_LOGS_FEEDBACK_MS = 2500;
const OCR_SUCCESS_FEEDBACK_MS = 3000;

const ocrProgressStageKeys = {
    preparing: 'ocr.preparing',
    'model-prep': 'ocr.progressStage.modelPrep',
    'pdf-prep': 'ocr.progressStage.pdfPrep',
    'dpi-inspection': 'ocr.progressStage.dpiInspection',
    'page-size-probing': 'ocr.progressStage.pageSizeProbing',
    merging: 'ocr.progressStage.merging',
    indexing: 'ocr.progressStage.indexing',
} as const satisfies Record<Exclude<TOcrProgressPhase, 'processing'>, TTranslationKey>;

function formatLanguagesForDiagnostics(languages: readonly string[]) {
    return languages.length > 0 ? languages.join(',') : '-';
}

/** The finished run's report for the assistant: its outcome, counts and bounded errors and diagnostics. */
function cloneRunReport(report: IOcrRunReport | null) {
    return report
        ? {
              requestId: report.requestId,
              success: report.success,
              outcome: report.outcome,
              errorCode: report.errorCode,
              processedCount: report.processedCount,
              totalPages: report.totalPages,
              errors: [...report.errors],
              diagnostics: report.diagnostics.map((diagnostic) => ({...diagnostic})),
              omittedCount: report.omittedCount,
          }
        : null;
}

function formatDebugLogEntry(entry: IDebugLogEntry) {
    return `[${entry.timestamp}] [${entry.source}] ${entry.message}`;
}

/**
 * One OCR presenter per document: the run, its settings and its result belong
 * to the document, so they outlive the popup that shows them and the view that
 * started them. A popup only shows this state.
 */
export const useOcrPopupPresenter = ({context, applyResult}: IOcrPopupPresenterOptions) => {
    const {locale, t} = useTypedI18n();
    const {copy: copyClipboardText} = useClipboard();
    const {
        settings,
        activeRunSettings,
        lastCompletedRunSettings,
        progress,
        results,
        error,
        lastRunReport,
        hasResults,
        progressPercent,
        availableLanguages,
        languageLoadState = ref<'idle' | 'loading' | 'ready' | 'error'>('ready'),
        loadLanguages,
        runOcr,
        cancelOcr,
        clearResults,
        clearLastRunReport,
        clearRunSettingsHistory,
    } = useOcr();

    const isCopyingLogs = ref(false);
    const copyLogsState = ref<'idle' | 'copied' | 'failed'>('idle');
    const showSuccessState = ref(false);
    const activeOcrSourcePath = ref<TDocumentRef | null>(null);
    const activeOcrSourcePage = ref<number | null>(null);
    const pendingAppliedOcrRequestId = ref<string | null>(null);
    let activeOcrCommitReceipt: TDocumentCommitReceipt | undefined;
    let activeAgentApplyCapture: ((promise: Promise<boolean>) => void) | undefined;
    const languageSearchQuery = ref('');
    /** The dialog body height the full language list gave, held while a query stays; the popup measures it. */
    const languageSearchFrame = ref<{bodyHeight: number; windowHeight: number} | null>(null);

    const {start: startCopyLogsStateReset, stop: stopCopyLogsStateReset} = useTimeoutFn(
        () => {
            copyLogsState.value = 'idle';
        },
        OCR_COPY_LOGS_FEEDBACK_MS,
        {immediate: false},
    );
    const {start: startSuccessStateReset, stop: stopSuccessStateReset} = useTimeoutFn(
        () => {
            showSuccessState.value = false;
        },
        OCR_SUCCESS_FEEDBACK_MS,
        {immediate: false},
    );

    const currentPage = computed(() => toValue(context.currentPage));
    const totalPages = computed(() => toValue(context.totalPages));
    const workingCopyPath = computed(() => toValue(context.workingCopyPath));
    const isRunSettingsLocked = computed(() => progress.value.isRunning);
    /** The run holds the document from recognition through applying its searchable PDF. */
    const isActive = computed(() => progress.value.isRunning || pendingAppliedOcrRequestId.value !== null);
    const availableLanguageCodes = computed(() => new Set<string>(availableLanguages.value.map((language) => language.code)));
    const selectedLanguagesModel = computed<TOcrLanguageCode[]>({
        get: () => normalizeSelectedOcrLanguages(settings.value.selectedLanguages, availableLanguageCodes.value),
        set: (selectedLanguages) => {
            settings.value = {
                ...settings.value,
                selectedLanguages: normalizeSelectedOcrLanguages(selectedLanguages, availableLanguageCodes.value),
            };
        },
    });
    const maxLanguagesPerPage = OCR_MAX_LANGUAGES_PER_PAGE;
    const failedLanguageCodes = computed(() => findFailedOcrLanguageCodes(availableLanguages.value, error.value));
    const languagePickerItems = computed(() =>
        buildOcrLanguagePickerItems(
            availableLanguages.value,
            selectedLanguagesModel.value,
            locale.value,
            languageSearchQuery.value,
            failedLanguageCodes.value,
            (code) => t(OCR_LANGUAGE_NAME_KEYS[code], undefined),
        ),
    );
    const languagePickerGroups = computed(() =>
        (['selected', 'installed', 'missing', 'unavailable'] as const).map((group) => ({
            key: group,
            items: languagePickerItems.value.filter((item) => item.group === group),
        })),
    );
    const languageInventoryState = computed(() => {
        // A refresh keeps the already-loaded inventory on screen so reopening
        // the popup does not collapse the picker to a loading placeholder.
        if (availableLanguages.value.length > 0 && languageLoadState.value !== 'error') {
            return 'ready' as const;
        }
        if (languageLoadState.value === 'error' || (languageLoadState.value === 'ready' && availableLanguages.value.length === 0)) {
            return 'unavailable' as const;
        }
        return 'loading' as const;
    });
    const showLanguageSearch = computed(() => shouldShowOcrLanguageSearch(availableLanguages.value.length));
    const hasLanguageDownloadFailure = computed(() => failedLanguageCodes.value.size > 0);
    const languageSearchQueryModel = computed({
        get: () => languageSearchQuery.value,
        set: (value: string) => {
            languageSearchQuery.value = value;
        },
    });
    const pageRangeModel = computed({
        get: () => settings.value.pageRange,
        set: (pageRange: IOcrSettings['pageRange']) => {
            settings.value = {
                ...settings.value,
                pageRange,
            };
        },
    });
    const customRangeModel = computed({
        get: () => settings.value.customRange,
        set: (customRange: IOcrSettings['customRange']) => {
            settings.value = {
                ...settings.value,
                customRange,
            };
        },
    });
    const preprocessingModeModel = computed({
        get: () => settings.value.preprocessingMode,
        set: (preprocessingMode: IOcrSettings['preprocessingMode']) => {
            settings.value = {
                ...settings.value,
                preprocessingMode,
            };
        },
    });
    const supersessionChoiceModel = computed<TOcrSupersessionChoice>({
        get: () => (settings.value.supersessionPolicy === 'missing-only' ? 'missing-only' : 'repeat'),
        set: (choice) => {
            settings.value = {
                ...settings.value,
                supersessionPolicy: choice === 'missing-only' ? 'missing-only' : 'replace-all',
            };
        },
    });
    const replaceOnlyEvbModel = computed({
        get: () => settings.value.supersessionPolicy === 'replace-evb',
        set: (onlyEvb) => {
            settings.value = {
                ...settings.value,
                supersessionPolicy: onlyEvb ? 'replace-evb' : 'replace-all',
            };
        },
    });
    const hasMultipleSelectedLanguages = computed(() => selectedLanguagesModel.value.length > 1);
    const hasSelectedAvailableLanguage = computed(
        () =>
            settings.value.selectedLanguages.length >= 1 &&
            settings.value.selectedLanguages.length <= OCR_MAX_LANGUAGES_PER_PAGE &&
            settings.value.selectedLanguages.every((code) => availableLanguageCodes.value.has(code)),
    );
    const hasSelectedLanguageDownload = computed(() => {
        const stateByCode = new Map<string, IOcrLanguage['modelState']>(
            availableLanguages.value.map((language) => [language.code, language.modelState]),
        );
        return settings.value.selectedLanguages.some((code) => {
            const state = stateByCode.get(code);
            return state === 'missing' || failedLanguageCodes.value.has(code);
        });
    });
    const canRunOcr = computed(
        () => !toValue(context.busy) && !progress.value.isRunning && hasSelectedAvailableLanguage.value && Boolean(workingCopyPath.value),
    );

    const showCustomRange = computed(() => settings.value.pageRange === 'custom');
    const progressStatusText = computed(() => {
        if (progress.value.phase === null) {
            return '';
        }
        if (progress.value.phase === 'processing') {
            return t('ocr.processingPages', {
                processed: progress.value.processedCount,
                total: progress.value.totalPages,
            });
        }

        if (progress.value.phase === 'model-prep') {
            const download = progress.value.modelDownload;
            if (!download) {
                return t('ocr.preparing');
            }
            const language = t(OCR_LANGUAGE_NAME_KEYS[download.languageCode], undefined);
            const retry = t('ocr.modelDownload.retrying', {
                language,
                attempt: download.attempt,
                attempts: download.maxAttempts,
            });
            if (download.retrying) {
                return retry;
            }
            const formatMegabytes = (bytes: number) =>
                (bytes / 1_000_000).toLocaleString(locale.value, {
                    minimumFractionDigits: 1,
                    maximumFractionDigits: 1,
                });
            const text = t('ocr.modelDownload.progress', {
                language,
                received: formatMegabytes(download.receivedBytes),
                total: formatMegabytes(download.totalBytes),
                percent: Math.min(100, Math.floor((100 * download.receivedBytes) / download.totalBytes)),
            });
            return download.attempt > 1 ? `${text} · ${retry}` : text;
        }

        return t(ocrProgressStageKeys[progress.value.phase], undefined);
    });
    const applyingStatusText = computed(() => t('ocr.progressStage.applying'));
    const triggerTooltip = computed(() => {
        if (progress.value.isRunning) {
            return progressStatusText.value;
        }

        if (showSuccessState.value) {
            return t('ocr.complete');
        }

        return t('ocr.button');
    });
    const copyLogsTooltip = computed(() => {
        if (copyLogsState.value === 'copied') {
            return t('ocr.logsCopied');
        }
        if (copyLogsState.value === 'failed') {
            return t('ocr.logsCopyFailed');
        }
        return t('ocr.copyLogs');
    });
    function toggleLanguageSelection(code: TOcrLanguageCode) {
        if (isRunSettingsLocked.value) {
            return;
        }
        const current = selectedLanguagesModel.value;
        if (current.includes(code)) {
            if (current.length <= 1) {
                return;
            }
            selectedLanguagesModel.value = current.filter((entry) => entry !== code);
            return;
        }
        if (current.length >= OCR_MAX_LANGUAGES_PER_PAGE || !availableLanguageCodes.value.has(code)) {
            return;
        }
        selectedLanguagesModel.value = [...current, code];
    }

    function promotePrimaryLanguage(code: TOcrLanguageCode) {
        if (isRunSettingsLocked.value) {
            return;
        }
        const current = selectedLanguagesModel.value;
        if (!current.includes(code) || current[0] === code) {
            return;
        }
        selectedLanguagesModel.value = promoteOcrPrimaryLanguage(current, code);
    }

    // Keep existing draft multi-language selections usable once inventory is known:
    // defer truncation until available codes arrive so unavailable earlier entries
    // do not drop a usable later entry, and fall back to a default if none remain.
    function normalizeDraftSelectedLanguages() {
        if (isRunSettingsLocked.value) {
            return;
        }
        const availableCodes = availableLanguageCodes.value;
        if (availableCodes.size === 0) {
            return;
        }
        const current = settings.value.selectedLanguages;
        const normalized = normalizeSelectedOcrLanguages(current, availableCodes);
        if (normalized.length === current.length && normalized.every((code, index) => code === current[index])) {
            return;
        }
        settings.value = {
            ...settings.value,
            selectedLanguages: normalized,
        };
    }

    watch(
        [availableLanguages, () => settings.value.selectedLanguages],
        () => {
            normalizeDraftSelectedLanguages();
        },
        {immediate: true},
    );
    const pageSegmentationModeSelectValue = computed({
        get: () => resolveOcrPageSegmentationSelectValue(settings.value.pageSegmentationMode),
        set: (value: string) => {
            settings.value = {
                ...settings.value,
                pageSegmentationMode: resolveOcrPageSegmentationModeFromSelectValue(value),
            };
        },
    });

    // A changed profile carries its preprocessing default along; a locked run keeps its settings.
    function replaceSettings(nextSettings: IOcrSettings) {
        const previousProfile = settings.value.qualityProfile;
        settings.value =
            isRunSettingsLocked.value || nextSettings.qualityProfile === previousProfile
                ? nextSettings
                : resolveQualityProfileSettings(nextSettings, nextSettings.qualityProfile, previousProfile);
    }
    const qualityProfileModel = computed({
        get: () => settings.value.qualityProfile,
        set: (qualityProfile: IOcrSettings['qualityProfile']) =>
            replaceSettings({
                ...settings.value,
                qualityProfile,
            }),
    });

    function applyAgentOcrOptions(options: IAgentOcrRunOptions) {
        if (isRunSettingsLocked.value) {
            return;
        }

        settings.value = applyAgentOcrOptionsToSettings(settings.value, options);
    }

    function createAgentOcrSnapshot() {
        const activeSettingsSnapshot = cloneOcrSettingsSnapshot(activeRunSettings.value);
        const draftSettingsSnapshot = cloneOcrSettingsSnapshot(settings.value);
        const completedSettingsSnapshot = cloneOcrSettingsSnapshot(lastCompletedRunSettings.value);

        return {
            isRunning: progress.value.isRunning,
            phase: progress.value.phase,
            phaseLabel: progressStatusText.value,
            currentPage: currentPage.value,
            totalPages: totalPages.value,
            processedCount: progress.value.processedCount,
            progressCurrentPage: progress.value.currentPage,
            progressTotalPages: progress.value.totalPages,
            draftSettings: draftSettingsSnapshot,
            activeRunSettings: activeSettingsSnapshot,
            lastCompletedRunSettings: completedSettingsSnapshot,
            selectedLanguages: [...settings.value.selectedLanguages],
            pageRange: settings.value.pageRange,
            customRange: settings.value.customRange,
            qualityProfile: settings.value.qualityProfile,
            preprocessingMode: settings.value.preprocessingMode,
            pageSegmentationMode: settings.value.pageSegmentationMode,
            supersessionPolicy: settings.value.supersessionPolicy,
            hasWorkingCopy: Boolean(workingCopyPath.value),
            error: error.value,
            modelDownload: progress.value.modelDownload ? {...progress.value.modelDownload} : null,
            outcome: lastRunReport.value?.outcome ?? null,
            lastRun: cloneRunReport(lastRunReport.value),
            hasResults: hasResults.value,
        };
    }

    function scheduleCopyLogsStateReset() {
        stopCopyLogsStateReset();
        startCopyLogsStateReset();
    }

    function getExportLanguages() {
        return resolveOcrExportLanguages(lastCompletedRunSettings.value, activeRunSettings.value, settings.value);
    }

    function buildOcrDiagnosticsLog(debugLogs: IDebugLogEntry[]) {
        return [
            'EVB Viewer OCR diagnostics',
            `generatedAt=${new Date().toISOString()}`,
            `currentPage=${currentPage.value}`,
            `totalPages=${totalPages.value}`,
            `isRunning=${progress.value.isRunning}`,
            `phase=${progress.value.phase}`,
            `phaseLabel=${progressStatusText.value}`,
            `draftSelectedLanguages=${formatLanguagesForDiagnostics(settings.value.selectedLanguages)}`,
            `activeRunSelectedLanguages=${formatLanguagesForDiagnostics(activeRunSettings.value?.selectedLanguages ?? [])}`,
            `lastCompletedSelectedLanguages=${formatLanguagesForDiagnostics(lastCompletedRunSettings.value?.selectedLanguages ?? [])}`,
            `draftPageRange=${settings.value.pageRange}`,
            `activeRunPageRange=${activeRunSettings.value?.pageRange ?? '-'}`,
            `lastCompletedPageRange=${lastCompletedRunSettings.value?.pageRange ?? '-'}`,
            `draftQualityProfile=${settings.value.qualityProfile}`,
            `activeRunQualityProfile=${activeRunSettings.value?.qualityProfile ?? '-'}`,
            `lastCompletedQualityProfile=${lastCompletedRunSettings.value?.qualityProfile ?? '-'}`,
            `draftPreprocessingMode=${settings.value.preprocessingMode}`,
            `activeRunPreprocessingMode=${activeRunSettings.value?.preprocessingMode ?? '-'}`,
            `lastCompletedPreprocessingMode=${lastCompletedRunSettings.value?.preprocessingMode ?? '-'}`,
            `draftPageSegmentationMode=${settings.value.pageSegmentationMode ?? '-'}`,
            `activeRunPageSegmentationMode=${activeRunSettings.value?.pageSegmentationMode ?? '-'}`,
            `lastCompletedPageSegmentationMode=${lastCompletedRunSettings.value?.pageSegmentationMode ?? '-'}`,
            `draftSupersessionPolicy=${settings.value.supersessionPolicy}`,
            `activeSupersessionPolicy=${activeRunSettings.value?.supersessionPolicy ?? '-'}`,
            `completedSupersessionPolicy=${lastCompletedRunSettings.value?.supersessionPolicy ?? '-'}`,
            `uiError=${error.value ?? ''}`,
            '',
            '--- debug:log stream ---',
            ...(debugLogs.length > 0 ? debugLogs.map(formatDebugLogEntry) : ['(no buffered logs available)']),
        ];
    }

    async function handleCopyLogs() {
        if (!error.value || isCopyingLogs.value) {
            return;
        }

        isCopyingLogs.value = true;
        copyLogsState.value = 'idle';

        try {
            const debugLogs = await getSettingsCapability().getDebugLogs();
            await copyClipboardText(buildOcrDiagnosticsLog(debugLogs).join('\n'));
            copyLogsState.value = 'copied';
        } catch (copyErr) {
            copyLogsState.value = 'failed';
            BrowserLogger.warn('ocr', 'Failed to copy OCR debug logs', copyErr);
        } finally {
            isCopyingLogs.value = false;
            scheduleCopyLogsStateReset();
        }
    }

    function handleRunOcr() {
        if (!canRunOcr.value || !workingCopyPath.value) {
            return;
        }
        activeOcrCommitReceipt = undefined;
        activeAgentApplyCapture = undefined;
        activeOcrSourcePath.value = workingCopyPath.value;
        activeOcrSourcePage.value = currentPage.value;
        void runOcr(currentPage.value, totalPages.value, workingCopyPath.value);
    }

    function refuseAgentRun(error: string) {
        return {
            ok: false,
            error,
            ocr: createAgentOcrSnapshot(),
        };
    }

    async function runOcrForAgent(requestedOptions: IAgentOcrRunOptions = {}, admission?: IAgentOcrRunAdmission) {
        // Refused options leave the draft settings as they were.
        let options: IAgentOcrRunOptions;
        try {
            options = parseAgentOcrRunOptions(requestedOptions);
        } catch (parseError) {
            return refuseAgentRun(getErrorMessage(parseError));
        }
        if (progress.value.isRunning) {
            return refuseAgentRun(t('errors.ocr.alreadyRunning'));
        }

        await loadLanguages();
        // The command may have been aborted, its document replaced, or a
        // document operation started while the languages loaded.
        admission?.signal.throwIfAborted();
        admission?.assertCurrentDocument();
        if (toValue(context.busy)) {
            return refuseAgentRun(t('errors.ocr.disabled'));
        }
        if (!workingCopyPath.value) {
            return refuseAgentRun(t('errors.ocr.noDocument'));
        }
        const candidateSettings = applyAgentOcrOptionsToSettings(settings.value, options);
        const languageValidation = validateOcrLanguageSelection(candidateSettings.selectedLanguages);
        if (!languageValidation.ok) {
            return refuseAgentRun(languageValidation.problem);
        }
        if (!languageValidation.languages.every((code) => availableLanguageCodes.value.has(code))) {
            return refuseAgentRun(t('errors.ocr.noLanguages'));
        }
        const runProblem = findAgentOcrRunProblem(settings.value, options, totalPages.value);
        if (runProblem !== null) {
            return refuseAgentRun(runProblem);
        }
        applyAgentOcrOptions(options);

        if (!canRunOcr.value) {
            return refuseAgentRun(t('errors.ocr.start'));
        }

        activeOcrSourcePath.value = workingCopyPath.value;
        activeOcrSourcePage.value = currentPage.value;
        const commitReceipt = admission?.recordDocumentCommit;
        activeOcrCommitReceipt = commitReceipt;
        let capturedApplyPromise: Promise<boolean> | null = null;
        const applyCapture = (promise: Promise<boolean>) => {
            if (capturedApplyPromise === null) {
                capturedApplyPromise = promise;
            }
        };
        activeAgentApplyCapture = applyCapture;
        const cancelWithCommand = () => void cancelOcr();
        admission?.signal.addEventListener('abort', cancelWithCommand, {once: true});
        let appliedSearchablePdf = false;
        try {
            try {
                await runOcr(currentPage.value, totalPages.value, workingCopyPath.value);
            } finally {
                admission?.signal.removeEventListener('abort', cancelWithCommand);
            }
            await nextTick();
            if (capturedApplyPromise !== null) {
                const applied = await capturedApplyPromise;
                await nextTick();
                if (!applied) {
                    return {
                        ok: false,
                        error: error.value ?? t('errors.ocr.createSearchablePdf'),
                        ocr: createAgentOcrSnapshot(),
                    };
                }
                appliedSearchablePdf = true;
            }
        } finally {
            if (activeOcrCommitReceipt === commitReceipt) {
                activeOcrCommitReceipt = undefined;
            }
            if (activeAgentApplyCapture === applyCapture) {
                activeAgentApplyCapture = undefined;
            }
        }

        const agentSnapshot = createAgentOcrSnapshot();
        if (lastRunReport.value?.outcome === 'no-pages-to-process') {
            return {
                ok: true,
                warning: t('ocr.noPagesToProcess'),
                ocr: agentSnapshot,
            };
        }
        if (appliedSearchablePdf || hasResults.value) {
            return {
                ok: true,
                ...(error.value ? {warning: error.value} : {}),
                ocr: agentSnapshot,
            };
        }

        return {
            ok: false,
            error: error.value ?? t('errors.ocr.incomplete'),
            ocr: agentSnapshot,
        };
    }

    function clearActiveOcrSource() {
        activeOcrSourcePath.value = null;
        activeOcrSourcePage.value = null;
    }

    async function handleCancel() {
        const cancelResult = await cancelOcr();
        if (cancelResult.canceled || cancelResult.reason !== 'failed') {
            clearActiveOcrSource();
        }
    }

    async function cancelOcrForAgent() {
        const cancelResult = await cancelOcr();
        if (cancelResult.canceled || cancelResult.reason !== 'failed') {
            clearActiveOcrSource();
        }
        return {
            ok: cancelResult.canceled,
            cancel: cancelResult,
            ...(cancelResult.canceled ? {} : {error: cancelResult.error ?? t('errors.ocr.cancel')}),
            ocr: createAgentOcrSnapshot(),
        };
    }

    function resetCompletedOcrState() {
        activeOcrSourcePath.value = null;
        activeOcrSourcePage.value = null;
        pendingAppliedOcrRequestId.value = null;
        clearResults();
        clearRunSettingsHistory();
    }

    /** The dialog showing this run opened. */
    function handleDialogOpened() {
        void loadLanguages();
    }

    /** The dialog closed while no run was recognizing or applying: the finished run is dismissed. */
    function handleDialogClosed() {
        resetCompletedOcrState();
    }

    /**
     * What a view's dialog shows of the run, given what only that view knows.
     * Create it in the popup's scope so it goes away with the popup.
     */
    function createViewState(view: {
        disabled: MaybeRefOrGetter<boolean>;
        externalError: MaybeRefOrGetter<string | null | undefined>;
        /** Whether this view's dialog is open, and how it asks to change. */
        open: MaybeRefOrGetter<boolean>;
        setOpen: (open: boolean) => void;
    }) {
        const isOpen = computed({
            get: () => toValue(view.open),
            set: view.setOpen,
        });
        useBrowserToolPanelPrewarm('ocr', () => isOpen.value);
        if (isOpen.value) {
            handleDialogOpened();
        }
        watch(isOpen, (value) => {
            if (value) {
                handleDialogOpened();
                return;
            }
            // A run that is recognizing or applying keeps its state; the reopened dialog shows it.
            if (isActive.value) {
                return;
            }
            handleDialogClosed();
        });
        const effectiveError = computed(() => error.value ?? toValue(view.externalError) ?? null);
        const hasResultWarning = computed(() => hasResults.value && effectiveError.value !== null);
        return {
            progress,
            progressPercent,
            showCustomRange,
            isCopyingLogs,
            copyLogsTooltip,
            showSuccessState,
            progressStatusText,
            applyingStatusText,
            triggerTooltip,
            languageSearchQueryModel,
            languageSearchFrame,
            languagePickerItems,
            languagePickerGroups,
            languageInventoryState,
            hasMultipleSelectedLanguages,
            maxLanguagesPerPage,
            hasSelectedLanguageDownload,
            showLanguageSearch,
            hasLanguageDownloadFailure,
            pageRangeModel,
            customRangeModel,
            preprocessingModeModel,
            supersessionChoiceModel,
            replaceOnlyEvbModel,
            selectedLanguagesModel,
            toggleLanguageSelection,
            promotePrimaryLanguage,
            pageSegmentationModeSelectValue,
            qualityProfileModel,
            handleCopyLogs,
            handleRunOcr,
            handleCancel,
            getExportLanguages,
            isOpen,
            effectiveError,
            hasResultWarning,
            resultStatusText: computed(() => (hasResultWarning.value ? t('ocr.partialComplete') : t('ocr.complete'))),
            canRunOcr: computed(() => !toValue(view.disabled) && canRunOcr.value),
            viewState: computed<TOcrViewState>(() => {
                if (progress.value.isRunning) {
                    return 'running';
                }
                if (pendingAppliedOcrRequestId.value !== null) {
                    return 'applying';
                }
                if (hasResults.value) {
                    return 'results';
                }
                return effectiveError.value !== null ? 'error' : 'configure';
            }),
        };
    }

    // Applying a run keeps the working copy path, so a new path is another document:
    // the previous document's run report is not this one's.
    watch(workingCopyPath, (nextPath, previousPath) => {
        if (nextPath === previousPath) {
            return;
        }
        if (progress.value.isRunning) {
            void cancelOcr();
        }
        resetCompletedOcrState();
        clearLastRunReport();
    });

    watch(error, (nextError) => {
        if (nextError !== null && pendingAppliedOcrRequestId.value !== null) {
            pendingAppliedOcrRequestId.value = null;
        }
    });

    watch(
        () => results.value.searchablePdfResult,
        async (searchablePdfResult) => {
            const sourceWorkingCopyPath = activeOcrSourcePath.value;
            const sourcePageToRestore = activeOcrSourcePage.value ?? currentPage.value;
            if (searchablePdfResult && sourceWorkingCopyPath) {
                pendingAppliedOcrRequestId.value = searchablePdfResult.requestId;
                const commitReceipt = activeOcrCommitReceipt;
                const applying = applyResult(
                    {
                        ...searchablePdfResult,
                        sourceWorkingCopyPath,
                        sourcePageToRestore,
                    },
                    ...(commitReceipt ? [commitReceipt] : []),
                );
                activeOcrSourcePath.value = null;
                activeOcrSourcePage.value = null;
                const settledApply = (async () => {
                    try {
                        const applied = await applying;
                        if (pendingAppliedOcrRequestId.value !== searchablePdfResult.requestId) {
                            return applied;
                        }
                        if (applied) {
                            showSuccessState.value = true;
                            stopSuccessStateReset();
                            startSuccessStateReset();
                            return true;
                        }
                        clearResults();
                        return false;
                    } catch (applyError) {
                        BrowserLogger.error(
                            'ocr',
                            'Failed to apply the recognized PDF',
                            {error: applyError},
                            {code: 'RENDERER_OCR_RUN_FAILED'},
                        );
                        if (pendingAppliedOcrRequestId.value === searchablePdfResult.requestId) {
                            error.value = t('errors.ocr.createSearchablePdf');
                            clearResults();
                        }
                        return false;
                    } finally {
                        if (pendingAppliedOcrRequestId.value === searchablePdfResult.requestId) {
                            pendingAppliedOcrRequestId.value = null;
                        }
                    }
                })();
                activeAgentApplyCapture?.(settledApply);
                await settledApply;
            }
        },
    );

    onScopeDispose(() => {
        stopCopyLogsStateReset();
        stopSuccessStateReset();
    });

    return {
        progress,
        isActive,
        createViewState,
        runOcrForAgent,
        cancelOcrForAgent,
        getAgentOcrSnapshot: createAgentOcrSnapshot,
        applyResult,
    };
};

export type TOcrPopupPresenter = ReturnType<typeof useOcrPopupPresenter>;
