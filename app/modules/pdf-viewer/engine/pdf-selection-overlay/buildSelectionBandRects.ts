import {clamp01} from '@app/modules/pdf-viewer/engine/annotation-geometry/annotationGeometryPrimitives';

export type TSelectionTextAxis = 'horizontal' | 'vertical' | 'oblique';

export interface ISelectionClientRect {
    readonly left: number;
    readonly top: number;
    readonly right: number;
    readonly bottom: number;
    readonly axis?: TSelectionTextAxis;
}

export interface ISelectionOverlayBounds {
    readonly left: number;
    readonly top: number;
    readonly width: number;
    readonly height: number;
}

export interface INormalizedSelectionRect {
    readonly left: number;
    readonly top: number;
    readonly width: number;
    readonly height: number;
}

interface IPixelSelectionRect {
    readonly left: number;
    readonly top: number;
    readonly right: number;
    readonly bottom: number;
    readonly axis: TSelectionTextAxis;
}

interface IAxisAlignedRect {
    readonly inlineStart: number;
    readonly inlineEnd: number;
    readonly crossStart: number;
    readonly crossEnd: number;
    readonly crossSize: number;
    readonly crossCenter: number;
}

interface ILineCluster {
    rects: IAxisAlignedRect[];
    crossStartSum: number;
    crossEndSum: number;
    repCrossStart: number;
    repCrossEnd: number;
    repCrossSize: number;
    repCrossCenter: number;
}

interface ISelectionBand {
    inlineStart: number;
    inlineEnd: number;
    crossStart: number;
    crossEnd: number;
    crossSizeSum: number;
    count: number;
    repCrossSize: number;
}

/**
 * Filter out page-sized container / sentinel rects (e.g. `.end-of-content` or
 * `.text-layer` full-box rects) that span nearly the entire overlay surface.
 */
const FULL_PAGE_RECT_THRESHOLD = 0.999;

/**
 * Minimum cross-axis overlap ratio relative to the shorter rect required for
 * two rects to belong to the same visual line.
 */
const MIN_CROSS_OVERLAP_RATIO = 0.5;

/**
 * Maximum ratio between cross-axis heights of two runs on the same visual line.
 * Bridges bold/regular/punctuation height differences without letting drop-caps
 * or large headings swallow adjacent body lines.
 */
const MAX_CROSS_SIZE_RATIO = 1.6;

/**
 * Maximum cross-axis center offset as a fraction of the taller run's height.
 */
const MAX_CROSS_CENTER_OFFSET_RATIO = 0.35;

/**
 * Maximum inline gap between adjacent same-line runs as a fraction of the line
 * height. Bridges normal inter-run notches and justified spaces while keeping
 * multi-column gutters and table cell gaps separate.
 */
const MAX_INLINE_GAP_RATIO = 0.6;

/**
 * Small epsilon for deduplicating identical oblique rects.
 */
const OBLIQUE_DEDUPE_EPSILON = 0.25;

/**
 * Angular tolerance (in degrees) from 0/180 or 90/270 for classifying text as
 * axis-aligned horizontal or vertical rather than oblique.
 */
const AXIS_ANGLE_TOLERANCE_DEG = 2;

export function classifySelectionTextAxis(angleDegrees: number, isVerticalWritingMode = false): TSelectionTextAxis {
    const effectiveAngle = (Number.isFinite(angleDegrees) ? angleDegrees : 0) + (isVerticalWritingMode ? 90 : 0);
    const mod180 = ((effectiveAngle % 180) + 180) % 180;
    if (mod180 <= AXIS_ANGLE_TOLERANCE_DEG || mod180 >= 180 - AXIS_ANGLE_TOLERANCE_DEG) {
        return 'horizontal';
    }
    if (Math.abs(mod180 - 90) <= AXIS_ANGLE_TOLERANCE_DEG) {
        return 'vertical';
    }
    return 'oblique';
}

