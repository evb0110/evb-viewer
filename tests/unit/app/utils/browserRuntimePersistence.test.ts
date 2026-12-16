import { afterEach, describe, expect, it, vi } from 'vitest';
import { BROWSER_CAPABILITIES_COOKIE_KEY, expireBrowserCookie, readBrowserCookieValue } from '@app/utils/browserRuntimePersistence';

describe('browserRuntimePersistence legacy cookie helpers', () => {
    afterEach(() => {
        vi.unstubAllGlobals();
    });

    it('reads and expires legacy browser cookies safely', () => {
        const cookieWrites: string[] = [];
        vi.stubGlobal('location', { protocol: 'https:' });
        vi.stubGlobal('document', {
            get cookie() {
                return `${BROWSER_CAPABILITIES_COOKIE_KEY}=ocr%3D1%2Csc%3D0`;
            },
            set cookie(value: string) {
                cookieWrites.push(value);
            },
        });

        expect(readBrowserCookieValue(BROWSER_CAPABILITIES_COOKIE_KEY)).toBe('ocr=1,sc=0');
        expireBrowserCookie(BROWSER_CAPABILITIES_COOKIE_KEY);
        expect(cookieWrites).toEqual([`${BROWSER_CAPABILITIES_COOKIE_KEY}=; Path=/; Max-Age=0; SameSite=Lax; Secure`]);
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
