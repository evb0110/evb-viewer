import { appLocaleRuntime } from '@app/utils/appLocaleRuntime';
import { BrowserLogger } from '@app/utils/browserLogger';
import { readBrowserInitialSettingsSnapshot } from '@app/utils/browserSettingsPersistence';
import { hasElectronPlatformBridge } from '@app/utils/electronPlatformBridge';
import { isElectronRoutePath } from '@app/utils/platform';

// The hosted web app applies its persisted locale before mount so the first
// paint is already localized; the desktop shell applies it once settings load.
async function applyInitialBrowserLocale() {
    const targetLocale = readBrowserInitialSettingsSnapshot().locale;
    if (appLocaleRuntime.locale.value === targetLocale) {
        return;
    }
    try {
        await appLocaleRuntime.setLocale(targetLocale);
    } catch (error) {
        BrowserLogger.warn('i18n', 'Failed to apply initial browser locale before mount', error);
    }
}

export default defineNuxtPlugin({
    name: 'locale',
    async setup() {
        if (!hasElectronPlatformBridge() && !isElectronRoutePath(window.location.pathname)) {
            await applyInitialBrowserLocale();
        }
        // Browser integration tests and the landing film recorder switch and
        // read the interface language through this handle.
        return { provide: { localeRuntime: appLocaleRuntime } };
    },
});
