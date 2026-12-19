import { snapLayoutDimension } from '@app/utils/snapLayoutDimension';
import { describe, expect, it } from 'vitest';
import {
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

    it('floors dimensions to a positive multiple of the divisor without rounding to zero', () => {
        expect(snapLayoutDimension(666.7136, 1)).toBe(666);
        expect(snapLayoutDimension(827.4392, 4)).toBe(824);
        expect(snapLayoutDimension(1.5, 4)).toBe(4);
        expect(snapLayoutDimension(0, 2)).toBe(2);
        expect(snapLayoutDimension(165.2, 1 / 2.625)).toBe(433 / 2.625);
        expect(snapLayoutDimension(0.1, 1 / 2.625)).toBe(1 / 2.625);
    });

    it('emits --scale-round-x and --scale-round-y as one device pixel', () => {
        expect(buildPdfPageScaleStyle(createPdfPageScale(1.39, 1, 1.25))).toMatchObject({
            '--scale-factor': '1.39',
            '--user-unit': '1',
            '--scale-round-x': '0.8px',
            '--scale-round-y': '0.8px',
        });
        expect(buildPdfPageScaleStyle(createPdfPageScale(1.39, 2, 1.5))).toMatchObject({
            '--scale-factor': '1.39',
            '--user-unit': '2',
            '--scale-round-x': `${String(1 / 1.5)}px`,
            '--scale-round-y': `${String(1 / 1.5)}px`,
        });
        expect(buildPdfPageScaleStyle(createPdfPageScale(1.39, 1, 1))).toMatchObject({
            '--scale-round-x': '1px',
            '--scale-round-y': '1px',
        });
    });

    it('sizes page boxes in whole device pixels within one pixel of the raw size across DPRs and zoom sweep 87%-212%', () => {
        const exactDprs = new Set([1, 1.25, 1.5, 1.75, 2, 2.25, 2.5, 2.625, 2.75, 3, 3.5]);
        const dprs = [...exactDprs, 4 / 3, 1.1, 1.33, 2.2, Math.SQRT2];
        const zooms = [0.87, 1, 1.12, 1.25, 1.37, 1.39, 1.5, 1.62, 1.75, 1.87, 2, 2.12];
        const pageSizes = [
            { width: 595.28, height: 841.89 },
            { width: 612, height: 792 },
        ];
        const subpixelOffsets = [0, 0.25, 0.5, 100.333, 317.75];

        for (const dpr of dprs) {
            for (const page of pageSizes) {
                for (const zoom of zooms) {
                    const rawWidth = page.width * zoom;
                    const rawHeight = page.height * zoom;
                    const grid = resolvePdfPagePixelGrid(rawWidth, rawHeight, dpr);
                    expect(grid.scaleRoundX).toBe(1 / dpr);
                    expect(Math.abs(grid.cssWidth * dpr - grid.pixelWidth)).toBeLessThan(1e-9);
                    expect(Math.abs(grid.cssHeight * dpr - grid.pixelHeight)).toBeLessThan(1e-9);
                    expect(grid.pixelWidth / grid.cssWidth).toBeCloseTo(dpr, 2);
                    expect(grid.pixelHeight / grid.cssHeight).toBeCloseTo(dpr, 2);
                    expect(grid.pixelWidth).toBe(Math.floor(rawWidth * dpr));
                    expect(grid.pixelHeight).toBe(Math.floor(rawHeight * dpr));
                    // Snapping is idempotent, so every owner that re-snaps a box keeps it.
                    expect(snapLayoutDimension(grid.cssWidth, grid.scaleRoundX)).toBe(grid.cssWidth);
                    expect(snapLayoutDimension(grid.cssHeight, grid.scaleRoundY)).toBe(grid.cssHeight);

                    for (const left of subpixelOffsets) {
                        if (exactDprs.has(dpr)) {
                            const snappedW = Math.round((left + grid.cssWidth) * dpr) - Math.round(left * dpr);
                            const snappedH = Math.round((left + grid.cssHeight) * dpr) - Math.round(left * dpr);
                            expect(snappedW).toBe(grid.pixelWidth);
                            expect(snappedH).toBe(grid.pixelHeight);
                        } else {
                            expect(Math.abs((left + grid.cssWidth) * dpr - left * dpr - grid.pixelWidth)).toBeLessThan(1e-6);
                            expect(Math.abs((left + grid.cssHeight) * dpr - left * dpr - grid.pixelHeight)).toBeLessThan(1e-6);
                        }
                    }
                }
            }
        }
    });

    it('absorbs arithmetic drift and keeps detail regions on whole device pixels', () => {
        // IEEE-754 near-integer equalization products stay on the same grid step.
        expect(snapLayoutDimension(1070.9999999999998, 1)).toBe(1071);
        expect(snapLayoutDimension(667.9999999999999, 4)).toBe(668);
        expect(snapLayoutDimension(667.99, 4)).toBe(664);
        expect(resolvePdfPagePixelGrid(800 - 1e-13, 800, 1.25).cssWidth).toBe(800);
        expect(resolvePdfPagePixelGrid(799.999998, 800, 1.25).cssWidth).toBe(799.2);

        const grid125 = resolvePdfPagePixelGrid(595.28 * 4, 841.89 * 4, 1.25);
        const region125 = resolvePdfRegionPixelDimensions(grid125, {
            x0: 400 / grid125.cssWidth,
            y0: 200 / grid125.cssHeight,
            x1: 1200 / grid125.cssWidth,
            y1: 1000 / grid125.cssHeight,
        });
        expect(region125).toEqual({ pixelWidth: 1000, pixelHeight: 1000 });
    });
});
