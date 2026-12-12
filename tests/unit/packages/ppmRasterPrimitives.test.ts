import { describe, expect, it } from 'vitest';
import {
    composeOcrAffines,
    createPpmRaster,
    encodePnm,
    isBilevelPnm,
    packRgbaRowToPnm,
    parsePnmHeader,
    quarterTurnInverseAffine,
    readPnmSize,
    reducePnmForReread,
    rotatePnmQuarterTurns,
    writePpmTile,
} from '@ocr-core/ppmRaster';

describe('ppmRaster shared header and row-packing primitives', () => {
    it.each([1 as const, 3 as const])('reduces a %i-channel page without mutating the retained raster', (channels) => {
        const ramp = (levels: number[]) => Uint8Array.from(levels.flatMap((level) => (channels === 1 ? [level] : [level, 255 - level, 0])));
        const original = encodePnm(5, 1, channels, ramp([0, 40, 80, 120, 160]));
        const source = original.slice();
        expect(reducePnmForReread(source)).toEqual(encodePnm(4, 1, channels, ramp([5, 55, 105, 155])));
        expect(source).toEqual(original);
        expect(() => reducePnmForReread(source.subarray(0, -1))).toThrow('Invalid OCR reread raster');
    });

    it.each([
        { format: 'P5', channels: 1 as const, bytes: [77, 149, 29] },
        { format: 'P6', channels: 3 as const, bytes: [255, 0, 0, 0, 255, 0, 0, 0, 255] },
    ])('packs a $format subrange without touching the neighboring bytes', ({ channels, bytes }) => {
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
        expect(parsePnmHeader(pgm)).toMatchObject({ width: 1, height: 1 });
        expect(readPnmSize(pgm)).toEqual({ width: 1, height: 1 });

        const prefixed = Uint8Array.of(88, ...pgm);
        expect(parsePnmHeader(prefixed)).toBeNull();
        expect(() => readPnmSize(prefixed)).toThrow('OCR page raster is not a binary PGM or PPM');
    });

    it('rejects a valid PBM preceded by a stray byte during bilevel detection', () => {
        const pbm = Uint8Array.of(...new TextEncoder().encode('P4\n2 1\n'), 0b10000000);
        expect(isBilevelPnm(Uint8Array.of(88, ...pbm))).toBe(false);
    });

    it.each([
        { label: 'a P5 with a gray sample', header: 'P5\n3 1\n255\n', pixels: [0, 127, 255], bilevel: false },
        { label: 'a P5 with black and white samples', header: 'P5\n2 1\n255\n', pixels: [0, 255], bilevel: true },
        {
            label: 'a P5 with a two-digit width',
            header: 'P5\n10 1\n255\n',
            pixels: [0, 255, 0, 255, 0, 255, 0, 255, 0, 255],
            bilevel: true,
        },
        { label: 'a P4 with packed bits and no max value', header: 'P4\n2 1\n', pixels: [0b10000000], bilevel: true },
        { label: 'an all-white P6', header: 'P6\n1 1\n255\n', pixels: [255, 255, 255], bilevel: false },
        { label: 'a 16-bit P5', header: 'P5\n2 1\n65535\n', pixels: [0, 0, 255, 255], bilevel: false },
    ])('classifies $label as bilevel=$bilevel', ({ header, pixels, bilevel }) => {
        expect(isBilevelPnm(Uint8Array.of(...new TextEncoder().encode(header), ...pixels))).toBe(bilevel);
    });

    it.each([1 as const, 3 as const])(
        'rotates %i-channel PNM quarter-turns and matches quarterTurnInverseAffine pixel centers',
        (channels) => {
            const srcW = 3;
            const srcH = 2;
            // Distinct pixel value per (x, y) cell so any transposition/flip is caught immediately.
            const srcPixels = new Uint8Array(srcW * srcH * channels);
            for (let y = 0; y < srcH; y += 1) {
                for (let x = 0; x < srcW; x += 1) {
                    const base = (y * srcW + x) * channels;
                    const val = (y * 10 + x + 1) * 10;
                    for (let c = 0; c < channels; c += 1) {
                        srcPixels[base + c] = val + c;
                    }
                }
            }
            const srcPnm = encodePnm(srcW, srcH, channels, srcPixels);
            for (const detectedDegrees of [90, 180, 270] as const) {
                const correction = ((360 - detectedDegrees) % 360) as 90 | 180 | 270;
                const rotated = rotatePnmQuarterTurns(srcPnm, correction);
                expect(rotated).not.toBeNull();
                const parsed = parsePnmHeader(rotated!.bytes)!;
                expect(parsed.width).toBe(rotated!.width);
                expect(parsed.height).toBe(rotated!.height);
                const [a, b, c, d, e, f] = quarterTurnInverseAffine(srcW, srcH, detectedDegrees);
                for (let dy = 0; dy < rotated!.height; dy += 1) {
                    for (let dx = 0; dx < rotated!.width; dx += 1) {
                        const sx = Math.floor(a * (dx + 0.5) + c * (dy + 0.5) + e);
                        const sy = Math.floor(b * (dx + 0.5) + d * (dy + 0.5) + f);
                        for (let ch = 0; ch < channels; ch += 1) {
                            const got = rotated!.bytes[parsed.headerBytes + (dy * rotated!.width + dx) * channels + ch];
                            const want = srcPixels[(sy * srcW + sx) * channels + ch];
                            expect(got).toBe(want);
                        }
                    }
                }
                // Four consecutive 90-degree rotations return the exact original bytes.
                if (correction === 90) {
                    let cur = srcPnm;
                    for (let turn = 0; turn < 4; turn += 1) {
                        cur = rotatePnmQuarterTurns(cur, 90)!.bytes;
                    }
                    expect(cur).toEqual(srcPnm);
                }
            }
        },
    );

    it('composes two OCR affines outer(inner(x, y)) accurately', () => {
        const outer: [number, number, number, number, number, number] = [1, 0, 0, 1, 12, -8];
        const inner = quarterTurnInverseAffine(100, 200, 90);
        const combined = composeOcrAffines(outer, inner);
        const [a, b, c, d, e, f] = combined;
        // (10, 20) -> inner (80, 10) -> outer (92, 2)
        expect(a * 10 + c * 20 + e).toBe(92);
        expect(b * 10 + d * 20 + f).toBe(2);
    });
});
