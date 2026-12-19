import { describe, expect, it } from 'vitest';
import {
    decodeOcrLanguages,
    getEarlyPrintModelCodes,
    AVAILABLE_OCR_LANGUAGES,
    EARLY_PRINT_MODEL_CODES,
    EVB_OCR_MODELS_REF,
    getOcrModelDownloadUrl,
    OCR_LANGUAGE_MODEL_BYTES,
    OCR_LANGUAGE_MODEL_SHA256,
    OCR_MAX_LANGUAGES_PER_PAGE,
    OCR_MODEL_CODES,
    OCR_MODEL_SUBLANGUAGES,
    type TOcrModelCode,
    validateOcrLanguageSelection,
    withOcrModelSublanguages,
} from '@contracts/ocrLanguages';

function loadedSublanguages(code: TOcrModelCode): TOcrModelCode[] {
    return (OCR_MODEL_SUBLANGUAGES[code] ?? []).filter((entry): entry is TOcrModelCode => !entry.startsWith('~'));
}

function reachableModels(code: TOcrModelCode, path: readonly TOcrModelCode[] = []): TOcrModelCode[] {
    expect(path, `OCR sub-language cycle: ${[...path, code].join(' → ')}`).not.toContain(code);
    return [code, ...loadedSublanguages(code).flatMap((entry) => reachableModels(entry, [...path, code]))];
}

describe('OCR language registry', () => {
    it('pins an exact digest and byte size for every language and auxiliary model', () => {
        const languageCodes = AVAILABLE_OCR_LANGUAGES.map(({ code }) => code);
        expect(new Set(languageCodes).size).toBe(languageCodes.length);
        const modelCodes = [...new Set<TOcrModelCode>([...languageCodes, ...EARLY_PRINT_MODEL_CODES])].sort();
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

    it('validates a requested language list against the registry and the shared per-request bound', () => {
        expect(OCR_MAX_LANGUAGES_PER_PAGE).toBe(4);
        expect(validateOcrLanguageSelection(['heb'])).toEqual({ ok: true, languages: ['heb'] });
        expect(validateOcrLanguageSelection(['eng', 'fra'])).toEqual({ ok: true, languages: ['eng', 'fra'] });
        expect(validateOcrLanguageSelection(['heb', 'eng', 'ell', 'rus'])).toEqual({
            ok: true,
            languages: ['heb', 'eng', 'ell', 'rus'],
        });
        expect(withOcrModelSublanguages(['eng', 'rus', 'ell', 'heb'])).toEqual(['eng', 'rus', 'ell', 'grc', 'heb']);
        // Exact codes only: nothing is trimmed or merged.
        expect(validateOcrLanguageSelection([' heb '])).toEqual({ ok: false, problem: 'Unsupported OCR language:  heb ' });
        expect(validateOcrLanguageSelection(['heb', 'heb'])).toEqual({
            ok: false,
            problem: 'Duplicate OCR language: heb',
        });
        expect(validateOcrLanguageSelection(['eng', 'rus', 'eng'])).toEqual({
            ok: false,
            problem: 'Duplicate OCR language: eng',
        });
        expect(validateOcrLanguageSelection(['hebx'])).toEqual({ ok: false, problem: 'Unsupported OCR language: hebx' });
        expect(validateOcrLanguageSelection(['hebx', 'eng'])).toEqual({ ok: false, problem: 'Unsupported OCR language: hebx' });
        expect(validateOcrLanguageSelection(['hbo'])).toEqual({ ok: false, problem: 'Unsupported OCR language: hbo' });
        expect(validateOcrLanguageSelection(['eng', 'fra', 'deu', 'spa', 'ita'])).toEqual({
            ok: false,
            problem: 'OCR recognition accepts at most 4 languages per request',
        });
        for (const value of [[], undefined, 'eng', { 0: 'eng' }]) {
            expect(validateOcrLanguageSelection(value)).toEqual({ ok: false, problem: 'Choose an OCR language to recognize' });
        }
        expect(validateOcrLanguageSelection(Array.from({ length: 129 }, () => 'eng'))).toMatchObject({ ok: false });
    });

    it('names the early-print models a Latin-script run fetches beside each language', () => {
        expect(getEarlyPrintModelCodes('eng')).toEqual(['ita_old', 'fra']);
        expect(getEarlyPrintModelCodes('lat')).toEqual(['ita_old', 'fra', 'lat_dictionary']);
        expect(getEarlyPrintModelCodes('rus')).toEqual([]);
        expect(decodeOcrLanguages([{ code: 'eng', script: 'latin', direction: 'ltr', earlyPrintModelState: 'unknown' }])).toBeNull();
    });

    it('routes all models to evb-ocr-models at EVB_OCR_MODELS_REF', () => {
        expect(getOcrModelDownloadUrl('syr')).toBe(
            `https://raw.githubusercontent.com/evb0110/evb-ocr-models/${EVB_OCR_MODELS_REF}/syr.traineddata`,
        );
        expect(getOcrModelDownloadUrl('eng')).toBe(
            `https://raw.githubusercontent.com/evb0110/evb-ocr-models/${EVB_OCR_MODELS_REF}/eng.traineddata`,
        );
        expect(getOcrModelDownloadUrl('lat')).toBe(
            `https://raw.githubusercontent.com/evb0110/evb-ocr-models/${EVB_OCR_MODELS_REF}/script/Latin.traineddata`,
        );
        expect(getOcrModelDownloadUrl('lat_dictionary')).toBe(
            `https://raw.githubusercontent.com/evb0110/evb-ocr-models/${EVB_OCR_MODELS_REF}/lat.traineddata`,
        );
    });
});
