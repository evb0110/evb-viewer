import {describe, expect, it} from 'vitest';
import {
    AVAILABLE_OCR_LANGUAGES,
    getOcrLanguageScript,
    getOcrModelDownloadUrl,
    getOcrModelSourcePath,
    isRtlOcrLanguage,
    OCR_LANGUAGE_MODEL_BYTES,
    OCR_LANGUAGE_MODEL_SHA256,
    TESSDATA_BEST_REF,
} from '@contracts/ocrLanguages';

const RIGHT_TO_LEFT_SCRIPTS = new Set(['hebrew', 'arabic', 'syriac']);

describe('OCR language registry', () => {
    it('gives each language its writing system and reading direction separately', () => {
        for (const language of AVAILABLE_OCR_LANGUAGES) {
            expect(language.script, language.code).not.toBe('rtl');
            expect(language.direction, language.code).toBe(RIGHT_TO_LEFT_SCRIPTS.has(language.script) ? 'rtl' : 'ltr');
            expect(isRtlOcrLanguage(language.code), language.code).toBe(language.direction === 'rtl');
            expect(getOcrLanguageScript(language.code)).toBe(language.script);
        }
        expect(Object.fromEntries(['ara', 'heb', 'syr'].map((code) => [code, getOcrLanguageScript(code)]))).toEqual({
            ara: 'arabic',
            heb: 'hebrew',
            syr: 'syriac',
        });
        expect(getOcrLanguageScript('hbo')).toBeUndefined();
    });

    it('downloads each language from its pinned tessdata_best source', () => {
        for (const language of AVAILABLE_OCR_LANGUAGES) {
            expect(getOcrModelSourcePath(language.code)).toBe(language.source);
            expect(getOcrModelDownloadUrl(language.code)).toBe(
                `https://raw.githubusercontent.com/tesseract-ocr/tessdata_best/${TESSDATA_BEST_REF}/${language.source}.traineddata`,
            );
        }
        expect(getOcrModelSourcePath('lat')).toBe('script/Latin');
        expect(getOcrModelSourcePath('lat_dictionary')).toBe('lat');
        expect(getOcrModelSourcePath('ita_old')).toBe('ita_old');
    });

    it('offers the languages admitted by the clean-raster benchmark with their pinned models', () => {
        const admitted = AVAILABLE_OCR_LANGUAGES.filter((language) => ['kat', 'lit', 'lav', 'isl', 'sqi'].includes(language.code)).map(
            (language) => ({
                code: language.code,
                script: language.script,
                direction: language.direction,
                bytes: OCR_LANGUAGE_MODEL_BYTES[language.code],
                sha256: OCR_LANGUAGE_MODEL_SHA256[language.code],
            }),
        );
        expect(admitted).toEqual([
            {
                code: 'lit',
                script: 'latin',
                direction: 'ltr',
                bytes: 10_252_680,
                sha256: '7d47a118f60509408e1dae2dd967d7c553a770e57390fedf8e7af07a192fefe3',
            },
            {
                code: 'lav',
                script: 'latin',
                direction: 'ltr',
                bytes: 5_623_473,
                sha256: 'fc5b602bc21987e09468f9ec5baaef1d1a29e26eb334545531294a0af9407c69',
            },
            {
                code: 'isl',
                script: 'latin',
                direction: 'ltr',
                bytes: 9_486_436,
                sha256: 'b4bf195ce73fa9098ccdf7b8b25ffb7cfb1395346bb3fa1355c40d4bc9e6792a',
            },
            {
                code: 'sqi',
                script: 'latin',
                direction: 'ltr',
                bytes: 4_631_498,
                sha256: '42fa3ff84e1684b8989423d53c9f7d4fb8adaa65a54a3d87f9d259228d01226c',
            },
            {
                code: 'kat',
                script: 'georgian',
                direction: 'ltr',
                bytes: 4_487_336,
                sha256: '557f48b753fdbbee2c77d83bae2542af249f915be6cf80883892a579ea2a81db',
            },
        ]);
    });
});
