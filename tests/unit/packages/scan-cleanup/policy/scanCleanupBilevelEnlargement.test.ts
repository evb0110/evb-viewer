import {describe, expect, it} from 'vitest';
import type {INativeScanCleanupOptionsV3} from '@contracts/scan-cleanup/nativeProtocolV3';
import {resolveScanCleanupBilevelEnlargementPixels} from '@evb/scan-cleanup/core/policy/scanCleanupRasterPolicy';
import {
    filterUnenlargedDetailViewports,
    isBasePreviewEnlargedForDetail,
    planScanCleanupDetailPreview,
} from '@evb/scan-cleanup/core/policy/scanCleanupPreviewPolicy';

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
        expect(resolveScanCleanupBilevelEnlargementPixels(pagePixels, {...bw200, outputMode: 'auto'})).toBeGreaterThan(0);
    });

    it('caps each leaf at its pixel budget and accounts for splits and margins', () => {
        // 02 Whish at 300 dpi: each half-page leaf would pass 24 MP at 600 dpi.
        expect(resolveScanCleanupBilevelEnlargementPixels(4_284 * 3_112, {...bw200, dpi: 300})).toBe(48_000_000);
        // Large sheets can still enlarge a leaf to 24 MP via an off-center split
        // or a content crop, so both caps are charged regardless of cropContent.
        expect(resolveScanCleanupBilevelEnlargementPixels(8_500 * 4_000, {...bw200, dpi: 300, cropContent: true})).toBe(48_000_000);
        expect(resolveScanCleanupBilevelEnlargementPixels(8_500 * 4_000, {...bw200, dpi: 300, cropContent: false})).toBe(48_000_000);
        // Added margins expand a small sheet's enlarged estimate.
        const unpadded = resolveScanCleanupBilevelEnlargementPixels(1_000 * 1_000, bw200, {widthPx: 1_000, heightPx: 1_000});
        const padded = resolveScanCleanupBilevelEnlargementPixels(
            1_000 * 1_000,
            {...bw200, cropContent: true, margins: {leftMm: 10, rightMm: 10, topMm: 10, bottomMm: 10}},
            {widthPx: 1_000, heightPx: 1_000},
        );
        expect(padded).toBeGreaterThan(unpadded);
        expect(resolveScanCleanupBilevelEnlargementPixels(1_000_000, {...bw200, dpi: 500})).toBe(0);
        // A 75 dpi raster stops at four times its grid rather than eight.
        expect(resolveScanCleanupBilevelEnlargementPixels(200_000, {...bw200, dpi: 75})).toBe(2 * 100_000 * 16);
        expect(resolveScanCleanupBilevelEnlargementPixels(1_000_000, {...bw200, maxPixels: 1_000_000})).toBe(2_000_000);
    });

    it('keeps the routes the enlargement does not serve on their own grid', () => {
        const pagePixels = 2_000_000;
        const ineligible: Array<Partial<INativeScanCleanupOptionsV3>> = [
            {matchPageSize: true},
            {ocrMode: true},
            {ocrPolarityOnly: true},
            {sourceHasBilevelLayer: true},
            {binarization: 'sauvola'},
            {binarization: 'wolf'},
            {outputMode: 'grayscale'},
            {outputMode: 'mixed'},
            {outputMode: 'color'},
            {dewarp: {topCurve: [], bottomCurve: [], depth: 0.1}},
            {dpi: 600},
        ];
        for (const override of ineligible) {
            expect(resolveScanCleanupBilevelEnlargementPixels(pagePixels, {...bw200, ...override}), JSON.stringify(override)).toBe(0);
        }
    });

    it('budgets and refines only leaves whose base preview was not enlarged', () => {
        const viewport = {
            xNormalized: 0.25,
            yNormalized: 0.25,
            widthNormalized: 0.25,
            heightNormalized: 0.25,
            rotationDegrees: 0 as const,
        };
        const identity = {
            matrix: [
                [1, 0, 0],
                [0, 1, 0],
                [0, 0, 1],
            ] as [[number, number, number], [number, number, number], [number, number, number]],
        };
        const baseOutputs = {
            left: {
                half: 'left' as const,
                renderDpi: 600,
                outputWidthPx: 3_000,
                outputHeightPx: 4_000,
                inputWidthPx: 1_683,
                inputHeightPx: 1_299,
                rotationDegrees: 0 as const,
                inverseTransform: identity,
                dewarpMapping: null,
            } as never,
            right: {
                half: 'right' as const,
                renderDpi: 150,
                outputWidthPx: 800,
                outputHeightPx: 1_200,
                inputWidthPx: 1_683,
                inputHeightPx: 1_299,
                rotationDegrees: 0 as const,
                inverseTransform: identity,
                dewarpMapping: null,
            } as never,
        };
        expect(isBasePreviewEnlargedForDetail({left: viewport}, baseOutputs, 150)).toBe(true);
        expect(isBasePreviewEnlargedForDetail({right: viewport}, baseOutputs, 150)).toBe(false);
        expect(isBasePreviewEnlargedForDetail({left: viewport, right: viewport}, baseOutputs, 150)).toBe(false);
        expect(filterUnenlargedDetailViewports({left: viewport, right: viewport}, baseOutputs, 150)).toEqual({right: viewport});

        const baseRequest = {
            pageNumber: 1,
            options: {pageOverrides: {}},
            detail: {basePreviewId: 'base-1', outputMode: 'bw' as const, viewports: {left: viewport}},
        } as unknown as Parameters<typeof planScanCleanupDetailPreview>[0]['request'];

        expect(
            planScanCleanupDetailPreview({
                request: baseRequest,
                baseRaw: {width: 1_683, height: 1_299, dpi: 150},
                baseOutputs,
                baseRenderDpi: 150,
                sourceDpiCandidate: 300,
                sourceRasterDetected: true,
            }),
        ).toEqual({kind: 'base-suffices'});

        const rightOnly = planScanCleanupDetailPreview({
            request: {...baseRequest, detail: {basePreviewId: 'base-1', outputMode: 'bw', viewports: {right: viewport}}},
            baseRaw: {width: 1_683, height: 1_299, dpi: 150},
            baseOutputs,
            baseRenderDpi: 150,
            sourceDpiCandidate: 300,
            sourceRasterDetected: true,
        });
        const both = planScanCleanupDetailPreview({
            request: {...baseRequest, detail: {basePreviewId: 'base-1', outputMode: 'bw', viewports: {left: viewport, right: viewport}}},
            baseRaw: {width: 1_683, height: 1_299, dpi: 150},
            baseOutputs,
            baseRenderDpi: 150,
            sourceDpiCandidate: 300,
            sourceRasterDetected: true,
        });
        expect(both).toEqual(rightOnly);
        expect(both.kind).toBe('render');
        if (both.kind === 'render') {
            expect(both.halves.map((entry) => entry.half)).toEqual(['right']);
        }
    });
});
