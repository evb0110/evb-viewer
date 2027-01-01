import { describe, expect, it } from 'vitest';
import { toCanonicalTextMarkupRect } from '@app/modules/pdf-viewer/engine/annotation-geometry/canonicalTextMarkupGeometry';
import { normalizeMarkerRectBounds } from '@app/modules/pdf-viewer/engine/annotation-geometry/pdfMarkerRect';
import { MIN_MARKER_RECT_SIZE, toMarkerRectFromPdfRect } from '@app/modules/pdf-viewer/engine/annotation-geometry/toMarkerRectFromPdfRect';

describe('canonical text markup geometry', () => {
    it('widens a fragment narrower than the minimum around its centre', () => {
        const canonical = toCanonicalTextMarkupRect({
            left: 0.5,
            top: 0.25,
            width: 0.0009,
            height: 0.02,
        });

        expect(canonical?.width).toBeCloseTo(MIN_MARKER_RECT_SIZE, 10);
        expect(canonical!.left + canonical!.width / 2).toBeCloseTo(0.5 + 0.00045, 6);
    });

    it('keeps a rect that overhangs the page inside the page box', () => {
        const canonical = toCanonicalTextMarkupRect({
            left: 0.94,
            top: 0.25,
            width: 0.09,
            height: 0.02,
        });

        expect(canonical).toEqual({
            left: 0.94,
            top: 0.25,
            width: 0.06,
            height: 0.02,
        });
    });

    it('returns null when an off-page rect clamps to zero area at the right or bottom edge', () => {
        expect(normalizeMarkerRectBounds({ left: 1, top: 0.2, right: 1.1, bottom: 0.3 }, { clampSizeToRemaining: true })).toBeNull();
        expect(toMarkerRectFromPdfRect([620, 100, 660, 140], [0, 0, 600, 800])).toBeNull();
    });
});
