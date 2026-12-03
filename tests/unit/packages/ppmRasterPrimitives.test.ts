import {describe, expect, it} from 'vitest';
import {computePnmByteLength, createPpmRaster, encodePnmHeader, packRgbaRowToPnm, parsePnmHeader, writePpmTile} from '@ocr-core/ppmRaster';

describe('ppmRaster shared header and row-packing primitives', () => {
    it('encodes and parses canonical P5 and P6 headers with exact byte lengths', () => {
        const p6Header = encodePnmHeader(4097, 2049, 3);
        expect(new TextDecoder().decode(p6Header)).toBe('P6\n4097 2049\n255\n');
        const p6Layout = computePnmByteLength(4097, 2049, 3);
        expect(p6Layout.totalBytes).toBe(25_184_276);
        expect(parsePnmHeader(p6Header)).toEqual({
            format: 'P6',
            channels: 3,
            width: 4097,
            height: 2049,
            maxValue: 255,
            headerBytes: p6Header.byteLength,
            pixelBytes: 4097 * 2049 * 3,
            expectedTotalBytes: 25_184_276,
        });

        const p5Header = encodePnmHeader(120, 80, 1);
        expect(new TextDecoder().decode(p5Header)).toBe('P5\n120 80\n255\n');
        expect(parsePnmHeader(p5Header)).toEqual({
            format: 'P5',
            channels: 1,
            width: 120,
            height: 80,
            maxValue: 255,
            headerBytes: p5Header.byteLength,
            pixelBytes: 9600,
            expectedTotalBytes: p5Header.byteLength + 9600,
        });

        expect(parsePnmHeader(new TextEncoder().encode('P4\n10 10\n'))).toBeNull();
        expect(parsePnmHeader(new TextEncoder().encode('P6\n0 10\n255\n'))).toBeNull();
        expect(parsePnmHeader(new TextEncoder().encode('P6\n10 10\n65535\n'))).toBeNull();
    });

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
