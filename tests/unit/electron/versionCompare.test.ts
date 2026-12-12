import { describe, expect, it } from 'vitest';
import { compareVersions } from '@electron/updates/versionCompare';

describe('versionCompare', () => {
    it.each([
        ['1.2.0-beta.2', '1.2.0-beta.10'],
        ['1.2.0-beta', '1.2.0'],
    ])('orders %s before %s', (left, right) => {
        expect(compareVersions(left, right)).toBeLessThan(0);
        expect(compareVersions(right, left)).toBeGreaterThan(0);
    });

    it('ignores build metadata for precedence', () => {
        expect(compareVersions('1.2.0+build.1', '1.2.0+build.2')).toBe(0);
    });
});
