import {hash} from 'node:crypto';
import {existsSync, readFileSync} from 'node:fs';
import {describe, expect, it} from 'vitest';
import {
    AVAILABLE_OCR_LANGUAGES,
    BUNDLED_OCR_LANGUAGE_CODES,
    EARLY_PRINT_MODEL_CODES,
    getOcrLanguageScript,
    getOcrModelDownloadUrl,
    getOcrModelSourcePath,
    isRtlOcrLanguage,
    OCR_LANGUAGE_MODEL_BYTES,
    OCR_LANGUAGE_MODEL_SHA256,
    OCR_MAX_LANGUAGES_PER_PAGE,
    OCR_MODEL_CODES,
    OCR_MODEL_SUBLANGUAGES,
    TESSDATA_BEST_REF,
    type TOcrModelCode,
    validateOcrLanguageSelection,
    withOcrModelSublanguages,
} from '@contracts/ocrLanguages';

const RIGHT_TO_LEFT_SCRIPTS = new Set(['hebrew', 'arabic', 'syriac']);
const tessdataDirectory = new URL('../../../resources/tesseract/tessdata/', import.meta.url);

function loadedSublanguages(code: TOcrModelCode): TOcrModelCode[] {
    return (OCR_MODEL_SUBLANGUAGES[code] ?? []).filter((entry): entry is TOcrModelCode => !entry.startsWith('~'));
}

function reachableModels(code: TOcrModelCode, path: readonly TOcrModelCode[] = []): TOcrModelCode[] {
    expect(path, `OCR sub-language cycle: ${[...path, code].join(' → ')}`).not.toContain(code);
    return [code, ...loadedSublanguages(code).flatMap((entry) => reachableModels(entry, [...path, code]))];
}

describe('OCR language registry', () => {
    it('pins an exact digest and byte size for every language and auxiliary model', () => {
        const languageCodes = AVAILABLE_OCR_LANGUAGES.map(({code}) => code);
        expect(new Set(languageCodes).size).toBe(languageCodes.length);
        // The development tessdata archive still carries spa_old alongside the early-print models.
        const modelCodes = [...new Set<TOcrModelCode>([...languageCodes, ...EARLY_PRINT_MODEL_CODES, 'spa_old'])].sort();
        expect(Object.keys(OCR_LANGUAGE_MODEL_SHA256).sort()).toEqual(modelCodes);
        expect(Object.keys(OCR_LANGUAGE_MODEL_BYTES).sort()).toEqual(modelCodes);
        for (const code of modelCodes) {
            expect(OCR_LANGUAGE_MODEL_SHA256[code], code).toMatch(/^[a-f0-9]{64}$/u);
            const bytes = OCR_LANGUAGE_MODEL_BYTES[code];
            expect(Number.isSafeInteger(bytes), code).toBe(true);
            expect(bytes, code).toBeGreaterThan(0);
        }
    });

    it('resolves registered sub-language dependencies without cycles or duplicate models', () => {
        const registered = new Set<string>(Object.keys(OCR_LANGUAGE_MODEL_SHA256));
        for (const [code, entries] of Object.entries(OCR_MODEL_SUBLANGUAGES)) {
            expect(registered.has(code), code).toBe(true);
            for (const entry of entries) {
                if (entry.startsWith('~')) {
                    // Tesseract exclusions can name upstream models absent from our registry.
                    expect(entry, code).toMatch(/^~[a-z][a-z0-9_]*$/u);
                } else {
                    expect(registered.has(entry), `${code} loads ${entry}`).toBe(true);
                }
            }
        }

        for (const code of OCR_MODEL_CODES) {
            const expanded = withOcrModelSublanguages([code]);
            expect(new Set(expanded).size, code).toBe(expanded.length);
            expect(new Set(expanded), code).toEqual(new Set(reachableModels(code)));
        }
    });

    it.skipIf(!existsSync(tessdataDirectory))('matches the bundled tessdata digests and bytes when resources are installed', () => {
        expect(BUNDLED_OCR_LANGUAGE_CODES).toEqual(expect.arrayContaining(['eng', 'rus']));
        for (const code of BUNDLED_OCR_LANGUAGE_CODES) {
            const model = readFileSync(new URL(`${code}.traineddata`, tessdataDirectory));
            expect(model.length, code).toBe(OCR_LANGUAGE_MODEL_BYTES[code]);
            expect(hash('sha256', model), code).toBe(OCR_LANGUAGE_MODEL_SHA256[code]);
        }
    });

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

    it('validates a requested language list against the registry and the shared per-request bound', () => {
        expect(OCR_MAX_LANGUAGES_PER_PAGE).toBe(4);
        expect(validateOcrLanguageSelection(['heb'])).toEqual({ok: true, languages: ['heb']});
        expect(validateOcrLanguageSelection(['eng', 'fra'])).toEqual({ok: true, languages: ['eng', 'fra']});
        expect(validateOcrLanguageSelection(['heb', 'eng', 'ell', 'rus'])).toEqual({
            ok: true,
            languages: ['heb', 'eng', 'ell', 'rus'],
        });
        expect(withOcrModelSublanguages(['eng', 'rus', 'ell', 'heb'])).toEqual(['eng', 'rus', 'ell', 'grc', 'heb']);
        // Exact codes only: nothing is trimmed or merged.
        expect(validateOcrLanguageSelection([' heb '])).toEqual({ok: false, problem: 'Unsupported OCR language:  heb '});
        expect(validateOcrLanguageSelection(['heb', 'heb'])).toEqual({
            ok: false,
            problem: 'Duplicate OCR language: heb',
        });
        expect(validateOcrLanguageSelection(['eng', 'rus', 'eng'])).toEqual({
            ok: false,
            problem: 'Duplicate OCR language: eng',
        });
        expect(validateOcrLanguageSelection(['hebx'])).toEqual({ok: false, problem: 'Unsupported OCR language: hebx'});
        expect(validateOcrLanguageSelection(['hebx', 'eng'])).toEqual({ok: false, problem: 'Unsupported OCR language: hebx'});
        expect(validateOcrLanguageSelection(['hbo'])).toEqual({ok: false, problem: 'Unsupported OCR language: hbo'});
        expect(validateOcrLanguageSelection(['eng', 'fra', 'deu', 'spa', 'ita'])).toEqual({
            ok: false,
            problem: 'OCR recognition accepts at most 4 languages per request',
        });
        for (const value of [[], undefined, 'eng', {0: 'eng'}]) {
            expect(validateOcrLanguageSelection(value)).toEqual({ok: false, problem: 'Choose an OCR language to recognize'});
        }
        expect(validateOcrLanguageSelection(Array.from({length: 129}, () => 'eng'))).toMatchObject({ok: false});
    });
});