function toPixelRect(rect: ISelectionClientRect, overlayBounds: ISelectionOverlayBounds): IPixelSelectionRect | null {
    if (
        !Number.isFinite(rect.left) ||
        !Number.isFinite(rect.top) ||
        !Number.isFinite(rect.right) ||
        !Number.isFinite(rect.bottom) ||
        rect.right <= rect.left ||
        rect.bottom <= rect.top
    ) {
        return null;
    }

    const normLeftRaw = (rect.left - overlayBounds.left) / overlayBounds.width;
    const normTopRaw = (rect.top - overlayBounds.top) / overlayBounds.height;
    const normRightRaw = (rect.right - overlayBounds.left) / overlayBounds.width;
    const normBottomRaw = (rect.bottom - overlayBounds.top) / overlayBounds.height;

    if (normRightRaw <= 0 || normLeftRaw >= 1 || normBottomRaw <= 0 || normTopRaw >= 1) {
        return null;
    }

    const normLeft = clamp01(normLeftRaw);
    const normTop = clamp01(normTopRaw);
    const normRight = clamp01(normRightRaw);
    const normBottom = clamp01(normBottomRaw);
    const normWidth = normRight - normLeft;
    const normHeight = normBottom - normTop;

    if (normWidth <= 0 || normHeight <= 0) {
        return null;
    }
    if (normWidth >= FULL_PAGE_RECT_THRESHOLD && normHeight >= FULL_PAGE_RECT_THRESHOLD) {
        return null;
    }

    return {
        left: normLeft * overlayBounds.width,
        top: normTop * overlayBounds.height,
        right: normRight * overlayBounds.width,
        bottom: normBottom * overlayBounds.height,
        axis: rect.axis ?? 'horizontal',
    };
}

function toAxisAlignedRect(rect: IPixelSelectionRect, axis: 'horizontal' | 'vertical'): IAxisAlignedRect {
    const inlineStart = axis === 'horizontal' ? rect.left : rect.top;
    const inlineEnd = axis === 'horizontal' ? rect.right : rect.bottom;
    const crossStart = axis === 'horizontal' ? rect.top : rect.left;
    const crossEnd = axis === 'horizontal' ? rect.bottom : rect.right;
    const crossSize = crossEnd - crossStart;
    return {
        inlineStart,
        inlineEnd,
        crossStart,
        crossEnd,
        crossSize,
        crossCenter: (crossStart + crossEnd) / 2,
    };
}

function isSameVisualLine(
    repCrossStart: number,
    repCrossEnd: number,
    repCrossSize: number,
    repCrossCenter: number,
    candidate: IAxisAlignedRect,
) {
    const overlap = Math.min(repCrossEnd, candidate.crossEnd) - Math.max(repCrossStart, candidate.crossStart);
    const minCross = Math.min(repCrossSize, candidate.crossSize);
    const maxCross = Math.max(repCrossSize, candidate.crossSize);
    if (minCross <= 0 || overlap < MIN_CROSS_OVERLAP_RATIO * minCross) {
        return false;
    }
    if (maxCross > MAX_CROSS_SIZE_RATIO * minCross) {
        return false;
    }
    return Math.abs(repCrossCenter - candidate.crossCenter) <= MAX_CROSS_CENTER_OFFSET_RATIO * maxCross;
}

