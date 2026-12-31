import { describe, expect, it } from 'vitest';
import { compareNumericVersions } from '@scripts/release/assert-linux-glibc-baseline.mjs';

describe('Linux glibc release baseline', () => {
    it('orders numeric ABI versions without lexicographic mistakes', () => {
        expect(compareNumericVersions('2.9', '2.35')).toBeLessThan(0);
        expect(compareNumericVersions('2.38', '2.35')).toBeGreaterThan(0);
        expect(compareNumericVersions('2.35', '2.35.0')).toBe(0);
    });
});
