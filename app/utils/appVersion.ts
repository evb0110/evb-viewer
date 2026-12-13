import { getRawElectronPlatformApi } from '@app/utils/electronPlatformBridge';

function readRuntimeConfigAppVersion(): string {
    if (typeof useRuntimeConfig !== 'function') {
        return '';
    }
    try {
        const value: unknown = useRuntimeConfig().public.appVersion;
        return typeof value === 'string' ? value.trim() : '';
    } catch {
        return '';
    }
}

/**
 * Single renderer owner for the application version.
 *
 * On desktop, Electron main passes its display version synchronously through
 * preload (`startupAppVersion`), so every renderer surface stays locked to
 * `app.getVersion()` and cannot diverge from the About dialog or updater.
 * On web, hosted, and extension builds without an Electron bridge, falls back
 * to Nuxt's `runtimeConfig.public.appVersion`.
 */
export function resolveRendererAppVersion(fallbackVersion?: string): string {
    const desktopVersion = getRawElectronPlatformApi()?.startupAppVersion?.trim();
    if (desktopVersion) {
        return desktopVersion;
    }
    const runtimeVersion = readRuntimeConfigAppVersion();
    if (runtimeVersion) {
        return runtimeVersion;
    }
    return fallbackVersion?.trim() ?? '';
}