function mergeAxisAlignedRects(
    rects: readonly IPixelSelectionRect[],
    axis: 'horizontal' | 'vertical',
    overlayBounds: ISelectionOverlayBounds,
): INormalizedSelectionRect[] {
    if (rects.length === 0) {
        return [];
    }

    const projected = rects
        .map((rect) => toAxisAlignedRect(rect, axis))
        .sort((left, right) => left.crossCenter - right.crossCenter || left.inlineStart - right.inlineStart);

    const clusters: ILineCluster[] = [];
    for (const rect of projected) {
        let bestCluster: ILineCluster | null = null;
        let bestCenterDelta = Infinity;
        for (let index = clusters.length - 1; index >= 0; index -= 1) {
            const cluster = clusters[index]!;
            const centerDelta = Math.abs(cluster.repCrossCenter - rect.crossCenter);
            if (rect.crossCenter - cluster.repCrossCenter > Math.max(cluster.repCrossSize, rect.crossSize)) {
                break;
            }
            if (
                isSameVisualLine(cluster.repCrossStart, cluster.repCrossEnd, cluster.repCrossSize, cluster.repCrossCenter, rect) &&
                centerDelta < bestCenterDelta
            ) {
                bestCluster = cluster;
                bestCenterDelta = centerDelta;
            }
        }

        if (bestCluster) {
            bestCluster.rects.push(rect);
            bestCluster.crossStartSum += rect.crossStart;
            bestCluster.crossEndSum += rect.crossEnd;
            const count = bestCluster.rects.length;
            bestCluster.repCrossStart = bestCluster.crossStartSum / count;
            bestCluster.repCrossEnd = bestCluster.crossEndSum / count;
            bestCluster.repCrossSize = bestCluster.repCrossEnd - bestCluster.repCrossStart;
            bestCluster.repCrossCenter = (bestCluster.repCrossStart + bestCluster.repCrossEnd) / 2;
        } else {
            clusters.push({
                rects: [rect],
                crossStartSum: rect.crossStart,
                crossEndSum: rect.crossEnd,
                repCrossStart: rect.crossStart,
                repCrossEnd: rect.crossEnd,
                repCrossSize: rect.crossSize,
                repCrossCenter: rect.crossCenter,
            });
        }
    }

    const bands: INormalizedSelectionRect[] = [];
    for (const cluster of clusters) {
        const inlineOrdered = cluster.rects.sort((left, right) => left.inlineStart - right.inlineStart || left.inlineEnd - right.inlineEnd);
        const rowBands: ISelectionBand[] = [];

        for (const rect of inlineOrdered) {
            const current = rowBands.at(-1);
            if (current) {
                const inlineGap = rect.inlineStart - current.inlineEnd;
                const gapThreshold = MAX_INLINE_GAP_RATIO * Math.min(current.repCrossSize, rect.crossSize);
                if (inlineGap <= gapThreshold) {
                    current.inlineStart = Math.min(current.inlineStart, rect.inlineStart);
                    current.inlineEnd = Math.max(current.inlineEnd, rect.inlineEnd);
                    current.crossStart = Math.min(current.crossStart, rect.crossStart);
                    current.crossEnd = Math.max(current.crossEnd, rect.crossEnd);
                    current.crossSizeSum += rect.crossSize;
                    current.count += 1;
                    current.repCrossSize = current.crossSizeSum / current.count;
                    continue;
                }
            }

            rowBands.push({
                inlineStart: rect.inlineStart,
                inlineEnd: rect.inlineEnd,
                crossStart: rect.crossStart,
                crossEnd: rect.crossEnd,
                crossSizeSum: rect.crossSize,
                count: 1,
                repCrossSize: rect.crossSize,
            });
        }

        for (const band of rowBands) {
            const left = clamp01((axis === 'horizontal' ? band.inlineStart : band.crossStart) / overlayBounds.width);
            const right = clamp01((axis === 'horizontal' ? band.inlineEnd : band.crossEnd) / overlayBounds.width);
            const top = clamp01((axis === 'horizontal' ? band.crossStart : band.inlineStart) / overlayBounds.height);
            const bottom = clamp01((axis === 'horizontal' ? band.crossEnd : band.inlineEnd) / overlayBounds.height);
            const width = right - left;
            const height = bottom - top;
            if (width > 0 && height > 0) {
                bands.push({
                    left,
                    top,
                    width,
                    height,
                });
            }
        }
    }

    return bands;
}

