import type { IPlatformApi } from '@contracts/platformApi';
import { detectBrowserOnlyPlatform } from '@releaseSelection';

import { isInstalledAndroidApp } from '@app/platform/androidShell';

export { isInstalledAndroidApp };

let browserPlatformApi: IPlatformApi | null = null;

export async function loadBrowserPlatformApi() {
    browserPlatformApi ??= isInstalledAndroidApp()
        ? (await import('@app/platform/androidPlatformApi')).initializeAndroidPlatform()
        : (await import('@app/platform/browserPlatformApi')).browserPlatformApi;
    return browserPlatformApi;
}

// Full app updates on this platform go through the system installer.
// Older builds can also deliver a signed web bundle through the same API.
export function usesSystemUpdateInstaller() {
    return isInstalledAndroidApp();
}

// The installed Android shell shares the browser backend, but isn't a
// distribution page for the desktop app. Hosted browsers keep the offer,
// except on Windows before 10, which the desktop app does not support.
export function canOfferDesktopInstall() {
    return !isInstalledAndroidApp() && detectBrowserOnlyPlatform(navigator.userAgent) !== 'legacy-windows';
}

export async function notifyBrowserWorkspaceMounted() {
    if (isInstalledAndroidApp()) {
        await (await import('@app/platform/androidPlatformApi')).markBundleHealthy();
    }
}

/** Installs a browser platform implementation directly, for component tests. */
export function setBrowserPlatformApi(platformApi: IPlatformApi | null) {
    browserPlatformApi = platformApi;
}

export function hasElectronAPI() {
    return false;
}

export function isDesktopPlatformActive(electronApiAvailable = hasElectronAPI()) {
    return electronApiAvailable;
}

export function isBrowserPlatformActive(electronApiAvailable = hasElectronAPI()) {
    return !isDesktopPlatformActive(electronApiAvailable);
}

export function shouldPreferDesktopPlatform(
    _routePath: string | null | undefined,
    desktopRuntime = false,
    electronApiAvailable = hasElectronAPI(),
) {
    return electronApiAvailable || desktopRuntime;
}

export function getPlatformAPI(): IPlatformApi {
    if (!browserPlatformApi) {
        throw new Error('The browser platform API is used before the browser-platform plugin loaded it');
    }
    return browserPlatformApi;
}

/** The workspace fetches the engines a browser PDF open waits on once it is interactive; see `warmBrowserPdfOpenEngines`. */
export function requestBrowserPdfOpenEnginePrewarm() {
    if (typeof window === 'undefined' || shouldPreferDesktopPlatform(window.location.pathname)) {
        return;
    }
    void import('@app/platform/browserPlatformApi').then((platform) => platform.warmBrowserPdfOpenEngines()).catch(() => undefined);
}
