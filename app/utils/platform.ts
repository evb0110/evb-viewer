import type { IPlatformApi } from '@contracts/platformApi';
import { getRawElectronPlatformApi, hasElectronPlatformBridge } from '@app/utils/electronPlatformBridge';
import { detectBrowserOnlyPlatform } from '@releaseSelection';

import type { TBrowserToolPanel } from '@app/platform/browser/browserToolWasmPaths';

declare const __EVB_ANDROID_SHELL__: boolean;

let browserPlatformApi: IPlatformApi | null = null;

export function isInstalledAndroidApp() {
    return typeof __EVB_ANDROID_SHELL__ !== 'undefined' && __EVB_ANDROID_SHELL__;
}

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
    return hasElectronPlatformBridge();
}

export function isDesktopPlatformActive(electronApiAvailable = hasElectronAPI()) {
    return electronApiAvailable;
}

export function isBrowserPlatformActive(electronApiAvailable = hasElectronAPI()) {
    return !isDesktopPlatformActive(electronApiAvailable);
}

export function isElectronRoutePath(path: string | null | undefined) {
    return path === '/electron' || path?.startsWith('/electron/') === true;
}

export function shouldPreferDesktopPlatform(
    routePath: string | null | undefined,
    desktopRuntime = false,
    electronApiAvailable = hasElectronAPI(),
) {
    // An Electron-shaped user agent is not a capability boundary. Embedded
    // browsers and automation hosts commonly expose it without installing the
    // preload bridge; only an explicit desktop route/runtime or a real bridge
    // may select the desktop platform.
    return electronApiAvailable || desktopRuntime || isElectronRoutePath(routePath);
}

export function resolveInitialDesktopRuntime(routePath: string | null | undefined, electronApiAvailable = hasElectronAPI()) {
    return shouldPreferDesktopPlatform(routePath, false, electronApiAvailable);
}

export function getPlatformAPI(): IPlatformApi {
    const platformApi = getRawElectronPlatformApi() ?? browserPlatformApi;
    if (!platformApi) {
        throw new Error('The browser platform API is used before the browser-platform plugin loaded it');
    }
    return platformApi;
}

/** The workspace fetches the engines a browser PDF open waits on once it is interactive; see `warmBrowserPdfOpenEngines`. */
export function requestBrowserPdfOpenEnginePrewarm() {
    if (typeof window === 'undefined' || shouldPreferDesktopPlatform(window.location.pathname)) {
        return;
    }
    void import('@app/platform/browserPlatformApi').then((platform) => platform.warmBrowserPdfOpenEngines()).catch(() => undefined);
}

export function requestBrowserToolPanelPrewarm(panel: TBrowserToolPanel, signal: AbortSignal) {
    if (typeof window === 'undefined' || shouldPreferDesktopPlatform(window.location.pathname) || signal.aborted) {
        return;
    }
    void import('@app/platform/browserPlatformApi')
        .then((platform) => platform.warmBrowserToolPanelEngines(panel, signal))
        .catch(() => undefined);
}
