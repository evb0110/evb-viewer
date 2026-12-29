import { describe, expect, it } from 'vitest';
import { shouldPreferDesktopPlatform } from '@app/utils/platform';

describe('platform runtime detection', () => {
    it('prefers the desktop platform only when runtime state or the bridge requires it', () => {
        expect(shouldPreferDesktopPlatform('/', true, false)).toBe(true);
        expect(shouldPreferDesktopPlatform('/', false, true)).toBe(true);
        expect(shouldPreferDesktopPlatform('/', false, false)).toBe(false);
    });
});
