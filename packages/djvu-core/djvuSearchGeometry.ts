import type { TOcrIndexRotation } from '@contracts/ocrIndex';
import type { IOcrWord } from '@contracts/shared';
import type { IDjvuPageInfo, IDjvuTextRawZone, TDjvuRotationDegrees } from '@djvu-core/djvuLibreTypes';

export interface IDjvuSearchPageGeometry {
    pageWidth: number;
    pageHeight: number;
    rotation: TOcrIndexRotation;
}

/**
 * DjVuLibre reports intrinsic page orientation in counterclockwise degrees,
 * while the shared page-source search overlay rotates normalized word boxes
 * clockwise into the rendered upright frame.
 */
const OVERLAY_ROTATION_BY_DJVU_CCW: Readonly<Record<TDjvuRotationDegrees, TOcrIndexRotation>> = {
    0: 0,
    90: 270,
    180: 180,
    270: 90,
} as const;

function isPositiveFinite(value: number): boolean {
    return Number.isFinite(value) && value > 0;
}

function clampEdge(value: number, limit: number): number {
    return Math.min(limit, Math.max(0, value));
}

/**
 * Derives raw-image search geometry and overlay rotation from DjVu page info.
 * Uses INFO raw image dimensions (not text-root bounds) and rejects unreadable
 * or unknown orientation metadata instead of guessing 0°.
 */
export function djvuSearchPageGeometry(info: Pick<IDjvuPageInfo, 'rawWidth' | 'rawHeight' | 'rotation'>): IDjvuSearchPageGeometry | null {
    if (!isPositiveFinite(info.rawWidth) || !isPositiveFinite(info.rawHeight)) {
        return null;
    }
    if (!Object.hasOwn(OVERLAY_ROTATION_BY_DJVU_CCW, info.rotation)) {
        return null;
    }
    return {
        pageWidth: info.rawWidth,
        pageHeight: info.rawHeight,
        rotation: OVERLAY_ROTATION_BY_DJVU_CCW[info.rotation],
    };
}

/**
 * Returns whether a raw DjVu text zone could intersect any positive-size page.
 * Empty, non-finite, reversed, or non-positive-max boxes clip to empty for every
 * page size, so search providers can skip `getPageInfo` when no zone qualifies.
 */
export function hasUsableDjvuRawBox(zone: Pick<IDjvuTextRawZone, 'xmin' | 'ymin' | 'xmax' | 'ymax' | 'text'>): boolean {
    return (
        Boolean(zone.text) &&
        [zone.xmin, zone.ymin, zone.xmax, zone.ymax].every(Number.isFinite) &&
        zone.xmax > zone.xmin &&
        zone.ymax > zone.ymin &&
        zone.xmax > 0 &&
        zone.ymax > 0
    );
}

/**
 * Maps a raw DjVu bottom-left text zone into a raw top-left `IOcrWord`
 * intersected with the raw image edges `[0, pageWidth] x [0, pageHeight]`.
 * Skips empty, reversed, non-finite, or fully out-of-bounds boxes.
 */
export function djvuSearchWord(
    zone: Pick<IDjvuTextRawZone, 'xmin' | 'ymin' | 'xmax' | 'ymax' | 'text'>,
    geometry: Pick<IDjvuSearchPageGeometry, 'pageWidth' | 'pageHeight'>,
): IOcrWord | null {
    if (!hasUsableDjvuRawBox(zone) || !isPositiveFinite(geometry.pageWidth) || !isPositiveFinite(geometry.pageHeight)) {
        return null;
    }

    const left = clampEdge(zone.xmin, geometry.pageWidth);
    const right = clampEdge(zone.xmax, geometry.pageWidth);
    const bottom = clampEdge(zone.ymin, geometry.pageHeight);
    const topFromBottom = clampEdge(zone.ymax, geometry.pageHeight);
    const width = right - left;
    const height = topFromBottom - bottom;
    if (width <= 0 || height <= 0) {
        return null;
    }

    return {
        text: zone.text,
        x: left,
        y: geometry.pageHeight - topFromBottom,
        width,
        height,
    };
}
