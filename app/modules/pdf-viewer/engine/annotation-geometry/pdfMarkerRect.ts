import type { IAnnotationMarkerRect } from '@app/types/annotations';
import { clamp } from 'es-toolkit/math';

export interface IMarkerRectBounds {
    left: number;
    top: number;
    right: number;
    bottom: number;
}

export interface INormalizeMarkerRectBoundsOptions {
    clampSizeToRemaining?: boolean;
}

export function orderPdfRectBounds(x1: number, y1: number, x2: number, y2: number) {
    return {
        minX: Math.min(x1, x2),
        maxX: Math.max(x1, x2),
        minY: Math.min(y1, y2),
        maxY: Math.max(y1, y2),
    };
}

export function normalizeMarkerRectValues(
    rawLeft: number,
    rawTop: number,
    rawWidth: number,
    rawHeight: number,
    options: INormalizeMarkerRectBoundsOptions = {},
): IAnnotationMarkerRect | null {
    if (!Number.isFinite(rawWidth) || !Number.isFinite(rawHeight) || rawWidth <= 0 || rawHeight <= 0) {
        return null;
    }

    const left = clamp(rawLeft, 0, 1);
    const top = clamp(rawTop, 0, 1);
    const maxWidth = options.clampSizeToRemaining ? 1 - left : 1;
    const maxHeight = options.clampSizeToRemaining ? 1 - top : 1;
    const clampedWidth = clamp(rawWidth, 0, maxWidth);
    const clampedHeight = clamp(rawHeight, 0, maxHeight);
    if (clampedWidth <= 0 || clampedHeight <= 0) {
        return null;
    }

    return {
        left,
        top,
        width: clampedWidth,
        height: clampedHeight,
    };
}

export function normalizeMarkerRectBounds(
    bounds: IMarkerRectBounds,
    options: INormalizeMarkerRectBoundsOptions = {},
): IAnnotationMarkerRect | null {
    return normalizeMarkerRectValues(bounds.left, bounds.top, bounds.right - bounds.left, bounds.bottom - bounds.top, options);
}
