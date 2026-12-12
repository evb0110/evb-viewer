import { describe, expect, it } from 'vitest';
import { ZOOM } from '@app/constants/pdfLayout';
import { clampPdfManualZoom, resolvePdfZoomScale } from '@app/modules/pdf-viewer/runtime/zoom/resolvePdfZoomScale';

describe('resolvePdfZoomScale', () => {
    it('uses the manual fallback only for non-finite zoom values', () => {
        expect(clampPdfManualZoom(Number.NaN)).toBe(1);
        expect(clampPdfManualZoom(Number.POSITIVE_INFINITY)).toBe(1);
        expect(clampPdfManualZoom(Number.NEGATIVE_INFINITY)).toBe(1);
    });

    it('applies the same manual clamp through the zoom resolver', () => {
        expect(
            resolvePdfZoomScale({
                zoomMode: 'custom',
                fitMode: 'width',
                manualZoom: 0,
                fitScale: 1,
            }),
        ).toEqual({
            mode: 'custom',
            fitMode: 'width',
            effectiveScale: ZOOM.MIN,
        });
    });
});
