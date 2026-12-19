import { describe, expect, it } from 'vitest';
import type { TLocale } from '@i18n-app';
import { LOCALE_CODES } from '@i18n-core';
import { AVAILABLE_OCR_LANGUAGES } from '@contracts/ocrLanguages';
import type { IOcrLanguage } from '@contracts/shared';
import {
    buildOcrLanguagePickerItems,
    findFailedOcrLanguageCodes,
    resolveOcrLanguageShortCode,
} from '@app/modules/ocr-panel/runtime/useOcrPopupPresenter';

describe('OCR language picker ordering and filtering', () => {
    const languages = [
        {
            code: 'spa',
            script: 'latin',
            direction: 'ltr',
            modelState: 'missing',
        },
        {
            code: 'eng',
            script: 'latin',
            direction: 'ltr',
            modelState: 'installed',
        },
        {
            code: 'fra',
            script: 'latin',
            direction: 'ltr',
            modelState: 'installed',
        },
        {
            code: 'rus',
            script: 'cyrillic',
            direction: 'ltr',
            modelState: 'missing',
        },
        {
            code: 'deu',
            script: 'latin',
            direction: 'ltr',
            modelState: 'downloading',
        },
    ] satisfies IOcrLanguage[];

    it('orders the selected languages in Primary-first selection order and disables unselected languages at the 4-language cap', () => {
        const items = buildOcrLanguagePickerItems(languages, ['rus', 'eng', 'spa'], 'en', '', new Set());

        expect(items.map((item) => [item.value, item.group, item.isPrimary, item.isDisabled])).toEqual([
            ['rus', 'selected', true, false],
            ['eng', 'selected', false, false],
            ['spa', 'selected', false, false],
            ['fra', 'installed', false, false],
            ['deu', 'missing', false, false],
        ]);

        const atLimit = buildOcrLanguagePickerItems(languages, ['rus', 'eng', 'spa', 'fra'], 'en', '', new Set());
        expect(atLimit.map((item) => [item.value, item.group, item.isPrimary, item.isDisabled])).toEqual([
            ['rus', 'selected', true, false],
            ['eng', 'selected', false, false],
            ['spa', 'selected', false, false],
            ['fra', 'selected', false, false],
            ['deu', 'missing', false, true],
        ]);
    });

    it('finds a language by its familiar two-letter code in every UI locale', () => {
        const byQuery = (query: string, locale: TLocale) =>
            buildOcrLanguagePickerItems(AVAILABLE_OCR_LANGUAGES, [], locale, query, new Set()).map((item) => item.value);

        for (const locale of LOCALE_CODES) {
            expect(byQuery('pt', locale)).toContain('por');
            expect(byQuery('ru', locale)).toContain('rus');
            expect(byQuery('de', locale)).toContain('deu');
            expect(byQuery('el', locale)).toContain('ell');
        }
    });

    it('accepts the bibliographic code a user is likely to remember', () => {
        const byQuery = (query: string, locale: TLocale = 'en') =>
            buildOcrLanguagePickerItems(AVAILABLE_OCR_LANGUAGES, [], locale, query, new Set()).map((item) => item.value);

        // `rum` shares no substring with "Romanian" or "румынский", so only the
        // canonicalized query can find it.
        expect(byQuery('rum')).toEqual(['ron']);
        expect(byQuery('rum', 'ru')).toEqual(['ron']);
        expect(byQuery('ger', 'ru')).toEqual(['deu']);
    });

    it('derives short codes rather than inventing them', () => {
        expect(resolveOcrLanguageShortCode('por')).toBe('pt');
        expect(resolveOcrLanguageShortCode('srp')).toBe('sr');
        expect(resolveOcrLanguageShortCode('grc')).toBeNull();
        expect(resolveOcrLanguageShortCode('syr')).toBeNull();
        expect(resolveOcrLanguageShortCode('not a locale')).toBeNull();
    });

    it('marks a language named in a job error as failed', () => {
        const failedCodes = findFailedOcrLanguageCodes(languages, 'Failed to download OCR language model "spa" after 3 attempts');
        const items = buildOcrLanguagePickerItems(languages, [], 'en', '', failedCodes);

        expect(failedCodes).toEqual(new Set(['spa']));
        expect(items.find((item) => item.value === 'spa')?.modelState).toBe('error');
    });

    it('only treats quoted codes as failures, not prose words', () => {
        const withNorwegian = [
            ...languages,
            {
                code: 'nor',
                script: 'latin',
                direction: 'ltr',
                modelState: 'missing',
            },
        ] satisfies IOcrLanguage[];

        expect(findFailedOcrLanguageCodes(withNorwegian, 'Neither the proxy nor the network allowed the download')).toEqual(new Set());
        expect(
            findFailedOcrLanguageCodes(
                withNorwegian,
                'OCR language model "nor" is unavailable (HTTP 404). Verify language configuration and try again.',
            ),
        ).toEqual(new Set(['nor']));
    });
});
