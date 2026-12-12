import { describe, expect, it } from 'vitest';
import UTIF from 'utif';
import { addJpegJfifDensity, readJpegJfifDensity } from '@pdf-core/addJpegJfifDensity';
import {
    isPdfRasterWithinLimits,
    normalizePdfPageRotation,
    normalizePdfUserUnit,
    planPdfRasterRequest,
    resolvePdfPhysicalPageSize,
    resolvePdfRasterDimensions,
    resolvePdfRasterRequest,
    resolvePopplerPageRenderPlan,
    type IPdfPageBoxGeometry,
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

    it('uses mediabox without -cropbox or slice flags for uncropped and disjoint-crop pages', () => {
        const uncropped: IPdfPageBoxGeometry = {
            xPoints: 0,
            yPoints: 0,
            widthPoints: 200,
            heightPoints: 300,
            mediaXPoints: 0,
            mediaYPoints: 0,
            mediaWidthPoints: 200,
            mediaHeightPoints: 300,
            rotation: 0,
            userUnit: 2,
        };
        const uncroppedPlan = resolvePopplerPageRenderPlan(uncropped, 144);
        expect(uncroppedPlan.kind).toBe('mediabox');
        expect(uncroppedPlan.popplerDpi).toBe(288);
        expect(uncroppedPlan.widthPx).toBe(800);
        expect(uncroppedPlan.heightPx).toBe(1200);

        const disjoint: IPdfPageBoxGeometry = {
            xPoints: 250,
            yPoints: 250,
            widthPoints: 150,
            heightPoints: 150,
            mediaXPoints: 0,
            mediaYPoints: 0,
            mediaWidthPoints: 200,
            mediaHeightPoints: 200,
            rotation: 0,
            userUnit: 1,
        };
        const disjointPlan = resolvePopplerPageRenderPlan(disjoint, 144);
        expect(disjointPlan.kind).toBe('mediabox');
        expect(disjointPlan.widthPts).toBe(200);
        expect(disjointPlan.heightPts).toBe(200);
        expect(disjointPlan.widthPx).toBe(400);
        expect(disjointPlan.heightPx).toBe(400);
    });

    it('computes exact media-slice coordinates across all four rotations with negative MediaBox origins', () => {
        // MediaBox [-100, -50, 200, 250] => 300 x 300 user-space units.
        // CropBox [-64, -14, 164, 178] => left=36, bottom=36, right=36, top=72 in unrotated media.
        // At 72 DPI, userUnit=1: media is 300 x 300 px; crop is 228 x 192 px (unrotated).
        const base = {
            xPoints: -64,
            yPoints: -14,
            widthPoints: 228,
            heightPoints: 192,
            mediaXPoints: -100,
            mediaYPoints: -50,
            mediaWidthPoints: 300,
            mediaHeightPoints: 300,
            userUnit: 1,
        };

        const cases: Array<{
            rotation: number;
            expectedSlice: { x: number; y: number; width: number; height: number };
            expectedWidthPx: number;
            expectedHeightPx: number;
        }> = [
            { rotation: 0, expectedSlice: { x: 36, y: 72, width: 228, height: 192 }, expectedWidthPx: 228, expectedHeightPx: 192 },
            { rotation: 90, expectedSlice: { x: 36, y: 36, width: 192, height: 228 }, expectedWidthPx: 192, expectedHeightPx: 228 },
            { rotation: 180, expectedSlice: { x: 36, y: 36, width: 228, height: 192 }, expectedWidthPx: 228, expectedHeightPx: 192 },
            { rotation: 270, expectedSlice: { x: 72, y: 36, width: 192, height: 228 }, expectedWidthPx: 192, expectedHeightPx: 228 },
            { rotation: -90, expectedSlice: { x: 72, y: 36, width: 192, height: 228 }, expectedWidthPx: 192, expectedHeightPx: 228 },
            { rotation: 450, expectedSlice: { x: 36, y: 36, width: 192, height: 228 }, expectedWidthPx: 192, expectedHeightPx: 228 },
        ];

        for (const testCase of cases) {
            const plan = resolvePopplerPageRenderPlan({ ...base, rotation: testCase.rotation }, 72);
            expect(plan.kind).toBe('media-slice');
            expect(plan.slice).toEqual(testCase.expectedSlice);
            expect(plan.widthPx).toBe(testCase.expectedWidthPx);
            expect(plan.heightPx).toBe(testCase.expectedHeightPx);
        }
    });

    it('emits fractional-crop plans with raw cropMargins and fallbackSlice when crop edges are non-integer pixels', () => {
        const plan = resolvePopplerPageRenderPlan(
            {
                xPoints: 20.5,
                yPoints: 30.5,
                widthPoints: 120,
                heightPoints: 140,
                mediaXPoints: 0,
                mediaYPoints: 0,
                mediaWidthPoints: 200,
                mediaHeightPoints: 200,
                rotation: 0,
                userUnit: 1,
            },
            72,
        );
        expect(plan.kind).toBe('fractional-crop');
        expect(plan.cropMargins).toEqual({
            left: 20.5,
            bottom: 30.5,
            right: 59.5,
            top: 29.5,
        });
        expect(plan.fallbackSlice).toEqual({
            x: 20,
            y: 29,
            width: 120,
            height: 140,
        });
    });

    it('falls back cleanly to legacy cropbox when MediaBox geometry is unavailable', () => {
        const plan = resolvePopplerPageRenderPlan(
            {
                xPoints: 0,
                yPoints: 0,
                widthPoints: 612,
                heightPoints: 792,
                rotation: 0,
                userUnit: 2,
            },
            150,
        );
        expect(plan.kind).toBe('cropbox');
        expect(plan.popplerDpi).toBe(300);
    });

    it('plans raster host requests for rotated CropBoxes with UserUnit and flags off-crop MediaBox renders', () => {
        const media = { mediaXPoints: 0, mediaYPoints: 0, mediaWidthPoints: 300, mediaHeightPoints: 400 };
        const crop = { cropXPoints: 10, cropYPoints: 20, cropWidthPoints: 200, cropHeightPoints: 100 };
        const page: IPdfPageBoxGeometry = { xPoints: 10, yPoints: 20, widthPoints: 200, heightPoints: 100, userUnit: 2, ...media, ...crop };
        for (const rotation of [90, 270]) {
            expect(planPdfRasterRequest({ ...page, rotation }, 72)).toEqual({
                kind: 'render',
                box: { xPoints: 10, yPoints: 20, widthPoints: 200, heightPoints: 100 },
                requiresRemoveCrop: false,
                rotation,
                userUnit: 2,
                widthPx: 200,
                heightPx: 400,
            });
            expect(planPdfRasterRequest({ ...page, rotation, renderBox: 'mediabox' }, 72)).toMatchObject({
                box: { xPoints: 0, yPoints: 0, widthPoints: 300, heightPoints: 400 },
                requiresRemoveCrop: true,
                widthPx: 800,
                heightPx: 600,
            });
        }

        // A CropBox spilling past MediaBox is clamped; a disjoint one falls back to MediaBox.
        const spilling = { ...page, xPoints: -50, yPoints: 350, widthPoints: 200, heightPoints: 200, rotation: 180, userUnit: 1 };
        expect(
            resolvePdfRasterRequest({ ...spilling, cropXPoints: -50, cropYPoints: 350, cropWidthPoints: 200, cropHeightPoints: 200 }),
        ).toEqual({
            box: { xPoints: 0, yPoints: 350, widthPoints: 150, heightPoints: 50 },
            requiresRemoveCrop: false,
        });
        expect(resolvePdfRasterRequest({ ...page, xPoints: 500, cropXPoints: 500 })).toEqual({
            box: { xPoints: 0, yPoints: 0, widthPoints: 300, heightPoints: 400 },
            requiresRemoveCrop: false,
        });

        // Unprovable UserUnit or boxes go to a bounded geometry probe.
        const bare: IPdfPageBoxGeometry = { xPoints: 0, yPoints: 0, widthPoints: 612, heightPoints: 792, rotation: 0 };
        expect(planPdfRasterRequest(bare, 72)).toEqual({ kind: 'probe', probeReason: 'unprovable-user-unit' });
        expect(planPdfRasterRequest({ ...bare, userUnit: 1, renderBox: 'mediabox' }, 72)).toEqual({
            kind: 'probe',
            probeReason: 'unprovable-box',
        });
        expect(planPdfRasterRequest({ ...bare, userUnit: 1, rotation: Number.NaN }, 72)).toEqual({
            kind: 'probe',
            probeReason: 'unprovable-box',
        });
        expect(planPdfRasterRequest({ ...bare, userUnit: 1 }, 150)).toMatchObject({ kind: 'render', widthPx: 1275, heightPx: 1650 });

        const limits = { maxPixels: 100, maxDimensionPx: 20 };
        expect([
            isPdfRasterWithinLimits(10, 10, limits),
            isPdfRasterWithinLimits(21, 1, limits),
            isPdfRasterWithinLimits(11, 10, limits),
        ]).toEqual([true, false, false]);
    });

    it('rewrites and reads back JPEG JFIF and little/big-endian TIFF resolution tags accurately', () => {
        const jpeg = buildMinimalJfifJpeg(288);
        expect(readJpegJfifDensity(jpeg)).toEqual({ xDpi: 288, yDpi: 288 });
        const patchedJpeg = addJpegJfifDensity(jpeg, 144);
        expect(readJpegJfifDensity(patchedJpeg)).toEqual({ xDpi: 144, yDpi: 144 });

        const leTiff = new Uint8Array(
            UTIF.encodeImage(new Uint8Array([255, 0, 0, 255]), 1, 1, {
                t282: [288],
                t283: [288],
                t296: [2],
            }),
        );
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
