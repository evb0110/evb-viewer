import { DEFAULT_LOCALE, resolveLocale, type TLocale } from '@i18n-core';
import { BrowserLogger } from '@app/utils/browserLogger';
import { readBrowserInitialSettingsSnapshot } from '@app/utils/browserSettingsPersistence';
import { readNuxtI18nLocale } from '@app/utils/createPluginTranslate';
import { hasElectronPlatformBridge } from '@app/utils/electronPlatformBridge';
import { getDefaultLocaleMessages, loadAppLocaleMessages } from '@app/utils/loadAppLocaleMessages';
import { isElectronRoutePath } from '@app/utils/platform';

export default defineNuxtPlugin({
    name: 'browser-locale',
    dependsOn: ['i18n:plugin'],
    async setup(nuxtApp) {
        const i18n: unknown = nuxtApp.$i18n;
        if (!i18n || typeof i18n !== 'object') {
            return;
        }

        const setLocaleMessage: unknown = Reflect.get(i18n, 'setLocaleMessage');
        const originalSetLocale: unknown = Reflect.get(i18n, 'setLocale');
        const loadedLocales = new Set<TLocale>();

        if (typeof setLocaleMessage === 'function') {
            Reflect.apply(setLocaleMessage, i18n, [DEFAULT_LOCALE, getDefaultLocaleMessages()]);
            loadedLocales.add(DEFAULT_LOCALE);
        }

        const ensureLocaleLoaded = async (locale: string) => {
            const resolved = resolveLocale(locale);
            if (loadedLocales.has(resolved) || typeof setLocaleMessage !== 'function') {
                return;
            }
            const messages = await loadAppLocaleMessages(resolved);
            Reflect.apply(setLocaleMessage, i18n, [resolved, messages]);
            loadedLocales.add(resolved);
        };

        Reflect.set(i18n, 'loadLocaleMessages', ensureLocaleLoaded);
        if (typeof originalSetLocale === 'function') {
            Reflect.set(i18n, 'setLocale', async (locale: string) => {
                await ensureLocaleLoaded(locale);
                await Reflect.apply(originalSetLocale, i18n, [resolveLocale(locale)]);
            });
        }

        if (typeof window === 'undefined' || hasElectronPlatformBridge() || isElectronRoutePath(window.location.pathname)) {
            return;
        }
        const targetLocale = readBrowserInitialSettingsSnapshot().locale;
        if (readNuxtI18nLocale(i18n) === targetLocale) {
            return;
        }
        const setLocale: unknown = Reflect.get(i18n, 'setLocale');
        if (typeof setLocale !== 'function') {
            return;
        }
        try {
            await Reflect.apply(setLocale, i18n, [targetLocale]);
        } catch (error) {
            BrowserLogger.warn('i18n', 'Failed to apply initial browser locale before mount', error);
        }
    },
});
