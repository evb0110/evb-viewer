import { describe, expect, it } from 'vitest';
import { assertCaptureImageBudget, CAPTURE_MAX_EDGE_PX, CAPTURE_MAX_PIXELS } from '@contracts/imageExportPlatformFeature';
import { normalizeImageExportFileName } from '@pdf-core/imageExportFileName';

describe('capture image budget', () => {
    it('accepts sizes up to the 4096 edge and 16 Mi-pixel limit and rejects larger captures', () => {
        expect(CAPTURE_MAX_PIXELS).toBe(CAPTURE_MAX_EDGE_PX * CAPTURE_MAX_EDGE_PX);
        expect(() => assertCaptureImageBudget(CAPTURE_MAX_EDGE_PX, CAPTURE_MAX_EDGE_PX)).not.toThrow();
        expect(() => assertCaptureImageBudget(CAPTURE_MAX_EDGE_PX + 1, 1)).toThrow('Capture exceeds the 4096 edge or 16 Mi-pixel limit');
        expect(() => assertCaptureImageBudget(1, CAPTURE_MAX_EDGE_PX + 1)).toThrow('Capture exceeds the 4096 edge or 16 Mi-pixel limit');
    });
});

describe('image export filename suggestions', () => {
    it.each([
        ['doc.png', 'doc.tif'],
        ['doc.TIF', 'doc.TIF'],
    ])('suggests %s as %s before choosing a TIFF destination', (name, expected) => {
        expect(normalizeImageExportFileName(name, 'tiff')).toBe(expected);
    });
});
