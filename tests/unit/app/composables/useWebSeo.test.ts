import type * as TViMockOriginalModule from '@app/composables/useTypedI18n';

import { afterEach, describe, expect, it, vi } from 'vitest';
import { ref } from 'vue';
import { useWebSeo } from '@app/composables/useWebSeo';

const activeLocale = ref('en');

vi.mock('@app/composables/useTypedI18n', async (importOriginal) => ({
    ...(await importOriginal<typeof TViMockOriginalModule>()),
    useTypedI18n: () => ({
        locale: activeLocale,
        t: (key: string) => key,
    }),
}));

const headInputs: unknown[] = [];

interface IHeadPayload {
    htmlAttrs: { lang: string };
    title: string;
    titleTemplate: (title?: string | null) => string;
}

function installHeadStub() {
    vi.stubGlobal('useHead', (input: unknown) => {
        headInputs.push(input);
    });
}

function headPayload(): IHeadPayload {
    const input = headInputs.at(-1);
    expect(typeof input).toBe('function');
    return (input as () => IHeadPayload)();
}

afterEach(() => {
    vi.unstubAllGlobals();
    headInputs.length = 0;
    activeLocale.value = 'en';
});

describe('useWebSeo', () => {
    it('tracks live locale and formats document titles without duplicating static SEO tags', () => {
        installHeadStub();
        activeLocale.value = 'fr';

        useWebSeo();

        const payload = headPayload();
        expect(payload.htmlAttrs).toEqual({ lang: 'fr' });
        expect(payload.title).toBe('seo.title');
        expect(payload.titleTemplate('Document.pdf')).toBe('Document.pdf — app.webTitle');
        expect(payload.titleTemplate('')).toBe('app.webTitle');
    });
});
