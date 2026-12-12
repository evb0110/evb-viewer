import type { IAnnotationMarkerRect } from '@app/types/annotations';
import { type TPageRotation, normalizePageRotation } from '@app/modules/pdf-viewer/engine/annotation-geometry/annotationGeometryPrimitives';
import { getPageRectBounds, type IPageRectBounds } from '@app/modules/pdf-viewer/engine/annotation-geometry/getPageRectBounds';
import { normalizeMarkerRect } from '@app/modules/pdf-viewer/engine/annotation-geometry/normalizeMarkerRect';

function toPdfPointInPageBounds(markerX: number, markerY: number, bounds: IPageRectBounds, pageRotation: TPageRotation) {
    let normX = markerX;
    let normY = 1 - markerY;

    switch (pageRotation) {
        case 90:
            normX = markerY;
            normY = markerX;
            break;
        case 180:
            normX = 1 - markerX;
            normY = markerY;
            break;
        case 270:
            normX = 1 - markerY;
            normY = 1 - markerX;
            break;
        case 0:
            break;
    }

    return {
        x: bounds.xMin + normX * bounds.width,
        y: bounds.yMin + normY * bounds.height,
    };
}

export function toPdfRectFromMarkerRect(
    markerRect: IAnnotationMarkerRect | null | undefined,
    pageView: number[] | null | undefined,
    pageRotation: TPageRotation = 0,
    options: { preserveUnrotatedBounds?: boolean } = {},
): [number, number, number, number] | null {
    // Rotated text/image rectangles describe unrotated dimensions. Their
    // unrotated bounds can cross a page edge while all visible corners fit.
    // Native admission validates the transformed rectangle before writing.
    const normalized = options.preserveUnrotatedBounds
        ? markerRect &&
          [markerRect.left, markerRect.top, markerRect.width, markerRect.height].every(Number.isFinite) &&
          markerRect.width > 0 &&
          markerRect.height > 0
            ? markerRect
            : null
        : normalizeMarkerRect(markerRect);
    if (!normalized) {
        return null;
    }

    const bounds = getPageRectBounds(pageView);
    if (!bounds) {
        return null;
    }
    const normalizedRotation = normalizePageRotation(pageRotation);

    const markerRight = normalized.left + normalized.width;
    const markerBottom = normalized.top + normalized.height;

    const cornerPoints = [];
    for (const [x, y] of [
        [normalized.left, normalized.top],
        [markerRight, normalized.top],
        [normalized.left, markerBottom],
        [markerRight, markerBottom],
    ] as const) {
        cornerPoints.push(toPdfPointInPageBounds(x, y, bounds, normalizedRotation));
    }

    const minX = Math.min(...cornerPoints.map((point) => point.x));
    const minY = Math.min(...cornerPoints.map((point) => point.y));
    const maxX = Math.max(...cornerPoints.map((point) => point.x));
    const maxY = Math.max(...cornerPoints.map((point) => point.y));

    return [minX, minY, maxX, maxY];
}
