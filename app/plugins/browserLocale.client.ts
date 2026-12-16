import { BrowserLogger } from '@app/utils/browserLogger';
import { readBrowserInitialSettingsSnapshot } from '@app/utils/browserSettingsPersistence';
import { readNuxtI18nLocale } from '@app/utils/createPluginTranslate';
import { hasElectronPlatformBridge } from '@app/utils/electronPlatformBridge';
import { isElectronRoutePath } from '@app/utils/platform';

export default defineNuxtPlugin({
    name: 'browser-locale',
    dependsOn: ['i18n:plugin'],
    async setup(nuxtApp) {
        if (typeof window === 'undefined' || hasElectronPlatformBridge() || isElectronRoutePath(window.location.pathname)) {
            return;
        }
        const targetLocale = readBrowserInitialSettingsSnapshot().locale;
        const i18n: unknown = nuxtApp.$i18n;
        if (!i18n || typeof i18n !== 'object' || readNuxtI18nLocale(i18n) === targetLocale) {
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
