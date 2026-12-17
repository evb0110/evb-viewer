import { createLocaleRuntime, resolveLocale, splitMessageTemplate, type TLocale, type TLocaleMessages } from '@i18n-core';
import { describe, expect, it, vi } from 'vitest';
import { effect, shallowRef } from 'vue';

function deferred<TValue>() {
    let resolve!: (value: TValue) => void;
    const promise = new Promise<TValue>((settle) => {
        resolve = settle;
    });
    return { promise, resolve };
}

function createTestRuntime(loadMessages: (locale: TLocale) => Promise<TLocaleMessages>) {
    return createLocaleRuntime<TLocale>({
        defaultLocale: 'en',
        defaultMessages: { greeting: 'Hello {name}', onlyEnglish: 'English only', files: '{count} file | {count} files' },
        resolveLocale,
        loadMessages,
        createCell: shallowRef,
    });
}

describe('locale runtime', () => {
    it('loads a locale once, switches after its messages arrive, and falls back to English per key', async () => {
        const ru = deferred<TLocaleMessages>();
        const loadMessages = vi.fn(() => ru.promise);
        const runtime = createTestRuntime(loadMessages);
        const rendered: string[] = [];
        effect(() => {
            rendered.push(runtime.translate('greeting', { name: 'Ann' }));
        });

        const switching = runtime.setLocale('ru-RU');
        void runtime.loadLocaleMessages('ru');
        expect(loadMessages).toHaveBeenCalledTimes(1);
        expect(runtime.locale.value).toBe('en');
        expect(rendered.at(-1)).toBe('Hello Ann');

        ru.resolve({ greeting: 'Привет, {name}' });
        await switching;

        expect(runtime.locale.value).toBe('ru');
        expect(rendered.at(-1)).toBe('Привет, Ann');
        expect(runtime.translate('onlyEnglish')).toBe('English only');
        expect(runtime.translate('missing.key')).toBe('missing.key');
        expect(runtime.translate('files', 2)).toBe('2 files');
    });

    it('keeps the most recent choice when an earlier locale finishes loading later', async () => {
        const fr = deferred<TLocaleMessages>();
        const runtime = createTestRuntime((locale) => (locale === 'fr' ? fr.promise : Promise.resolve({ greeting: 'Hallo {name}' })));

        const slow = runtime.setLocale('fr');
        await runtime.setLocale('de');
        fr.resolve({ greeting: 'Bonjour {name}' });
        await slow;

        expect(runtime.locale.value).toBe('de');
        expect(runtime.getLocaleMessage('fr')).toEqual({ greeting: 'Bonjour {name}' });
    });

    it('retries a locale whose messages failed to load', async () => {
        const loadMessages = vi.fn<(locale: TLocale) => Promise<TLocaleMessages>>();
        loadMessages.mockRejectedValueOnce(new Error('offline')).mockResolvedValueOnce({ greeting: 'Hola {name}' });
        const runtime = createTestRuntime(loadMessages);

        await expect(runtime.setLocale('es')).rejects.toThrow('offline');
        expect(runtime.locale.value).toBe('en');
        await runtime.setLocale('es');

        expect(runtime.translate('greeting', { name: 'Ana' })).toBe('Hola Ana');
    });

    it('splits a template around its placeholders and keeps their source text', () => {
        expect(splitMessageTemplate('Processing pages: {processed}/{total} completed')).toEqual([
            { kind: 'text', text: 'Processing pages: ' },
            { kind: 'placeholder', name: 'processed', text: '{processed}' },
            { kind: 'text', text: '/' },
            { kind: 'placeholder', name: 'total', text: '{total}' },
            { kind: 'text', text: ' completed' },
        ]);
        expect(splitMessageTemplate('{author}')).toEqual([{ kind: 'placeholder', name: 'author', text: '{author}' }]);
    });
});
