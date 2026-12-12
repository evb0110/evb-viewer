import { describe, expect, it } from 'vitest';
import type { INativeScanCleanupOptionsV3 } from '@contracts/scan-cleanup/nativeProtocolV3';
import { resolveScanCleanupBilevelEnlargementPixels } from '@evb/scan-cleanup/core/policy/scanCleanupRasterPolicy';

type TEnlargementOptions = Parameters<typeof resolveScanCleanupBilevelEnlargementPixels>[1];

const bw200: TEnlargementOptions = {
    dpi: 200,
    outputMode: 'bw',
    binarization: 'auto',
    matchPageSize: false,
    ocrMode: false,
    sourceHasBilevelLayer: false,
    dewarp: null,
    maxPixels: 250_000_000,
};

describe('scan-cleanup bilevel enlargement admission', () => {
    it('charges a low-DPI continuous-tone B&W spread as two leaves on the 600 dpi grid', () => {
        // Гранде p01: a 2,244 x 1,732 spread at 200 dpi.
        const pagePixels = 2_244 * 1_732;
        expect(resolveScanCleanupBilevelEnlargementPixels(pagePixels, bw200)).toBe(2 * Math.ceil((pagePixels / 2) * 9));
        expect(resolveScanCleanupBilevelEnlargementPixels(pagePixels, { ...bw200, outputMode: 'auto' })).toBeGreaterThan(0);
    });

    it('charges explicit Otsu through the 480 DPI enlargement boundary', () => {
        const otsu = { ...bw200, binarization: 'otsu' as const };
        expect(resolveScanCleanupBilevelEnlargementPixels(1_000_000, otsu)).toBe(9_000_000);
        expect(resolveScanCleanupBilevelEnlargementPixels(1_000_000, { ...otsu, dpi: 480 })).toBe(1_562_500);
        expect(resolveScanCleanupBilevelEnlargementPixels(1_000_000, { ...otsu, dpi: 481 })).toBe(0);
    });

    it('charges horizontal margins only when content cropping is enabled', () => {
        const dimensions = { widthPx: 2_000, heightPx: 500 };
        const margins = { leftMm: 12.7, rightMm: 12.7, topMm: 0, bottomMm: 0 };
        expect(resolveScanCleanupBilevelEnlargementPixels(1_000_000, { ...bw200, cropContent: true, margins }, dimensions)).toBe(
            10_800_000,
        );
        expect(resolveScanCleanupBilevelEnlargementPixels(1_000_000, { ...bw200, cropContent: false, margins }, dimensions)).toBe(
            9_000_000,
        );
    });

    it('caps each leaf at its pixel budget and accounts for splits and margins', () => {
        // 02 Whish at 300 dpi: each half-page leaf would pass 24 MP at 600 dpi.
        expect(resolveScanCleanupBilevelEnlargementPixels(4_284 * 3_112, { ...bw200, dpi: 300 })).toBe(48_000_000);
        // Large sheets can still enlarge a leaf to 24 MP via an off-center split
        // or a content crop, so both caps are charged regardless of cropContent.
        expect(resolveScanCleanupBilevelEnlargementPixels(8_500 * 4_000, { ...bw200, dpi: 300, cropContent: true })).toBe(48_000_000);
        expect(resolveScanCleanupBilevelEnlargementPixels(8_500 * 4_000, { ...bw200, dpi: 300, cropContent: false })).toBe(48_000_000);
        // Added margins expand a small sheet's enlarged estimate.
        const unpadded = resolveScanCleanupBilevelEnlargementPixels(1_000 * 1_000, bw200, { widthPx: 1_000, heightPx: 1_000 });
        const padded = resolveScanCleanupBilevelEnlargementPixels(
            1_000 * 1_000,
            { ...bw200, cropContent: true, margins: { leftMm: 10, rightMm: 10, topMm: 10, bottomMm: 10 } },
            { widthPx: 1_000, heightPx: 1_000 },
        );
        expect(padded).toBeGreaterThan(unpadded);
        expect(resolveScanCleanupBilevelEnlargementPixels(1_000_000, { ...bw200, dpi: 500 })).toBe(0);
        // A 75 dpi raster stops at four times its grid rather than eight.
        expect(resolveScanCleanupBilevelEnlargementPixels(200_000, { ...bw200, dpi: 75 })).toBe(2 * 100_000 * 16);
        expect(resolveScanCleanupBilevelEnlargementPixels(1_000_000, { ...bw200, maxPixels: 1_000_000 })).toBe(2_000_000);
    });

    it('keeps the routes the enlargement does not serve on their own grid', () => {
        const pagePixels = 2_000_000;
        const ineligible: Array<Partial<INativeScanCleanupOptionsV3>> = [
            { matchPageSize: true },
            { ocrMode: true },
            { ocrPolarityOnly: true },
            { sourceHasBilevelLayer: true },
            { binarization: 'sauvola' },
            { binarization: 'wolf' },
            { outputMode: 'grayscale' },
            { outputMode: 'mixed' },
            { outputMode: 'color' },
            { dewarp: { topCurve: [], bottomCurve: [], depth: 0.1 } },
            { dpi: 600 },
        ];
        for (const override of ineligible) {
            expect(resolveScanCleanupBilevelEnlargementPixels(pagePixels, { ...bw200, ...override }), JSON.stringify(override)).toBe(0);
        }
    });
});
