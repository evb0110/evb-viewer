import {isAvailableOcrLanguageCode, OCR_MAX_LANGUAGES_PER_PAGE, type TOcrLanguageCode, type TOcrModelCode} from '@contracts/ocrLanguages';
import type {IOcrLanguage} from '@contracts/shared';
import type {TLocale, TTranslationKey} from '@i18n-app';

type TOcrLanguagePickerGroup = 'selected' | 'installed' | 'missing' | 'unavailable';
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

export const OCR_LANGUAGE_NAME_KEYS = {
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
