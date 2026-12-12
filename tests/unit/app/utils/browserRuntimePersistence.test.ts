import { afterEach, describe, expect, it, vi } from 'vitest';
import {
    BROWSER_CAPABILITIES_COOKIE_KEY,
    parseBrowserCapabilitiesCookie,
    readBrowserCookieValue,
} from '@app/utils/browserRuntimePersistence';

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

    it('returns null without throwing when document.cookie getter throws SecurityError', () => {
        vi.stubGlobal('document', {
            get cookie() {
                throw new DOMException('Blocked cookie access', 'SecurityError');
            },
        });

        expect(readBrowserCookieValue(BROWSER_CAPABILITIES_COOKIE_KEY)).toBeNull();
    });
});
