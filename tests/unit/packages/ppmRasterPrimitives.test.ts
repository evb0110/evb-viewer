import {describe, expect, it} from 'vitest';
import {createPpmRaster, encodePnm, isBilevelPnm, packRgbaRowToPnm, parsePnmHeader, readPnmSize, writePpmTile} from '@ocr-core/ppmRaster';

describe('ppmRaster shared header and row-packing primitives', () => {
    it.each([
        {format: 'P5', channels: 1 as const, bytes: [77, 149, 29]},
        {format: 'P6', channels: 3 as const, bytes: [255, 0, 0, 0, 255, 0, 0, 0, 255]},
    ])('packs a $format subrange without touching the neighboring bytes', ({channels, bytes}) => {
        const rgba = Uint8ClampedArray.of(21, 22, 23, 24, 255, 0, 0, 33, 0, 255, 0, 66, 0, 0, 255, 99, 71, 72, 73, 74);
        const target = new Uint8Array(bytes.length + 2).fill(123);

        packRgbaRowToPnm(rgba, 4, 3, channels, target, 1);

        expect(target).toEqual(Uint8Array.of(123, ...bytes, 123));
    });

    it('places an off-origin tile at pixel six of a four-pixel-wide page', () => {
        const raster = createPpmRaster(4, 2, 1);
        writePpmTile(raster, 4, Uint8ClampedArray.of(255, 255, 255, 255), 2, 1, 1, 1);

        expect(raster.image).toEqual(Uint8Array.of(...new TextEncoder().encode('P5\n4 2\n255\n'), 0, 0, 0, 0, 0, 0, 255, 0));
    });

    it('rejects a short RGBA source with enough room for the RGB output', () => {
        expect(() => packRgbaRowToPnm(new Uint8Array(8), 0, 3, 3, new Uint8Array(9))).toThrow('RGBA source slice is out of bounds');
    });

    it('rejects a short destination with a complete RGBA source', () => {
        expect(() => packRgbaRowToPnm(new Uint8Array(8), 0, 2, 3, new Uint8Array(3))).toThrow('Netpbm target row buffer is out of bounds');
    });

    it('rejects a short pixel payload when encoding a page', () => {
        expect(() => encodePnm(2, 1, 1, Uint8Array.of(255))).toThrow('OCR page pixels do not match the page size');
    });

    it('rejects a valid PGM preceded by a stray byte', () => {
        const pgm = new TextEncoder().encode('P5\n1 1\n255\n\x00');
        expect(parsePnmHeader(pgm)).toMatchObject({width: 1, height: 1});
        expect(readPnmSize(pgm)).toEqual({width: 1, height: 1});

        const prefixed = Uint8Array.of(88, ...pgm);
        expect(parsePnmHeader(prefixed)).toBeNull();
        expect(() => readPnmSize(prefixed)).toThrow('OCR page raster is not a binary PGM or PPM');
    });

    it('rejects a valid PBM preceded by a stray byte during bilevel detection', () => {
        const pbm = Uint8Array.of(...new TextEncoder().encode('P4\n2 1\n'), 0b10000000);
        expect(isBilevelPnm(Uint8Array.of(88, ...pbm))).toBe(false);
    });

    it.each([
        {label: 'a P5 with a gray sample', header: 'P5\n3 1\n255\n', pixels: [0, 127, 255], bilevel: false},
        {label: 'a P5 with black and white samples', header: 'P5\n2 1\n255\n', pixels: [0, 255], bilevel: true},
        {label: 'a P5 with a two-digit width', header: 'P5\n10 1\n255\n', pixels: [0, 255, 0, 255, 0, 255, 0, 255, 0, 255], bilevel: true},
        {label: 'a P4 with packed bits and no max value', header: 'P4\n2 1\n', pixels: [0b10000000], bilevel: true},
        {label: 'an all-white P6', header: 'P6\n1 1\n255\n', pixels: [255, 255, 255], bilevel: false},
        {label: 'a 16-bit P5', header: 'P5\n2 1\n65535\n', pixels: [0, 0, 255, 255], bilevel: false},
    ])('classifies $label as bilevel=$bilevel', ({header, pixels, bilevel}) => {
        expect(isBilevelPnm(Uint8Array.of(...new TextEncoder().encode(header), ...pixels))).toBe(bilevel);
    });
});
