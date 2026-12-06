import {describe, expect, it} from 'vitest';
import {createPpmRaster, encodePnmHeader, packRgbaRowToPnm, writePpmTile} from '@ocr-core/ppmRaster';

describe('ppmRaster shared header and row-packing primitives', () => {
    it('packs RGB and BT.601 grayscale rows identically between packRgbaRowToPnm and full-buffer writePpmTile', () => {
        const width = 5;
        const height = 3;
        const rgba = new Uint8ClampedArray(width * height * 4);
        for (let i = 0; i < width * height; i += 1) {
            rgba[i * 4] = (i * 37) & 0xff;
            rgba[i * 4 + 1] = (i * 73 + 11) & 0xff;
            rgba[i * 4 + 2] = (i * 109 + 29) & 0xff;
            rgba[i * 4 + 3] = 255;
        }

        for (const channels of [1, 3] as const) {
            const full = createPpmRaster(width, height, channels);
            writePpmTile(full, width, rgba, 0, 0, width, height);

            const streamed = new Uint8Array(full.image.byteLength);
            const header = encodePnmHeader(width, height, channels);
            streamed.set(header, 0);
            const rowBuf = new Uint8Array(width * channels);
            for (let row = 0; row < height; row += 1) {
                packRgbaRowToPnm(rgba, row * width * 4, width, channels, rowBuf, 0);
                streamed.set(rowBuf, header.byteLength + row * width * channels);
            }
            expect(streamed).toEqual(full.image);
        }
    });

    it('rejects out-of-bounds row packing slices', () => {
        const rgba = new Uint8ClampedArray(8);
        const out = new Uint8Array(3);
        expect(() => packRgbaRowToPnm(rgba, 0, 3, 3, out, 0)).toThrow(RangeError);
        expect(() => packRgbaRowToPnm(rgba, 0, 2, 3, out, 0)).toThrow(RangeError);
    });
});
