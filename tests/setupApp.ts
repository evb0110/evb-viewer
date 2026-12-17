import type { TLocale, TTranslateFn } from '@i18n-app';
import { beforeEach, vi } from 'vitest';
import { setBrowserPlatformApi } from '@app/utils/platform';
import { createPlatformApiFixture } from '@tests/helpers/createPlatformApiFixture';

const EN_TRANSLATION_KEYS_SYMBOL = Symbol.for('evb.test.enTranslationKeys');

async function loadEnTranslationKeys(): Promise<ReadonlySet<string>> {
    const cached: unknown = Reflect.get(process, EN_TRANSLATION_KEYS_SYMBOL);
    if (cached instanceof Set) {
        return cached as ReadonlySet<string>;
    }
    const [{ default: EN_MESSAGE_SCHEMA }, { flattenObject }] = await Promise.all([
        import('@i18n-app/messages/en'),
        import('es-toolkit/object'),
    ]);
    const keys = new Set(
        Object.entries(flattenObject(EN_MESSAGE_SCHEMA))
            .filter((entry) => typeof entry[1] === 'string')
            .map((entry) => entry[0]),
    );
    Reflect.set(process, EN_TRANSLATION_KEYS_SYMBOL, keys);
    return keys;
}

// Component tests read translation keys instead of English copy, and an
// unknown key fails the test. Tests that need real messages opt back in with
// `vi.mock('@app/utils/appLocaleRuntime', (importOriginal) => importOriginal())`.
vi.mock('@app/utils/appLocaleRuntime', async () => {
    const [{ ref }, enTranslationKeys] = await Promise.all([import('vue'), loadEnTranslationKeys()]);
    const translate = (key: string, rawParams?: number | Record<string, unknown>) => {
        if (!enTranslationKeys.has(key)) {
            throw new Error(`Unknown i18n key in test: "${key}"`);
        }
        if (typeof rawParams === 'number') {
            return `${key}:${rawParams}`;
        }
        if (rawParams && typeof rawParams === 'object') {
            return `${key}:${JSON.stringify(rawParams)}`;
        }
        return key;
    };
    const appTranslate: TTranslateFn = (key, ...args) => translate(key, args[0]);
    const appLocaleRuntime = {
        locale: ref<TLocale>('en'),
        getLocaleMessage: () => ({}),
        loadLocaleMessages: async () => {},
        setLocale: async () => {},
        translate,
    };
    return { appLocaleRuntime, appTranslate };
});

function installDefaultNuxtGlobals() {
    vi.stubGlobal('useRuntimeConfig', () => ({
        public: {
            analyticsEnabled: false,
            landingUrl: '',
            siteUrl: '',
        },
    }));
    vi.stubGlobal('useRoute', () => ({ path: '/' }));
}

installDefaultNuxtGlobals();

// The hosted app installs its platform implementation before any page mounts;
// component tests start from an inert browser fixture the same way.
beforeEach(() => {
    setBrowserPlatformApi(createPlatformApiFixture({ backend: 'browser' }));
    // Re-stub Nuxt globals per test because tests that call vi.unstubAllGlobals()
    // clear top-level stubs for subsequent tests in the same file or worker.
    installDefaultNuxtGlobals();
});
