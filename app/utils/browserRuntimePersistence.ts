import {safeDecodeURIComponent} from '@app/utils/browserSafe';

/**
 * First-party browser state cookies read by Nuxt SSR (`useCookie`) on the
 * backend so the initial HTML already matches toolbar capabilities, UI scale,
 * install-hint dismissal, and Recent Files without post-hydration jumps.
 *
 * DO NOT REMOVE these cookies or migrate them back to localStorage-only state:
 * removing them breaks SSR first-paint parity and reintroduces menubar and
 * Start-page layout shifts.
 */
export const BROWSER_SSR_COOKIE_MAX_AGE_SECONDS = 60 * 60 * 24 * 180;
export const BROWSER_RECENT_FILES_STORAGE_KEY = 'evb-viewer:browser:recentFiles';
export const BROWSER_SETTINGS_STORAGE_KEY = 'evb-viewer:browser:settings';
export const BROWSER_INSTALL_HINT_COOKIE_KEY = 'evb_viewer_web_install_hint_dismissed';
export const BROWSER_INSTALL_HINT_STORAGE_KEY = 'evb-viewer:browser:installHintDismissed';
export const BROWSER_CAPABILITIES_COOKIE_KEY = 'evb_viewer_browser_capabilities';

export interface IBrowserCapabilitiesCookieSnapshot {
    ocr: boolean;
    scanCleanup: boolean;
}

const DEFAULT_BROWSER_CAPABILITIES: IBrowserCapabilitiesCookieSnapshot = {
    ocr: true,
    scanCleanup: true,
};

function getSecureCookieAttribute() {
    try {
        return typeof location !== 'undefined' && location.protocol === 'https:' ? '; Secure' : '';
    } catch {
        return '';
    }
}

export function writeBrowserCookie(name: string, value: string, maxAgeSeconds = BROWSER_SSR_COOKIE_MAX_AGE_SECONDS) {
    if (typeof document === 'undefined') {
        return;
    }
    try {
        document.cookie = `${name}=${encodeURIComponent(value)}; Path=/; Max-Age=${String(maxAgeSeconds)}; SameSite=Lax${getSecureCookieAttribute()}`;
    } catch {
        // Cookie writes may fail in restricted browser contexts; localStorage stays a fallback.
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

export function writeBrowserInstallHintCookie(dismissed: boolean) {
    if (dismissed) {
        writeBrowserCookie(BROWSER_INSTALL_HINT_COOKIE_KEY, '1');
    } else {
        expireBrowserCookie(BROWSER_INSTALL_HINT_COOKIE_KEY);
    }
}

/**
 * Parses the compact browser-capabilities SSR cookie (`ocr=0|1,sc=0|1`).
 * Defaults optimistically to `true` when absent so first-time visitors on both
 * SSR and static deployments render the settled toolbar with zero menubar jump.
 */
export function parseBrowserCapabilitiesCookie(raw: string | null | undefined): IBrowserCapabilitiesCookieSnapshot {
    if (!raw || typeof raw !== 'string') {
        return {...DEFAULT_BROWSER_CAPABILITIES};
    }
    const decoded = safeDecodeURIComponent(raw);
    if (!decoded) {
        return {...DEFAULT_BROWSER_CAPABILITIES};
    }
    const snapshot: IBrowserCapabilitiesCookieSnapshot = {...DEFAULT_BROWSER_CAPABILITIES};
    for (const part of decoded.split(',')) {
        const [key, value] = part.split('=');
        if (key === 'ocr' && (value === '0' || value === '1')) {
            snapshot.ocr = value === '1';
        } else if (key === 'sc' && (value === '0' || value === '1')) {
            snapshot.scanCleanup = value === '1';
        }
    }
    return snapshot;
}

export function serializeBrowserCapabilitiesCookie(capabilities: IBrowserCapabilitiesCookieSnapshot): string {
    return `ocr=${capabilities.ocr ? '1' : '0'},sc=${capabilities.scanCleanup ? '1' : '0'}`;
}

export function syncBrowserCapabilityCookie(partial: Partial<IBrowserCapabilitiesCookieSnapshot>) {
    const existingRaw = readBrowserCookieValue(BROWSER_CAPABILITIES_COOKIE_KEY);
    const current = parseBrowserCapabilitiesCookie(existingRaw);
    const next: IBrowserCapabilitiesCookieSnapshot = {
        ...current,
        ...partial,
    };
    const serialized = serializeBrowserCapabilitiesCookie(next);
    if (existingRaw !== serialized) {
        writeBrowserCookie(BROWSER_CAPABILITIES_COOKIE_KEY, serialized);
    }
}
