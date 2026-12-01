import {describe, expect, it} from 'vitest';
import {
    AVAILABLE_OCR_LANGUAGES,
    BUNDLED_OCR_LANGUAGE_CODES,
    OCR_LANGUAGE_MODEL_SHA256,
    isGreekOcrLanguage,
    isRtlOcrLanguage,
    EARLY_PRINT_MODEL_CODES,
} from '@contracts/ocrLanguages';
import {resolveTesseractLanguageConfig} from '@ocr-core/resolveTesseractLanguageConfig';

describe('resolveTesseractLanguageConfig', () => {
    it('ships English and Russian offline while retaining every supported on-demand language', () => {
        expect(BUNDLED_OCR_LANGUAGE_CODES).toEqual(['eng', 'rus']);
        expect(BUNDLED_OCR_LANGUAGE_CODES.every((code) => AVAILABLE_OCR_LANGUAGES.some((language) => language.code === code))).toBe(true);
        expect(AVAILABLE_OCR_LANGUAGES.length).toBeGreaterThan(BUNDLED_OCR_LANGUAGE_CODES.length);
    });

    it('pins one SHA-256 digest for every language model and every early-print model', () => {
        expect(Object.keys(OCR_LANGUAGE_MODEL_SHA256).sort()).toEqual(
            [
                ...new Set([
                    ...AVAILABLE_OCR_LANGUAGES.map((language) => language.code),
                    ...EARLY_PRINT_MODEL_CODES,
                    // Pinned for the development tessdata archive, which carries it.
                    'spa_old',
                ]),
            ].sort(),
        );
        expect(Object.values(OCR_LANGUAGE_MODEL_SHA256).every((digest) => /^[a-f0-9]{64}$/u.test(digest))).toBe(true);
    });

    it('preserves Primary-first selection order even when right-to-left languages follow left-to-right ones', () => {
        const registryRtlCodes = AVAILABLE_OCR_LANGUAGES.filter((language) => language.direction === 'rtl').map(
            (language) => language.code,
        );

        expect(registryRtlCodes).toEqual(['ara', 'heb', 'syr']);
        expect(AVAILABLE_OCR_LANGUAGES.filter((language) => isRtlOcrLanguage(language.code)).map((language) => language.code)).toEqual(
            registryRtlCodes,
        );

        const ltrPrimary = resolveTesseractLanguageConfig(['eng', ...registryRtlCodes, 'fra']);
        expect(ltrPrimary.orderedLanguages).toEqual(['eng', ...registryRtlCodes, 'fra']);
        expect(ltrPrimary.hasRtl).toBe(true);
        expect(ltrPrimary.initVariables).toEqual([]);

        const rtlPrimary = resolveTesseractLanguageConfig(['heb', 'eng', 'fra']);
        expect(rtlPrimary.orderedLanguages).toEqual(['heb', 'eng', 'fra']);
        expect(rtlPrimary.hasRtl).toBe(true);
        expect(rtlPrimary.initVariables).toEqual([]);
    });

    it('derives the Greek language set from the canonical OCR language registry', () => {
        expect(AVAILABLE_OCR_LANGUAGES.filter((language) => isGreekOcrLanguage(language.code)).map((language) => language.code)).toEqual(
            AVAILABLE_OCR_LANGUAGES.filter((language) => language.script === 'greek').map((language) => language.code),
        );
        expect(isGreekOcrLanguage('ell') && isGreekOcrLanguage('grc')).toBe(true);
    });

    it('keeps non-rtl language order and applies spacing config', () => {
        const config = resolveTesseractLanguageConfig(['eng', 'fra', 'deu']);

        expect(config.orderedLanguages).toEqual(['eng', 'fra', 'deu']);
        expect(config.hasRtl).toBe(false);
        expect(config.initVariables).toContainEqual(['preserve_interword_spaces', '1']);
        expect(config.initVariables).toContainEqual(['load_system_dawg', '0']);
    });

    it('recognizes Serbian Cyrillic without loading an unselected Latin model', () => {
        expect(resolveTesseractLanguageConfig(['srp']).orderedLanguages).toEqual(['srp', '~srp_latn']);
    });

    it('keeps Latin spacing config while preserving dictionaries for accurate profiles', () => {
        const config = resolveTesseractLanguageConfig(['eng'], {preserveDictionaries: true});

        expect(config.orderedLanguages).toEqual(['eng']);
        expect(config.initVariables).toContainEqual(['preserve_interword_spaces', '1']);
        expect(config.initVariables).not.toContainEqual(['load_system_dawg', '0']);
        expect(config.initVariables).not.toContainEqual(['load_freq_dawg', '0']);
    });

    it('keeps Primary-first order for mixed selections and skips Latin spacing config when RTL is present', () => {
        const config = resolveTesseractLanguageConfig(['eng', 'heb', 'fra', 'syr']);

        expect(config.orderedLanguages).toEqual(['eng', 'heb', 'fra', 'syr']);
        expect(config.hasRtl).toBe(true);
        expect(config.initVariables).toEqual([]);
    });

    it('uses empty config for rtl-only languages', () => {
        const config = resolveTesseractLanguageConfig(['heb']);

        expect(config.hasRtl).toBe(true);
        expect(config.initVariables).toEqual([]);
    });

    it('deduplicates languages while preserving first-seen Primary order', () => {
        const config = resolveTesseractLanguageConfig(['eng', 'heb', 'eng', 'heb', 'deu']);

        expect(config.orderedLanguages).toEqual(['eng', 'heb', 'deu']);
    });
});
