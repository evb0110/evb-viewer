import type {IAgentOcrRunOptions} from '@contracts/agentOcr';
import type {TOcrQualityProfile} from '@contracts/electronApiOcr';
import {
    DEFAULT_OCR_RECOGNITION_OPTIONS,
    isOcrSupersessionAcknowledged,
    OCR_REPLACE_ALL_UNACKNOWLEDGED_PROBLEM,
    POOR_SCAN_OCR_RECOGNITION_OPTIONS,
} from '@contracts/electronApiOcr';
import {isAvailableOcrLanguageCode, OCR_MAX_LANGUAGES_PER_PAGE, type TOcrLanguageCode} from '@contracts/ocrLanguages';
import type {IOcrSettings} from '@app/utils/ocr/ocrTypes';
import {findOcrCustomRangeProblem} from '@app/utils/ocr/parsePageRange';
import {uniq} from 'es-toolkit/array';

export const OCR_PAGE_SEGMENTATION_AUTOMATIC_VALUE = '__automatic_page_segmentation__';

/** Picks English when available, otherwise the first valid language in the loaded inventory. */
export function resolveDefaultOcrLanguage(availableCodes: ReadonlySet<string>): TOcrLanguageCode | null {
    if (availableCodes.has('eng')) {
        return 'eng';
    }
    for (const code of availableCodes) {
        if (isAvailableOcrLanguageCode(code)) {
            return code;
        }
    }
    return null;
}

/**
 * Keeps up to `OCR_MAX_LANGUAGES_PER_PAGE` distinct valid registry codes in
 * selection order, pruning codes unavailable on the current platform once its
 * inventory is known and falling back to an available default if none remain.
 */
export function normalizeSelectedOcrLanguages(
    selectedLanguages: readonly string[],
    availableCodes?: ReadonlySet<string>,
): TOcrLanguageCode[] {
    const checkAvailability = availableCodes !== undefined && availableCodes.size > 0;
    const normalized = uniq(selectedLanguages)
        .filter((code): code is TOcrLanguageCode => isAvailableOcrLanguageCode(code) && (!checkAvailability || availableCodes.has(code)))
        .slice(0, OCR_MAX_LANGUAGES_PER_PAGE);
    if (normalized.length > 0 || !checkAvailability) {
        return normalized;
    }
    const fallback = resolveDefaultOcrLanguage(availableCodes);
    return fallback ? [fallback] : [];
}

/** Moves a selected secondary language to Primary (index 0) while preserving the remaining order. */
export function promoteOcrPrimaryLanguage(selectedLanguages: readonly TOcrLanguageCode[], code: TOcrLanguageCode): TOcrLanguageCode[] {
    if (!selectedLanguages.includes(code) || selectedLanguages[0] === code) {
        return [...selectedLanguages];
    }
    return [code, ...selectedLanguages.filter((entry) => entry !== code)];
}

function isOcrPageSegmentationMode(value: unknown): value is number {
    return typeof value === 'number' && Number.isInteger(value) && value >= 0 && value <= 13;
}

export function cloneOcrSettingsSnapshot(value: IOcrSettings | null | undefined) {
    return value
        ? {
              pageRange: value.pageRange,
              customRange: value.customRange,
              selectedLanguages: [...value.selectedLanguages],
              qualityProfile: value.qualityProfile,
              preprocessingMode: value.preprocessingMode,
              pageSegmentationMode: value.pageSegmentationMode,
              supersessionPolicy: value.supersessionPolicy,
          }
        : null;
}

/** The popup settings an assistant's options give, from options `parseAgentOcrRunOptions` accepted. */
export function applyAgentOcrOptionsToSettings(currentSettings: IOcrSettings, options: IAgentOcrRunOptions) {
    // A profile supplies defaults before the agent's explicit options override them.
    const profileSettings =
        options.qualityProfile !== undefined && options.qualityProfile !== currentSettings.qualityProfile
            ? resolveQualityProfileSettings(currentSettings, options.qualityProfile, currentSettings.qualityProfile)
            : currentSettings;
    const nextSettings = {
        ...profileSettings,
        selectedLanguages: [...(options.languages ?? currentSettings.selectedLanguages)],
    };

    if (options.pageRange !== undefined) {
        nextSettings.pageRange = options.pageRange;
    }
    if (options.customRange !== undefined) {
        nextSettings.customRange = options.customRange;
    }
    if (options.qualityProfile !== undefined) {
        nextSettings.qualityProfile = options.qualityProfile;
    }
    if (options.preprocessingMode !== undefined) {
        nextSettings.preprocessingMode = options.preprocessingMode;
    }
    if (options.pageSegmentationMode !== undefined) {
        nextSettings.pageSegmentationMode = options.pageSegmentationMode;
    }
    if (options.supersessionPolicy !== undefined) {
        nextSettings.supersessionPolicy = options.supersessionPolicy;
    }

    return nextSettings;
}

/**
 * Why options `parseAgentOcrRunOptions` accepted still cannot run with this
 * draft on this document, or null. It judges the run the options would start:
 * replace-all inherited from the popup needs the same acknowledgement as an
 * explicit one, and a custom range, the agent's or the popup's, must name
 * pages of the document.
 */
export function findAgentOcrRunProblem(currentSettings: IOcrSettings, options: IAgentOcrRunOptions, totalPages: number) {
    const supersessionPolicy = options.supersessionPolicy ?? currentSettings.supersessionPolicy;
    if (!isOcrSupersessionAcknowledged(supersessionPolicy, options.replaceAllAcknowledged)) {
        return OCR_REPLACE_ALL_UNACKNOWLEDGED_PROBLEM;
    }
    if ((options.pageRange ?? currentSettings.pageRange) === 'custom') {
        return findOcrCustomRangeProblem(options.customRange ?? currentSettings.customRange, totalPages);
    }
    return null;
}

export function resolveOcrPageSegmentationSelectValue(pageSegmentationMode: number | null) {
    return pageSegmentationMode === null ? OCR_PAGE_SEGMENTATION_AUTOMATIC_VALUE : String(pageSegmentationMode);
}

export function resolveOcrPageSegmentationModeFromSelectValue(value: string) {
    const pageSegmentationMode = value === OCR_PAGE_SEGMENTATION_AUTOMATIC_VALUE ? null : Number(value);

    return isOcrPageSegmentationMode(pageSegmentationMode) ? pageSegmentationMode : null;
}

export function resolveQualityProfileSettings(
    currentSettings: IOcrSettings,
    nextProfile: TOcrQualityProfile,
    previousProfile: TOcrQualityProfile,
) {
    if (nextProfile === 'poor-scan' && currentSettings.preprocessingMode === DEFAULT_OCR_RECOGNITION_OPTIONS.preprocessingMode) {
        return {
            ...currentSettings,
            preprocessingMode: POOR_SCAN_OCR_RECOGNITION_OPTIONS.preprocessingMode,
        };
    }

    if (
        previousProfile === 'poor-scan' &&
        nextProfile !== 'poor-scan' &&
        currentSettings.preprocessingMode === POOR_SCAN_OCR_RECOGNITION_OPTIONS.preprocessingMode
    ) {
        return {
            ...currentSettings,
            preprocessingMode: DEFAULT_OCR_RECOGNITION_OPTIONS.preprocessingMode,
        };
    }

    return currentSettings;
}
