import { safeDecodeURIComponent } from '@app/utils/browserSafe';

/**
 * Browser localStorage keys and legacy cookie names retained for one-release
 * migration cleanup after moving the viewer app to client-only SPA mode.
 */
export const BROWSER_RECENT_FILES_STORAGE_KEY = 'evb-viewer:browser:recentFiles';
export const BROWSER_SETTINGS_STORAGE_KEY = 'evb-viewer:browser:settings';
export const BROWSER_INSTALL_HINT_STORAGE_KEY = 'evb-viewer:browser:installHintDismissed';
export const BROWSER_INSTALL_HINT_COOKIE_KEY = 'evb_viewer_web_install_hint_dismissed';
export const BROWSER_CAPABILITIES_COOKIE_KEY = 'evb_viewer_browser_capabilities';

function getSecureCookieAttribute() {
    try {
        return typeof location !== 'undefined' && location.protocol === 'https:' ? '; Secure' : '';
    } catch {
        return '';
    }
}

export function expireBrowserCookie(name: string) {
    if (typeof document === 'undefined') {
        return;
    }
    try {
        document.cookie = `${name}=; Path=/; Max-Age=0; SameSite=Lax${getSecureCookieAttribute()}`;
    } catch {
        // Ignore restricted cookie contexts.
    }
}

export function readBrowserCookieValue(name: string): string | null {
    if (typeof document === 'undefined') {
        return null;
    }
    const prefix = `${name}=`;
    try {
        const rawCookie = document.cookie;
        if (typeof rawCookie !== 'string') {
            return null;
        }
        const entry = rawCookie
            .split(';')
            .map((part) => part.trim())
            .find((part) => part.startsWith(prefix));
        if (!entry) {
            return null;
        }
        return safeDecodeURIComponent(entry.slice(prefix.length));
    } catch {
        return null;
    }
}
