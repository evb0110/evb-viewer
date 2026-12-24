import { describe, expect, it } from 'vitest';
import {
    resolveThumbnailHorizontalInsetsFromStyles,
    resolveThumbnailRasterWidth,
    type IThumbnailStyleLike,
} from '@app/modules/document-viewer/public';

function style(values: Record<string, string>): IThumbnailStyleLike {
    return {
        getPropertyValue(property: string) {
            return values[property] ?? '';
        },
    };
}

describe('pdfThumbnailRenderMetrics', () => {
    it('sums container padding and thumbnail padding with borders as separate insets', () => {
        const containerStyle = style({
            'padding-left': '10px',
            'padding-right': '14px',
        });
        const thumbnailStyle = style({
            'border-left-width': '1px',
            'border-right-width': '1px',
            'padding-left': '8px',
            'padding-right': '8px',
        });

        expect(resolveThumbnailHorizontalInsetsFromStyles(containerStyle, thumbnailStyle)).toEqual({
            containerHorizontalInset: 24,
            thumbnailHorizontalInset: 18,
        });
    });

    it('rounds raster widths up so a resized preview is never stretched past its bitmap', () => {
        expect(resolveThumbnailRasterWidth(218)).toBe(224);
        expect(resolveThumbnailRasterWidth(224)).toBe(224);
        expect(resolveThumbnailRasterWidth(225)).toBe(256);
        expect(resolveThumbnailRasterWidth(0)).toBe(32);
        expect(resolveThumbnailRasterWidth(218, 16)).toBe(224);
    });
});
