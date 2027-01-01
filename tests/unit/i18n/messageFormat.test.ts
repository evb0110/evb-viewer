import { formatTranslationLeaf, getNestedTranslationLeaf, isSupportedLocale, plural, resolveLocale } from '@i18n-core';
import { LOCALE_MESSAGES, type TTranslateFn } from '@i18n-app';
import { formatBytes } from '@app/utils/formatters';
import { describe, expect, it } from 'vitest';

describe('message formatting', () => {
    it('selects plural message categories and zero overrides', () => {
        const leaf = plural({
            zero: 'no files',
            one: '{count} file',
            few: '{count} files few',
            many: '{count} files many',
            other: '{count} files',
        });

        expect(formatTranslationLeaf(leaf, { count: 0 }, 'en')).toBe('no files');
        expect(formatTranslationLeaf(leaf, { count: 1 }, 'en')).toBe('1 file');
        expect(formatTranslationLeaf(leaf, { count: 2 }, 'ru')).toBe('2 files few');
        expect(formatTranslationLeaf(leaf, { count: 5 }, 'ru')).toBe('5 files many');
        expect(formatTranslationLeaf(leaf, { count: 3 }, 'en')).toBe('3 files');
    });

    it('uses the plural other form for zero in Portuguese while keeping explicit zero overrides and French singular zero', () => {
        const withoutZero = plural({
            one: '{count} ficheiro',
            other: '{count} ficheiros',
        });

        expect(formatTranslationLeaf(withoutZero, { count: 0 }, 'pt')).toBe('0 ficheiros');
        expect(formatTranslationLeaf(withoutZero, { count: 0 }, 'pt-BR')).toBe('0 ficheiros');
        expect(formatTranslationLeaf(withoutZero, { count: 1 }, 'pt')).toBe('1 ficheiro');
        expect(formatTranslationLeaf(withoutZero, { count: 1 }, 'pt-BR')).toBe('1 ficheiro');
        expect(formatTranslationLeaf(withoutZero, { count: 0 }, 'fr')).toBe('0 ficheiro');
        expect(formatTranslationLeaf(LOCALE_MESSAGES.pt.ocr.allPages, { count: 0 }, 'pt')).toBe('0 páginas');
        expect(formatTranslationLeaf(LOCALE_MESSAGES['pt-BR'].ocr.allPages, { count: 0 }, 'pt-BR')).toBe('0 páginas');
    });

    it('formats the Russian scan cleanup page count with the correct case', () => {
        const selected = LOCALE_MESSAGES.ru.scanCleanup.pages.count;

        expect(formatTranslationLeaf(selected, { count: 1 }, 'ru')).toBe('1 исходная страница');
        expect(formatTranslationLeaf(selected, { count: 2 }, 'ru')).toBe('2 исходные страницы');
        expect(formatTranslationLeaf(selected, { count: 5 }, 'ru')).toBe('5 исходных страниц');
        expect(formatTranslationLeaf(selected, { count: 21 }, 'ru')).toBe('21 исходная страница');
        expect(formatTranslationLeaf(selected, { count: 22 }, 'ru')).toBe('22 исходные страницы');
        expect(formatTranslationLeaf(selected, { count: 25 }, 'ru')).toBe('25 исходных страниц');
    });

    it('continues to support legacy pipe-delimited messages', () => {
        expect(formatTranslationLeaf('{count} note | {count} notes', { count: 2 }, 'en')).toBe('2 notes');
        expect(formatTranslationLeaf('{count} note | {count} notes', { count: 1 }, 'en')).toBe('1 note');
    });

    it('supports three-form and four-form legacy pipe messages', () => {
        expect(formatTranslationLeaf('{count} file | {count} files few | {count} files many', { count: 2 }, 'ru')).toBe('2 files few');
        expect(formatTranslationLeaf('{count} file | {count} files few | {count} files many', { count: 5 }, 'ru')).toBe('5 files many');
        expect(formatTranslationLeaf('none | {count} one | {count} few | {count} many', { count: 0 }, 'ar')).toBe('none');
        expect(formatTranslationLeaf('none | {count} one | {count} few | {count} many', { count: 1 }, 'en')).toBe('1 one');
        expect(formatTranslationLeaf('none | {count} one | {count} few | {count} many', { count: 3 }, 'ru')).toBe('3 few');
        expect(formatTranslationLeaf('none | {count} one | {count} few | {count} many', { count: 5 }, 'ru')).toBe('5 many');
    });

    it('uses the Arabic dual form in a four-form legacy message', () => {
        expect(formatTranslationLeaf('zero | one | two/few | other', { count: 2 }, 'ar')).toBe('two/few');
    });

    it('falls back to other plural forms when count or locale-specific category is missing', () => {
        const leaf = plural({
            one: '{count} exact',
            other: 'fallback',
        });

        expect(formatTranslationLeaf(leaf, undefined, 'en')).toBe('fallback');
        expect(formatTranslationLeaf(leaf, { count: 2 }, 'ru')).toBe('fallback');
    });

    it('uses the Arabic other form when a structured plural has no count', () => {
        const leaf = plural({ zero: 'zero', other: 'fallback' });

        expect(formatTranslationLeaf(leaf, undefined, 'ar')).toBe('fallback');
    });

    it('leaves missing interpolation placeholders intact', () => {
        expect(formatTranslationLeaf('Hello {name}, {missing}', { name: 'Ada' })).toBe('Hello Ada, {missing}');
    });

    it('returns null for missing nested keys and non-leaf values', () => {
        const messages = {
            nested: {
                hit: 'Hello',
                object: { value: true },
            },
        };

        expect(getNestedTranslationLeaf(messages, 'nested.hit')).toBe('Hello');
        expect(getNestedTranslationLeaf(messages, 'nested.missing')).toBeNull();
        expect(getNestedTranslationLeaf(messages, 'nested.object')).toBeNull();
    });

    it('normalizes underscore locale tags like pt_BR identically to BCP-47 hyphen tags', () => {
        expect(isSupportedLocale('pt_BR')).toBe(true);
        expect(resolveLocale('pt_BR')).toBe('pt-BR');
        expect(resolveLocale('ru_RU')).toBe('ru');
        expect(resolveLocale('en_US')).toBe('en');
    });
});

function translator(locale: 'en' | 'fr' | 'ru'): TTranslateFn {
    return ((key: string) =>
        formatTranslationLeaf(
            key.split('.').reduce<unknown>((node, part) => (node as Record<string, unknown>)[part], LOCALE_MESSAGES[locale]) as string,
            undefined,
            locale,
        )) as TTranslateFn;
}

describe('formatBytes', () => {
    it('states a size with the language units and decimal separator', () => {
        expect(
            formatBytes(1536, {
                t: translator('fr'),
                locale: 'fr',
            }),
        ).toBe('1,50 Ko');
        expect(
            formatBytes(1536, {
                t: translator('en'),
                locale: 'en',
            }),
        ).toBe('1.50 KB');
        expect(
            formatBytes(5 * 1024 ** 3, {
                t: translator('ru'),
                locale: 'ru',
            }),
        ).toBe('5,00 ГБ');
        expect(
            formatBytes(1024 ** 4, {
                t: translator('en'),
                locale: 'en',
            }),
        ).toBe('1.00 TB');
        expect(
            formatBytes(512, {
                t: translator('en'),
                locale: 'en',
            }),
        ).toBe('512 B');
    });
});