function dedupeObliqueRects(rects: readonly IPixelSelectionRect[], overlayBounds: ISelectionOverlayBounds): INormalizedSelectionRect[] {
    if (rects.length === 0) {
        return [];
    }

    const kept: IPixelSelectionRect[] = [];
    for (const rect of rects) {
        const isDuplicate = kept.some(
            (existing) =>
                Math.abs(existing.left - rect.left) <= OBLIQUE_DEDUPE_EPSILON &&
                Math.abs(existing.top - rect.top) <= OBLIQUE_DEDUPE_EPSILON &&
                Math.abs(existing.right - rect.right) <= OBLIQUE_DEDUPE_EPSILON &&
                Math.abs(existing.bottom - rect.bottom) <= OBLIQUE_DEDUPE_EPSILON,
        );
        if (!isDuplicate) {
            kept.push(rect);
        }
    }

    return kept
        .map((rect) => {
            const left = clamp01(rect.left / overlayBounds.width);
            const right = clamp01(rect.right / overlayBounds.width);
            const top = clamp01(rect.top / overlayBounds.height);
            const bottom = clamp01(rect.bottom / overlayBounds.height);
            return {
                left,
                top,
                width: right - left,
                height: bottom - top,
            };
        })
        .filter((rect) => rect.width > 0 && rect.height > 0);
}

/**
 * Normalizes raw viewport client rects for a single PDF page selection into
 * `[0..1]` overlay coordinates and merges adjacent/overlapping runs on the
 * same visual line into uniform bands. Oblique runs fall back to deduplicated
 * unmerged rects so a single `<path fill-rule="nonzero">` paints them without
 * double-alpha compositing.
 */
export function buildSelectionBandRects(
    clientRects: readonly ISelectionClientRect[],
    overlayBounds: ISelectionOverlayBounds,
): INormalizedSelectionRect[] {
    if (
        !Number.isFinite(overlayBounds.left) ||
        !Number.isFinite(overlayBounds.top) ||
        !Number.isFinite(overlayBounds.width) ||
        !Number.isFinite(overlayBounds.height) ||
        overlayBounds.width <= 0 ||
        overlayBounds.height <= 0
    ) {
        return [];
    }

    const horizontal: IPixelSelectionRect[] = [];
    const vertical: IPixelSelectionRect[] = [];
    const oblique: IPixelSelectionRect[] = [];

    for (const rect of clientRects) {
        const pixelRect = toPixelRect(rect, overlayBounds);
        if (!pixelRect) {
            continue;
        }
        if (pixelRect.axis === 'vertical') {
            vertical.push(pixelRect);
        } else if (pixelRect.axis === 'oblique') {
            oblique.push(pixelRect);
        } else {
            horizontal.push(pixelRect);
        }
    }

    const merged = [
        ...mergeAxisAlignedRects(horizontal, 'horizontal', overlayBounds),
        ...mergeAxisAlignedRects(vertical, 'vertical', overlayBounds),
        ...dedupeObliqueRects(oblique, overlayBounds),
    ];

    return merged.sort((left, right) => left.top - right.top || left.left - right.left);
}

function formatSvgCoord(value: number) {
    return Number(value.toFixed(6)).toString();
}

/**
 * Encodes normalized `[0..1]` selection band rects as one SVG path `d` string
 * with consistent clockwise winding so `<path fill-rule="nonzero">` paints the
 * union in a single translucent pass with zero double-alpha stripes.
 */
export function buildSelectionBandsSvgPath(rects: readonly INormalizedSelectionRect[]): string {
    const segments: string[] = [];
    for (const rect of rects) {
        const left = clamp01(rect.left);
        const top = clamp01(rect.top);
        const width = clamp01(left + rect.width) - left;
        const height = clamp01(top + rect.height) - top;
        const formattedWidth = formatSvgCoord(width);
        const formattedHeight = formatSvgCoord(height);
        if (formattedWidth === '0' || formattedHeight === '0') {
            continue;
        }
        segments.push(`M${formatSvgCoord(left)} ${formatSvgCoord(top)} h${formattedWidth} v${formattedHeight} h-${formattedWidth} Z`);
    }
    return segments.join(' ');
}
