import { describe, expect, it } from 'vitest';
import { AVAILABLE_OCR_LANGUAGES, isRtlOcrLanguage } from '@contracts/ocrLanguages';
import { resolveTesseractLanguageConfig } from '@ocr-core/resolveTesseractLanguageConfig';

describe('resolveTesseractLanguageConfig', () => {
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
        const config = resolveTesseractLanguageConfig(['eng'], { preserveDictionaries: true });

        expect(config.orderedLanguages).toEqual(['eng']);
        expect(config.initVariables).toContainEqual(['preserve_interword_spaces', '1']);
        expect(config.initVariables).not.toContainEqual(['load_system_dawg', '0']);
        expect(config.initVariables).not.toContainEqual(['load_freq_dawg', '0']);
    });

    it('deduplicates languages while preserving first-seen Primary order', () => {
        const config = resolveTesseractLanguageConfig(['eng', 'heb', 'eng', 'heb', 'deu']);

        expect(config.orderedLanguages).toEqual(['eng', 'heb', 'deu']);
    });
});
