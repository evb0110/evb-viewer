import { DJVU_PREVIEW_MAX_OUTPUT_PIXELS } from '@contracts/djvuResourceLimits';
import { getPerformanceProfile, type IPerformanceProfile } from '@app/utils/performanceProfile';
import { DEFAULT_MAX_RASTER_DIMENSION, resolveBoundedRasterDimensions } from '@app/utils/resolveBoundedRasterDimensions';

export const DJVU_PREVIEW_HEADROOM = 1.5;
export const DJVU_PREVIEW_SUBSAMPLE_MAX = 12;

export interface IDjvuPreviewResolutionRequest {
    nativeWidth: number;
    neededDevicePx: number;
    headroom?: number;
    maxTargetPx?: number;
    maxSubsample?: number;
}

export interface IDjvuPreviewResolutionPlan {
    targetPx: number;
    subsample: number;
}

export interface IDjvuPreviewCaps {
    readonly maxOutputPixels: number;
    readonly maxDimension: number;
    readonly constrained: boolean;
}

export interface IDjvuEffectivePreviewDimensionsRequest {
    pageSize: {
        width: number;
        height: number;
    };
    requestedWidthPx: number;
    maxOutputPixels?: number | undefined;
    maxDimension?: number | undefined;
    budgetMaxPixels?: number | undefined;
}

export interface IDjvuEffectivePreviewDimensions {
    readonly width: number;
    readonly height: number;
    readonly pixels: number;
    readonly wasClamped: boolean;
}

function normalizePositiveInteger(value: number) {
    return Number.isFinite(value) && value > 0 ? Math.max(1, Math.round(value)) : 1;
}

export function resolveDjvuPreviewCaps(
    profile: Pick<
        IPerformanceProfile,
        'tier' | 'softwareGpu' | 'mobile' | 'settledMaxCanvasPixels' | 'settledMaxCanvasDimension'
    > = getPerformanceProfile(),
): IDjvuPreviewCaps {
    const constrained = profile.tier === 'low' || profile.softwareGpu || profile.mobile;
    return {
        maxOutputPixels: constrained
            ? Math.min(DJVU_PREVIEW_MAX_OUTPUT_PIXELS, profile.settledMaxCanvasPixels)
            : DJVU_PREVIEW_MAX_OUTPUT_PIXELS,
        maxDimension: constrained ? profile.settledMaxCanvasDimension : DEFAULT_MAX_RASTER_DIMENSION,
        constrained,
    };
}

/**
 * Computes one canonical capped DjVu preview size from native page geometry,
 * requested device width, host/graphics caps, and optional live budget headroom.
 * Uses unrounded aspect geometry so consecutive high-zoom steps past any cap
 * resolve to identical integer dimensions and reuse the committed surface.
 */
export function resolveDjvuEffectivePreviewDimensions(request: IDjvuEffectivePreviewDimensionsRequest): IDjvuEffectivePreviewDimensions {
    const nativeWidth = normalizePositiveInteger(request.pageSize.width);
    const nativeHeight = normalizePositiveInteger(request.pageSize.height);
    const requestedWidth = normalizePositiveInteger(request.requestedWidthPx);
    const clampedWidth = Math.min(nativeWidth, requestedWidth);
    const exactAspectHeight = (clampedWidth * nativeHeight) / nativeWidth;
    const baseMaxPixels =
        typeof request.maxOutputPixels === 'number' && Number.isFinite(request.maxOutputPixels) && request.maxOutputPixels > 0
            ? Math.max(1, Math.floor(request.maxOutputPixels))
            : DJVU_PREVIEW_MAX_OUTPUT_PIXELS;
    const maxPixels =
        typeof request.budgetMaxPixels === 'number' && Number.isFinite(request.budgetMaxPixels) && request.budgetMaxPixels > 0
            ? Math.min(baseMaxPixels, Math.max(1, Math.floor(request.budgetMaxPixels)))
            : baseMaxPixels;
    const maxDimension =
        typeof request.maxDimension === 'number' && Number.isFinite(request.maxDimension) && request.maxDimension > 0
            ? Math.max(1, Math.floor(request.maxDimension))
            : DEFAULT_MAX_RASTER_DIMENSION;
    const bounded = resolveBoundedRasterDimensions({
        width: clampedWidth,
        height: exactAspectHeight,
        maxPixels,
        maxDimension,
    });
    return {
        width: bounded.width,
        height: bounded.height,
        pixels: bounded.pixels,
        wasClamped: clampedWidth < requestedWidth || bounded.wasClamped,
    };
}

export function resolveDjvuPreviewResolutionPlan(request: IDjvuPreviewResolutionRequest): IDjvuPreviewResolutionPlan {
    const nativeWidth = normalizePositiveInteger(request.nativeWidth);
    const neededDevicePx = normalizePositiveInteger(request.neededDevicePx);
    const headroom =
        typeof request.headroom === 'number' && Number.isFinite(request.headroom) && request.headroom > 0
            ? request.headroom
            : DJVU_PREVIEW_HEADROOM;
    const maxSubsample =
        typeof request.maxSubsample === 'number' && Number.isFinite(request.maxSubsample) && request.maxSubsample > 0
            ? Math.max(1, Math.trunc(request.maxSubsample))
            : DJVU_PREVIEW_SUBSAMPLE_MAX;
    const maxTargetPx =
        typeof request.maxTargetPx === 'number' && Number.isFinite(request.maxTargetPx) && request.maxTargetPx > 0
            ? Math.max(1, Math.round(request.maxTargetPx))
            : nativeWidth;
    const targetPx = Math.min(nativeWidth, maxTargetPx, Math.ceil(neededDevicePx * headroom));
    const subsampleTargetPx = Math.min(nativeWidth, targetPx);
    const subsample = Math.max(1, Math.min(maxSubsample, Math.floor(nativeWidth / subsampleTargetPx)));

    return {
        targetPx,
        subsample,
    };
}
