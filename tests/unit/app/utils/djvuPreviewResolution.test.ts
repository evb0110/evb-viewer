import { describe, expect, it } from 'vitest';
import { DJVU_PREVIEW_MAX_OUTPUT_PIXELS } from '@contracts/djvuResourceLimits';
import {
    DJVU_PREVIEW_HEADROOM,
    resolveDjvuEffectivePreviewDimensions,
    resolveDjvuPreviewCaps,
    resolveDjvuPreviewResolutionPlan,
} from '@app/utils/djvuPreviewResolution';
import {
    PDF_SETTLED_MAX_CANVAS_DIMENSION_CONSTRAINED,
    PDF_SETTLED_MAX_CANVAS_DIMENSION_DEFAULT,
    PDF_SETTLED_MAX_CANVAS_PIXELS_LOW_TIER,
    resolvePerformanceProfile,
} from '@app/utils/performanceProfile';

describe('resolveDjvuPreviewResolutionPlan', () => {
    it('subsamples low-DPI fit-width previews with quality headroom', () => {
        const plan = resolveDjvuPreviewResolutionPlan({
            nativeWidth: 4_960,
            neededDevicePx: 1_100,
        });

        expect(plan).toEqual({
            targetPx: Math.ceil(1_100 * DJVU_PREVIEW_HEADROOM),
            subsample: 3,
        });
        expect(4_960 / plan.subsample).toBeGreaterThanOrEqual(plan.targetPx);
    });

    it('keeps native resolution when the display genuinely needs it', () => {
        expect(
            resolveDjvuPreviewResolutionPlan({
                nativeWidth: 4_960,
                neededDevicePx: 3_400,
            }),
        ).toEqual({
            targetPx: 4_960,
            subsample: 1,
        });
    });

    it('keeps low-resolution pages at native width instead of requesting over-native pixels', () => {
        expect(
            resolveDjvuPreviewResolutionPlan({
                nativeWidth: 1_293,
                neededDevicePx: 2_484,
                maxTargetPx: 3_072,
            }),
        ).toEqual({
            targetPx: 1_293,
            subsample: 1,
        });
    });

    it('caps the target width before choosing a subsample', () => {
        expect(
            resolveDjvuPreviewResolutionPlan({
                nativeWidth: 2_400,
                neededDevicePx: 2_000,
                maxTargetPx: 1_024,
            }),
        ).toEqual({
            targetPx: 1_024,
            subsample: 2,
        });
    });

    it('caps extreme subsampling for tiny previews', () => {
        expect(
            resolveDjvuPreviewResolutionPlan({
                nativeWidth: 10_000,
                neededDevicePx: 100,
                maxSubsample: 12,
            }),
        ).toEqual({
            targetPx: 150,
            subsample: 12,
        });
    });

    it('resolves identical effective capped dimensions across consecutive high-zoom steps', () => {
        const areaClamped300 = resolveDjvuEffectivePreviewDimensions({
            pageSize: { width: 3_600, height: 5_100 },
            requestedWidthPx: 2_800,
            maxOutputPixels: PDF_SETTLED_MAX_CANVAS_PIXELS_LOW_TIER,
            maxDimension: PDF_SETTLED_MAX_CANVAS_DIMENSION_CONSTRAINED,
        });
        const areaClamped500 = resolveDjvuEffectivePreviewDimensions({
            pageSize: { width: 3_600, height: 5_100 },
            requestedWidthPx: 4_800,
            maxOutputPixels: PDF_SETTLED_MAX_CANVAS_PIXELS_LOW_TIER,
            maxDimension: PDF_SETTLED_MAX_CANVAS_DIMENSION_CONSTRAINED,
        });
        expect(areaClamped300).toEqual(areaClamped500);
        expect(areaClamped300.pixels).toBeLessThanOrEqual(PDF_SETTLED_MAX_CANVAS_PIXELS_LOW_TIER);
        expect(areaClamped300.wasClamped).toBe(true);

        const edgeClamped400 = resolveDjvuEffectivePreviewDimensions({
            pageSize: { width: 1_500, height: 6_000 },
            requestedWidthPx: 1_200,
            maxOutputPixels: PDF_SETTLED_MAX_CANVAS_PIXELS_LOW_TIER,
            maxDimension: PDF_SETTLED_MAX_CANVAS_DIMENSION_CONSTRAINED,
        });
        const edgeClamped800 = resolveDjvuEffectivePreviewDimensions({
            pageSize: { width: 1_500, height: 6_000 },
            requestedWidthPx: 2_400,
            maxOutputPixels: PDF_SETTLED_MAX_CANVAS_PIXELS_LOW_TIER,
            maxDimension: PDF_SETTLED_MAX_CANVAS_DIMENSION_CONSTRAINED,
        });
        expect(edgeClamped400).toEqual(edgeClamped800);
        expect(edgeClamped400).toMatchObject({ width: 1_024, height: 4_096, wasClamped: true });
    });

    it('tightens DjVu preview caps only for constrained, mobile, or verified software-GPU profiles', () => {
        const capableCaps = resolveDjvuPreviewCaps(
            resolvePerformanceProfile({
                totalMemoryBytes: 32 * 1024 ** 3,
                hardwareConcurrency: 12,
                softwareGpu: false,
            }),
        );
        expect(capableCaps).toEqual({
            maxOutputPixels: DJVU_PREVIEW_MAX_OUTPUT_PIXELS,
            maxDimension: PDF_SETTLED_MAX_CANVAS_DIMENSION_DEFAULT,
            constrained: false,
        });

        const softwareCaps = resolveDjvuPreviewCaps(
            resolvePerformanceProfile({
                totalMemoryBytes: 32 * 1024 ** 3,
                hardwareConcurrency: 12,
                softwareGpu: true,
            }),
        );
        expect(softwareCaps).toEqual({
            maxOutputPixels: PDF_SETTLED_MAX_CANVAS_PIXELS_LOW_TIER,
            maxDimension: PDF_SETTLED_MAX_CANVAS_DIMENSION_CONSTRAINED,
            constrained: true,
        });
    });
});
