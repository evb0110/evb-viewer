import { snapLayoutDimension } from '@app/utils/snapLayoutDimension';
import { describe, expect, it } from 'vitest';
import {
    approximateFraction,
    buildPdfPageScaleStyle,
    createPdfPageScale,
    resolvePdfPagePixelGrid,
    resolvePdfRegionPixelDimensions,
    toPdfScaledCssLength,
} from '@app/modules/pdf-viewer/engine/pdf-page-scale/pdfPageScale';

describe('pdfPageScale', () => {
    it('keeps scale factor and user unit independent when either input is unavailable', () => {
        expect(createPdfPageScale(2.5, undefined)).toEqual({
            scaleFactor: 2.5,
            userUnit: 1,
            totalScaleFactor: 2.5,
            scaleRoundX: 1,
            scaleRoundY: 1,
        });
        expect(createPdfPageScale(undefined, 3)).toEqual({
            scaleFactor: 1,
            userUnit: 3,
            totalScaleFactor: 3,
            scaleRoundX: 1,
            scaleRoundY: 1,
        });
    });

    it('rejects non-finite CSS lengths', () => {
        expect(() => toPdfScaledCssLength(Number.NaN)).toThrow(TypeError);
        expect(() => toPdfScaledCssLength(1, Number.POSITIVE_INFINITY)).toThrow(TypeError);
    });

    it('approximates standard and edge-case output scales as reduced positive fractions', () => {
        expect(approximateFraction(1)).toEqual([1, 1]);
        expect(approximateFraction(1.25)).toEqual([5, 4]);
        expect(approximateFraction(1.5)).toEqual([3, 2]);
        expect(approximateFraction(1.75)).toEqual([7, 4]);
        expect(approximateFraction(2)).toEqual([2, 1]);
        expect(approximateFraction(2.5)).toEqual([5, 2]);
        expect(approximateFraction(3)).toEqual([3, 1]);
        expect(approximateFraction(4 / 3)).toEqual([4, 3]);
        expect(approximateFraction(0.5)).toEqual([1, 2]);
        expect(approximateFraction(0.75)).toEqual([3, 4]);
        expect(approximateFraction(0.05)).toEqual([1, 8]);
        expect(approximateFraction(17.5)).toEqual([18, 1]);
        expect(approximateFraction(0)).toEqual([1, 1]);
        expect(approximateFraction(Number.NaN)).toEqual([1, 1]);
    });

    it('floors dimensions to a positive multiple of the divisor without rounding to zero', () => {
        expect(snapLayoutDimension(666.7136, 1)).toBe(666);
        expect(snapLayoutDimension(827.4392, 4)).toBe(824);
        expect(snapLayoutDimension(1.5, 4)).toBe(4);
        expect(snapLayoutDimension(0, 2)).toBe(2);
    });

    it('emits --scale-round-x and --scale-round-y matching the output scale denominator', () => {
        expect(buildPdfPageScaleStyle(createPdfPageScale(1.39, 1, 1.25))).toMatchObject({
            '--scale-factor': '1.39',
            '--user-unit': '1',
            '--scale-round-x': '4px',
            '--scale-round-y': '4px',
        });
        expect(buildPdfPageScaleStyle(createPdfPageScale(1.39, 2, 1.5))).toMatchObject({
            '--scale-factor': '1.39',
            '--user-unit': '2',
            '--scale-round-x': '2px',
            '--scale-round-y': '2px',
        });
        expect(buildPdfPageScaleStyle(createPdfPageScale(1.39, 1, 2))).toMatchObject({
            '--scale-round-x': '1px',
            '--scale-round-y': '1px',
        });
    });

    it('guarantees exact 1:1 backing-to-device-pixel alignment across standard DPRs and zoom sweep 87%-212%', () => {
        const dprs = [1, 1.25, 1.5, 2, 3];
        const zooms = [0.87, 1, 1.12, 1.25, 1.37, 1.39, 1.5, 1.62, 1.75, 1.87, 2, 2.12];
        const pageSizes = [
            { width: 595.28, height: 841.89 },
            { width: 612, height: 792 },
        ];
        const subpixelOffsets = [0, 0.25, 0.5, 100.333, 317.75];

        for (const dpr of dprs) {
            for (const page of pageSizes) {
                for (const zoom of zooms) {
                    const grid = resolvePdfPagePixelGrid(page.width * zoom, page.height * zoom, dpr);
                    expect(grid.cssWidth % grid.scaleRoundX).toBe(0);
                    expect(grid.cssHeight % grid.scaleRoundY).toBe(0);
                    expect(grid.cssWidth * dpr).toBe(grid.pixelWidth);
                    expect(grid.cssHeight * dpr).toBe(grid.pixelHeight);

                    for (const left of subpixelOffsets) {
                        const snappedW = Math.round((left + grid.cssWidth) * dpr) - Math.round(left * dpr);
                        const snappedH = Math.round((left + grid.cssHeight) * dpr) - Math.round(left * dpr);
                        expect(snappedW).toBe(grid.pixelWidth);
                        expect(snappedH).toBe(grid.pixelHeight);
                    }
                }
            }
        }
    });

    it('keeps non-standard and irrational output scales closely matched to outputScale and resolves exact small-denominator Windows scales', () => {
        expect(approximateFraction(2.25)).toEqual([9, 4]);
        expect(approximateFraction(2.75)).toEqual([11, 4]);
        expect(approximateFraction(1.125)).toEqual([9, 8]);

        const win225 = resolvePdfPagePixelGrid(595.28 * 1.39, 841.89 * 1.39, 2.25);
        expect(win225.scaleRoundX).toBe(4);
        expect(win225.cssWidth % 4).toBe(0);
        expect(win225.cssWidth * 2.25).toBe(win225.pixelWidth);
        expect(win225.cssHeight * 2.25).toBe(win225.pixelHeight);

        // IEEE-754 near-integer equalization products stay on the same grid step.
        expect(snapLayoutDimension(1070.9999999999998, 1)).toBe(1071);
        expect(snapLayoutDimension(667.9999999999999, 4)).toBe(668);
        expect(snapLayoutDimension(667.99, 4)).toBe(664);
        expect(resolvePdfPagePixelGrid(799.999998, 800, 1.25).cssWidth).toBe(796);

        // Snapped detail tile dimensions on exact rational DPRs match device pixels exactly.
        const grid125 = resolvePdfPagePixelGrid(595.28 * 4, 841.89 * 4, 1.25);
        const region125 = resolvePdfRegionPixelDimensions(grid125, {
            x0: 400 / grid125.cssWidth,
            y0: 200 / grid125.cssHeight,
            x1: 1200 / grid125.cssWidth,
            y1: 1000 / grid125.cssHeight,
        });
        expect(region125).toEqual({ pixelWidth: 1000, pixelHeight: 1000 });

        for (const outputScale of [4 / 3, 1.1, 1.33, 2.2, 2.25, Math.SQRT2]) {
            const grid = resolvePdfPagePixelGrid(595.28 * 1.39, 841.89 * 1.39, outputScale);
            expect(grid.cssWidth % grid.scaleRoundX).toBe(0);
            expect(grid.cssHeight % grid.scaleRoundY).toBe(0);
            expect(Math.abs(grid.pixelWidth - grid.cssWidth * outputScale)).toBeLessThanOrEqual(0.5);
            expect(Math.abs(grid.pixelHeight - grid.cssHeight * outputScale)).toBeLessThanOrEqual(0.5);
            expect(grid.pixelWidth / grid.cssWidth).toBeCloseTo(outputScale, 2);
            expect(grid.pixelHeight / grid.cssHeight).toBeCloseTo(outputScale, 2);
        }
    });
});
