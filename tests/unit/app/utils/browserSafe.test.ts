import { afterEach, describe, expect, it, vi } from 'vitest';
import { safeDecodeURIComponent, safeGetSessionStorageItem } from '@app/utils/browserSafe';

afterEach(() => {
    vi.restoreAllMocks();
    vi.unstubAllGlobals();
});

describe('safeDecodeURIComponent', () => {
    it('returns null for malformed percent encoding', () => {
        expect(safeDecodeURIComponent('%E0%A4%A')).toBeNull();
    });
});

describe('session storage safe helpers', () => {
    it('treats throwing storage reads as missing state', () => {
        vi.stubGlobal('window', {
            sessionStorage: {
                getItem: () => {
                    throw new Error('blocked');
                },
            },
        });

        expect(safeGetSessionStorageItem('key')).toBeNull();
    });
});
