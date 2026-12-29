import { describe, expect, it } from 'vitest';
import { encodeTiff } from '@scripts/lib/raster-io-codec.mjs';
import { addJpegJfifDensity, readJpegJfifDensity } from '@pdf-core/addJpegJfifDensity';
import {
    normalizePdfPageRotation,
    normalizePdfUserUnit,
    resolvePdfPhysicalPageSize,
    resolvePdfRasterDimensions,
} from '@pdf-core/popplerPageGeometry';
import { readTiffResolutionDpi, rewriteTiffResolutionDpi } from '@pdf-core/tiffEncoding';

function buildMinimalJfifJpeg(dpi: number) {
    return new Uint8Array([
        0xff,
        0xd8,
        0xff,
        0xe0,
        0x00,
        0x10,
        0x4a,
        0x46,
        0x49,
        0x46,
        0x00,
        0x01,
        0x01,
        0x01,
        (dpi >> 8) & 0xff,
        dpi & 0xff,
        (dpi >> 8) & 0xff,
        dpi & 0xff,
        0x00,
        0x00,
        0xff,
        0xd9,
    ]);
}

function buildMinimalBigEndianTiff(dpi: number) {
    const bytes = new Uint8Array(8 + 2 + 3 * 12 + 4 + 16);
    const view = new DataView(bytes.buffer);
    // MM (big-endian), version 42, IFD offset 8.
    bytes[0] = 0x4d;
    bytes[1] = 0x4d;
    view.setUint16(2, 42, false);
    view.setUint32(4, 8, false);
    // 3 tags: XResolution (282), YResolution (283), ResolutionUnit (296).
    view.setUint16(8, 3, false);
    const xRationalOffset = 8 + 2 + 3 * 12 + 4;
    const yRationalOffset = xRationalOffset + 8;

    // Tag 282: RATIONAL (5), count 1.
    view.setUint16(10, 282, false);
    view.setUint16(12, 5, false);
    view.setUint32(14, 1, false);
    view.setUint32(18, xRationalOffset, false);

    // Tag 283: RATIONAL (5), count 1.
    view.setUint16(22, 283, false);
    view.setUint16(24, 5, false);
    view.setUint32(26, 1, false);
    view.setUint32(30, yRationalOffset, false);

    // Tag 296: SHORT (3), count 1, inline value 2 (inches) in upper 16 bits.
    view.setUint16(34, 296, false);
    view.setUint16(36, 3, false);
    view.setUint32(38, 1, false);
    view.setUint16(42, 2, false);

    // Next IFD offset = 0.
    view.setUint32(46, 0, false);

    // Rationals: dpi / 1.
    view.setUint32(xRationalOffset, dpi, false);
    view.setUint32(xRationalOffset + 4, 1, false);
    view.setUint32(yRationalOffset, dpi, false);
    view.setUint32(yRationalOffset + 4, 1, false);
    return bytes;
}

describe('popplerPageGeometry', () => {
    it('normalizes page rotations and UserUnit values', () => {
        expect(normalizePdfPageRotation(0)).toBe(0);
        expect(normalizePdfPageRotation(90)).toBe(90);
        expect(normalizePdfPageRotation(180)).toBe(180);
        expect(normalizePdfPageRotation(270)).toBe(270);
        expect(normalizePdfPageRotation(-90)).toBe(270);
        expect(normalizePdfPageRotation(450)).toBe(90);
        expect(normalizePdfPageRotation(360)).toBe(0);
        expect(normalizePdfPageRotation(Number.NaN)).toBe(0);

        expect(normalizePdfUserUnit(undefined)).toBe(1);
        expect(normalizePdfUserUnit(1)).toBe(1);
        expect(normalizePdfUserUnit(2)).toBe(2);
        expect(normalizePdfUserUnit(10)).toBe(10);
        expect(normalizePdfUserUnit(0)).toBe(1);
        expect(normalizePdfUserUnit(-2)).toBe(1);
        expect(normalizePdfUserUnit(Number.NaN)).toBe(1);
        expect(normalizePdfUserUnit(Number.POSITIVE_INFINITY)).toBe(1);
    });

    it('computes rotated physical page size and raster dimensions', () => {
        const page = {
            xPoints: 0,
            yPoints: 0,
            widthPoints: 200,
            heightPoints: 300,
            rotation: 90,
            userUnit: 2,
        };
        const physical = resolvePdfPhysicalPageSize(page);
        expect(physical).toMatchObject({
            widthPts: 600,
            heightPts: 400,
            rotation: 90,
            userUnit: 2,
            swapsAxes: true,
        });
        expect(resolvePdfRasterDimensions(page, 144)).toMatchObject({
            widthPx: 1200,
            heightPx: 800,
            popplerDpi: 288,
        });
    });

    it('rewrites and reads back JPEG JFIF and little/big-endian TIFF resolution tags accurately', () => {
        const jpeg = buildMinimalJfifJpeg(288);
        expect(readJpegJfifDensity(jpeg)).toEqual({ xDpi: 288, yDpi: 288 });
        const patchedJpeg = addJpegJfifDensity(jpeg, 144);
        expect(readJpegJfifDensity(patchedJpeg)).toEqual({ xDpi: 144, yDpi: 144 });

        const leTiff = encodeTiff(new Uint8Array([255, 0, 0, 255]), 1, 1, {
            dpiX: 288,
            dpiY: 288,
            resolutionUnit: 2,
        });
        expect(readTiffResolutionDpi(leTiff)).toEqual({ xDpi: 288, yDpi: 288 });
        const patchedLe = rewriteTiffResolutionDpi(leTiff, 144);
        expect(patchedLe).not.toBeNull();
        expect(readTiffResolutionDpi(patchedLe!)).toEqual({ xDpi: 144, yDpi: 144 });

        const beTiff = buildMinimalBigEndianTiff(288);
        expect(readTiffResolutionDpi(beTiff)).toEqual({ xDpi: 288, yDpi: 288 });
        const patchedBe = rewriteTiffResolutionDpi(beTiff, 144);
        expect(patchedBe).not.toBeNull();
        expect(readTiffResolutionDpi(patchedBe!)).toEqual({ xDpi: 144, yDpi: 144 });
    });
});
