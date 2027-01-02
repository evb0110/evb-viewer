import { describe, expect, it } from 'vitest';
import { normalizePdfPageRotation } from '@pdf-core/pdfPageRotation';

describe('normalizePdfPageRotation', () => {
    it('normalizes quarter-turn PDF page rotations', () => {
        expect(normalizePdfPageRotation(0)).toBe(0);
        expect(normalizePdfPageRotation(90)).toBe(90);
        expect(normalizePdfPageRotation(180)).toBe(180);
        expect(normalizePdfPageRotation(270)).toBe(270);
        expect(normalizePdfPageRotation(-90)).toBe(270);
        expect(normalizePdfPageRotation(450)).toBe(90);
        expect(normalizePdfPageRotation(360)).toBe(0);
        expect(normalizePdfPageRotation(Number.NaN)).toBe(0);
    });
});
