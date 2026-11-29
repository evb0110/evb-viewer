import {afterEach, describe, expect, it, vi} from 'vitest';
import {
    BROWSER_CAPABILITIES_COOKIE_KEY,
    BROWSER_SSR_COOKIE_MAX_AGE_SECONDS,
    parseBrowserCapabilitiesCookie,
    readBrowserCookieValue,
    serializeBrowserCapabilitiesCookie,
    syncBrowserCapabilityCookie,
} from '@app/utils/browserRuntimePersistence';

function stubCookies(initial = '', protocol: 'http:' | 'https:' = 'https:') {
    const writes: string[] = [];
    let current = initial;
    vi.stubGlobal('location', {protocol});
    vi.stubGlobal('document', {
        get cookie() {
            return current;
        },
        set cookie(value: string) {
            writes.push(value);
            const [pair] = value.split(';');
            if (pair) {
                current = pair;
            }
        },
    });
    return {
        writes,
        getCurrent: () => current,
    };
}

describe('browserRuntimePersistence capabilities cookie', () => {
    afterEach(() => {
        vi.unstubAllGlobals();
    });

    it('defaults optimistically to enabled capabilities when absent or malformed', () => {
        expect(parseBrowserCapabilitiesCookie(null)).toEqual({
            ocr: true,
            scanCleanup: true,
        });
        expect(parseBrowserCapabilitiesCookie('invalid')).toEqual({
            ocr: true,
            scanCleanup: true,
        });
    });

    it('round-trips encoded capability snapshots', () => {
        const serialized = serializeBrowserCapabilitiesCookie({
            ocr: false,
            scanCleanup: true,
        });
        expect(serialized).toBe('ocr=0,sc=1');
        expect(parseBrowserCapabilitiesCookie(encodeURIComponent(serialized))).toEqual({
            ocr: false,
            scanCleanup: true,
        });
    });

    it('persists capability probes to the SSR cookie and skips redundant writes', () => {
        const browser = stubCookies('', 'https:');

        syncBrowserCapabilityCookie({ocr: true});
        syncBrowserCapabilityCookie({scanCleanup: true});
        expect(browser.writes).toEqual([
            `${BROWSER_CAPABILITIES_COOKIE_KEY}=${encodeURIComponent('ocr=1,sc=1')}; Path=/; Max-Age=${String(BROWSER_SSR_COOKIE_MAX_AGE_SECONDS)}; SameSite=Lax; Secure`,
        ]);

        syncBrowserCapabilityCookie({scanCleanup: false});
        expect(browser.writes).toHaveLength(2);
        expect(browser.writes[1]).toBe(
            `${BROWSER_CAPABILITIES_COOKIE_KEY}=${encodeURIComponent('ocr=1,sc=0')}; Path=/; Max-Age=${String(BROWSER_SSR_COOKIE_MAX_AGE_SECONDS)}; SameSite=Lax; Secure`,
        );
    });

    it('returns null without throwing when document.cookie getter throws SecurityError', () => {
        vi.stubGlobal('document', {
            get cookie() {
                throw new DOMException('Blocked cookie access', 'SecurityError');
            },
        });

        expect(readBrowserCookieValue(BROWSER_CAPABILITIES_COOKIE_KEY)).toBeNull();
    });
});
