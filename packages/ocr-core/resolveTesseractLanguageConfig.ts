import {compact, partition, uniq} from 'es-toolkit/array';
import {isRtlOcrLanguage, OCR_MODEL_SUBLANGUAGES, type TOcrModelCode} from '@contracts/ocrLanguages';

/** A Tesseract variable Init reads, as `-c name=value`. */
export type TTesseractVariable = readonly [name: string, value: string];

const LATIN_WORD_BOUNDARY_CONFIG = [
    ['preserve_interword_spaces', '1'],
    ['textord_words_default_minspace', '0.3'],
    ['textord_words_min_minspace', '0.2'],
    ['tosp_fuzzy_space_factor', '0.5'],
    ['tosp_min_sane_kn_sp', '1.2'],
    ['tosp_kern_gap_factor1', '1.5'],
    ['tosp_kern_gap_factor2', '1.0'],
] as const satisfies readonly TTesseractVariable[];

const LATIN_DICTIONARY_DISABLED_CONFIG = [
    ['load_system_dawg', '0'],
    ['load_freq_dawg', '0'],
] as const satisfies readonly TTesseractVariable[];

interface ITesseractLanguageConfig {
    orderedLanguages: string[];
    initVariables: TTesseractVariable[];
    hasRtl: boolean;
}

interface ITesseractLanguageConfigOptions {
    preserveDictionaries?: boolean;
}

export function resolveTesseractLanguageConfig(
    languages: string[],
    options: ITesseractLanguageConfigOptions = {},
): ITesseractLanguageConfig {
    const deduped = uniq(compact(languages));
    // Keep out the sub-languages the registry excludes, such as Serbian's Latin recognizer.
    deduped.push(
        ...deduped.flatMap((code) => (OCR_MODEL_SUBLANGUAGES[code as TOcrModelCode] ?? []).filter((entry) => entry.startsWith('~'))),
    );
    const hasRtl = deduped.some(isRtlOcrLanguage);

    if (!hasRtl) {
        return {
            orderedLanguages: deduped,
            initVariables: [...LATIN_WORD_BOUNDARY_CONFIG, ...(options.preserveDictionaries ? [] : LATIN_DICTIONARY_DISABLED_CONFIG)],
            hasRtl: false,
        };
    }

    const [rtlLanguages, nonRtlLanguages] = partition(deduped, isRtlOcrLanguage);
    const rtlFirst = [...rtlLanguages, ...nonRtlLanguages];

    return {
        orderedLanguages: rtlFirst,
        initVariables: [],
        hasRtl: true,
    };
}
