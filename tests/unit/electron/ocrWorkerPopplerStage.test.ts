import {describe, expect, it} from 'vitest';
import {createOcrRasterRenderLimits} from '@electron/features/ocr/pipeline/popplerStage';

describe('OCR raster admission before rendering (SRCH-006)', () => {
    it('derives pre-render raster limits from the page size and target DPI', () => {
        expect(
            createOcrRasterRenderLimits(
                {
                    width: 8.5,
                    height: 11,
                },
                300,
            ),
        ).toEqual({
            expectedWidthPx: 2550,
            expectedHeightPx: 3300,
            maxPixels: 45_000_000,
            maxDimensionPx: 40_000,
        });
    });
});
