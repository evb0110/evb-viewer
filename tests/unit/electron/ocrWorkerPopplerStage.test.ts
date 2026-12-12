import {describe, expect, it} from 'vitest';
import {planOcrPageRaster} from '@electron/features/ocr/pipeline/popplerStage';

describe('OCR raster admission before rendering (SRCH-006)', () => {
    it('budgets missing geometry at physical DPI and refuses oversized pages before probing', () => {
        expect(
            planOcrPageRaster(
                {
                    width: 8.5,
                    height: 11,
                },
                300,
            ),
        ).toEqual({
            hostProbeReason: 'missing-geometry',
            rasterBytes: 2550 * 3300 * 3 + 64,
        });
        expect(planOcrPageRaster({width: 140, height: 1}, 300).hostRefusal).toMatchObject({
            reason: 'raster-too-large',
            widthPx: 42000,
            heightPx: 300,
        });
        expect(planOcrPageRaster({width: 24, height: 36}, 300).hostRefusal).toMatchObject({
            reason: 'raster-too-large',
            widthPx: 7200,
            heightPx: 10800,
        });
    });
});
