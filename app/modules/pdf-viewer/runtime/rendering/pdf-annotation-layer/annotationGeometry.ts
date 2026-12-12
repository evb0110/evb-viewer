import type { IPdfPage, IPdfViewport } from '@app/types/pdfDocument';
import {
    PDF_ANNOTATION_BORDER_STYLE,
    type IPdfAnnotationQuadBox,
    type IPageBounds,
    type IRenderablePdfAnnotation,
    type TAnnotationColorValue,
    type TAnnotationQuadPointsInput,
    type TQuarterRotation,
} from './annotationTypes';

const SVG_NS = 'http://www.w3.org/2000/svg';
const COORD_EPSILON = 1e-4;

export interface IPdfRect {
    readonly xMin: number;
    readonly yMin: number;
    readonly xMax: number;
    readonly yMax: number;
    readonly width: number;
    readonly height: number;
}

export interface IPercentBox {
    readonly leftPct: number;
    readonly topPct: number;
    readonly widthPct: number;
    readonly heightPct: number;
    readonly widthPdf: number;
    readonly heightPdf: number;
}

export interface INormalizedPoint {
    readonly x: number;
    readonly y: number;
}

export type TQuadClipShape =
    | {
          readonly kind: 'rect';
          readonly x: number;
          readonly y: number;
          readonly width: number;
          readonly height: number;
      }
    | {
          readonly kind: 'polygon';
          readonly points: readonly INormalizedPoint[];
      };

interface IRawDimsLike {
    readonly pageX?: number;
    readonly pageY?: number;
    readonly pageWidth?: number;
    readonly pageHeight?: number;
}

export function isFiniteNumber(value: unknown): value is number {
    return typeof value === 'number' && Number.isFinite(value);
}

export function formatCssNumber(value: number, decimals: number): string {
    const normalized = Math.abs(value) < 1e-10 ? 0 : value;
    const fixed = normalized.toFixed(decimals);
    return fixed.replace(/\.?0+$/u, '') || '0';
}

export function normalizeQuarterRotation(rotation: number | undefined): TQuarterRotation {
    if (!isFiniteNumber(rotation)) {
        return 0;
    }
    const normalized = ((Math.round(rotation) % 360) + 360) % 360;
    if (normalized === 90 || normalized === 180 || normalized === 270) {
        return normalized;
    }
    return 0;
}

export function resolveTotalScale(viewport: IPdfViewport): {
    scaleFactor: number;
    userUnit: number;
    totalScaleFactor: number;
} {
    const scaleFactor = isFiniteNumber(viewport.scale) && viewport.scale > 0 ? viewport.scale : 1;
    const userUnit = isFiniteNumber(viewport.userUnit) && viewport.userUnit > 0 ? viewport.userUnit : 1;
    return {
        scaleFactor,
        userUnit,
        totalScaleFactor: scaleFactor * userUnit,
    };
}

function readBoxBounds(box: readonly number[] | undefined): IPageBounds | null {
    if (!Array.isArray(box) || box.length < 4) {
        return null;
    }
    const [x0, y0, x1, y1] = box;
    if (!isFiniteNumber(x0) || !isFiniteNumber(y0) || !isFiniteNumber(x1) || !isFiniteNumber(y1)) {
        return null;
    }
    const pageWidth = Math.abs(x1 - x0);
    const pageHeight = Math.abs(y1 - y0);
    if (pageWidth <= 0 || pageHeight <= 0) {
        return null;
    }
    return {
        pageX: Math.min(x0, x1),
        pageY: Math.min(y0, y1),
        pageWidth,
        pageHeight,
    };
}

export function resolvePageBounds(viewport: IPdfViewport, page?: IPdfPage): IPageBounds {
    const fromViewBox = readBoxBounds(viewport.viewBox);
    if (fromViewBox) {
        return fromViewBox;
    }

    const rawDims = viewport.rawDims as IRawDimsLike | undefined;
    if (
        rawDims &&
        isFiniteNumber(rawDims.pageWidth) &&
        rawDims.pageWidth > 0 &&
        isFiniteNumber(rawDims.pageHeight) &&
        rawDims.pageHeight > 0
    ) {
        return {
            pageX: isFiniteNumber(rawDims.pageX) ? rawDims.pageX : 0,
            pageY: isFiniteNumber(rawDims.pageY) ? rawDims.pageY : 0,
            pageWidth: rawDims.pageWidth,
            pageHeight: rawDims.pageHeight,
        };
    }

    const fromPageView = readBoxBounds(page?.view);
    if (fromPageView) {
        return fromPageView;
    }

    const { totalScaleFactor } = resolveTotalScale(viewport);
    const rotation = normalizeQuarterRotation(viewport.rotation);
    const swapped = rotation === 90 || rotation === 270;
    const rawW = isFiniteNumber(viewport.width) && viewport.width > 0 ? viewport.width / totalScaleFactor : 1;
    const rawH = isFiniteNumber(viewport.height) && viewport.height > 0 ? viewport.height / totalScaleFactor : 1;
    return {
        pageX: 0,
        pageY: 0,
        pageWidth: swapped ? rawH : rawW,
        pageHeight: swapped ? rawW : rawH,
    };
}

function isQuadBox(value: unknown): value is IPdfAnnotationQuadBox {
    if (typeof value !== 'object' || value === null) {
        return false;
    }
    const candidate = value as Record<string, unknown>;
    return (
        isFiniteNumber(candidate.left) &&
        isFiniteNumber(candidate.top) &&
        isFiniteNumber(candidate.width) &&
        isFiniteNumber(candidate.height)
    );
}

function extractFlatQuadTuples(quadPoints: TAnnotationQuadPointsInput, pageBounds?: IPageBounds): number[][] {
    if (!quadPoints || typeof quadPoints !== 'object' || !('length' in quadPoints)) {
        return [];
    }
    const length = quadPoints.length;
    if (length === 0) {
        return [];
    }

    const first = (quadPoints as ArrayLike<unknown>)[0];

    // Flat number array or Float32Array: multiples of 8 PDF coordinates.
    if (typeof first === 'number') {
        const tupleCount = Math.floor(length / 8);
        const tuples: number[][] = [];
        for (let i = 0; i < tupleCount; i += 1) {
            const base = i * 8;
            const tuple: number[] = [];
            let valid = true;
            for (let k = 0; k < 8; k += 1) {
                const value = (quadPoints as ArrayLike<number>)[base + k];
                if (!isFiniteNumber(value)) {
                    valid = false;
                    break;
                }
                tuple.push(value);
            }
            if (valid) {
                tuples.push(tuple);
            }
        }
        return tuples;
    }

    // Nested 8-number tuples per quadrilateral.
    if (Array.isArray(first) && first.length >= 8) {
        const tuples: number[][] = [];
        for (let i = 0; i < length; i += 1) {
            const item = (quadPoints as readonly (readonly number[])[])[i];
            if (!Array.isArray(item) || item.length < 8) {
                continue;
            }
            const tuple = item.slice(0, 8);
            if (tuple.every(isFiniteNumber)) {
                tuples.push(tuple);
            }
        }
        return tuples;
    }

    // Normalized Rust MarkerRect boxes ({left, top, width, height} in [0..1] top-left page coords).
    if (pageBounds && isQuadBox(first)) {
        const tuples: number[][] = [];
        for (let i = 0; i < length; i += 1) {
            const box = (quadPoints as readonly IPdfAnnotationQuadBox[])[i];
            if (!isQuadBox(box) || box.width <= 0 || box.height <= 0) {
                continue;
            }
            const x0 = pageBounds.pageX + box.left * pageBounds.pageWidth;
            const x1 = pageBounds.pageX + (box.left + box.width) * pageBounds.pageWidth;
            const yTop = pageBounds.pageY + (1 - box.top) * pageBounds.pageHeight;
            const yBottom = pageBounds.pageY + (1 - (box.top + box.height)) * pageBounds.pageHeight;
            tuples.push([x0, yTop, x1, yTop, x0, yBottom, x1, yBottom]);
        }
        return tuples;
    }

    return [];
}

export function resolveAnnotationRect(annotation: IRenderablePdfAnnotation, pageBounds?: IPageBounds): IPdfRect | null {
    const rawRect = annotation.rect;
    if (rawRect && typeof rawRect === 'object' && 'length' in rawRect && rawRect.length >= 4) {
        const x0 = rawRect[0];
        const y0 = rawRect[1];
        const x1 = rawRect[2];
        const y1 = rawRect[3];
        if (isFiniteNumber(x0) && isFiniteNumber(y0) && isFiniteNumber(x1) && isFiniteNumber(y1)) {
            const xMin = Math.min(x0, x1);
            const xMax = Math.max(x0, x1);
            const yMin = Math.min(y0, y1);
            const yMax = Math.max(y0, y1);
            const width = xMax - xMin;
            const height = yMax - yMin;
            if (width > 0 && height > 0) {
                return { xMin, yMin, xMax, yMax, width, height };
            }
        }
    }

    const tuples = extractFlatQuadTuples(annotation.quadPoints, pageBounds);
    if (tuples.length === 0) {
        return null;
    }
    let xMin = Number.POSITIVE_INFINITY;
    let yMin = Number.POSITIVE_INFINITY;
    let xMax = Number.NEGATIVE_INFINITY;
    let yMax = Number.NEGATIVE_INFINITY;
    for (const tuple of tuples) {
        for (let i = 0; i < 8; i += 2) {
            const x = tuple[i]!;
            const y = tuple[i + 1]!;
            if (x < xMin) {
                xMin = x;
            }
            if (x > xMax) {
                xMax = x;
            }
            if (y < yMin) {
                yMin = y;
            }
            if (y > yMax) {
                yMax = y;
            }
        }
    }
    const width = xMax - xMin;
    const height = yMax - yMin;
    return width > 0 && height > 0 ? { xMin, yMin, xMax, yMax, width, height } : null;
}

export function doesRectIntersectPageBounds(rect: IPdfRect, bounds: IPageBounds): boolean {
    const pageRight = bounds.pageX + bounds.pageWidth;
    const pageTop = bounds.pageY + bounds.pageHeight;
    return rect.xMax > bounds.pageX && rect.xMin < pageRight && rect.yMax > bounds.pageY && rect.yMin < pageTop;
}

export function computeSectionPercentBox(rect: IPdfRect, bounds: IPageBounds, dontFlip: boolean): IPercentBox {
    const leftPdf = rect.xMin - bounds.pageX;
    const topPdf = dontFlip ? rect.yMin - bounds.pageY : bounds.pageY + bounds.pageHeight - rect.yMax;
    return {
        leftPct: (leftPdf / bounds.pageWidth) * 100,
        topPct: (topPdf / bounds.pageHeight) * 100,
        widthPct: (rect.width / bounds.pageWidth) * 100,
        heightPct: (rect.height / bounds.pageHeight) * 100,
        widthPdf: rect.width,
        heightPdf: rect.height,
    };
}

function orderQuadVertices(points: readonly INormalizedPoint[]): INormalizedPoint[] {
    let cx = 0;
    let cy = 0;
    for (const pt of points) {
        cx += pt.x;
        cy += pt.y;
    }
    cx /= points.length;
    cy /= points.length;
    return [...points].sort((a, b) => Math.atan2(a.y - cy, a.x - cx) - Math.atan2(b.y - cy, b.x - cx));
}

function computePolygonArea(ordered: readonly INormalizedPoint[]): number {
    let sum = 0;
    for (let i = 0; i < ordered.length; i += 1) {
        const curr = ordered[i]!;
        const next = ordered[(i + 1) % ordered.length]!;
        sum += curr.x * next.y - next.x * curr.y;
    }
    return Math.abs(sum) * 0.5;
}

function tryAxisAlignedRect(ordered: readonly INormalizedPoint[]): { x: number; y: number; width: number; height: number } | null {
    const xs = ordered.map((pt) => pt.x);
    const ys = ordered.map((pt) => pt.y);
    const minX = Math.min(...xs);
    const maxX = Math.max(...xs);
    const minY = Math.min(...ys);
    const maxY = Math.max(...ys);
    const width = maxX - minX;
    const height = maxY - minY;
    if (width <= COORD_EPSILON || height <= COORD_EPSILON) {
        return null;
    }
    const isAligned = ordered.every(
        (pt) =>
            (Math.abs(pt.x - minX) <= COORD_EPSILON || Math.abs(pt.x - maxX) <= COORD_EPSILON) &&
            (Math.abs(pt.y - minY) <= COORD_EPSILON || Math.abs(pt.y - maxY) <= COORD_EPSILON),
    );
    return isAligned ? { x: minX, y: minY, width, height } : null;
}

/**
 * Converts PDF `quadPoints` into normalized `objectBoundingBox` (`[0..1]`) SVG
 * clip shapes relative to the annotation `rect`. Returns an empty list if there
 * are no valid quads or if a single axis-aligned quad covers the entire `rect`.
 */
export function extractQuadClipShapes(
    quadPoints: TAnnotationQuadPointsInput,
    rect: IPdfRect,
    dontFlip: boolean,
    pageBounds?: IPageBounds,
): TQuadClipShape[] {
    const tuples = extractFlatQuadTuples(quadPoints, pageBounds);
    if (tuples.length === 0 || rect.width <= 0 || rect.height <= 0) {
        return [];
    }

    const shapes: TQuadClipShape[] = [];
    for (const tuple of tuples) {
        const normalized: INormalizedPoint[] = [];
        for (let i = 0; i < 8; i += 2) {
            const x = (tuple[i]! - rect.xMin) / rect.width;
            const y = dontFlip ? (tuple[i + 1]! - rect.yMin) / rect.height : (rect.yMax - tuple[i + 1]!) / rect.height;
            normalized.push({ x, y });
        }
        const ordered = orderQuadVertices(normalized);
        if (computePolygonArea(ordered) <= 1e-8) {
            continue;
        }
        const aligned = tryAxisAlignedRect(ordered);
        if (aligned) {
            shapes.push({
                kind: 'rect',
                x: aligned.x,
                y: aligned.y,
                width: aligned.width,
                height: aligned.height,
            });
        } else {
            shapes.push({
                kind: 'polygon',
                points: ordered,
            });
        }
    }

    if (shapes.length === 1 && shapes[0]!.kind === 'rect') {
        const only = shapes[0]!;
        if (
            only.x <= COORD_EPSILON &&
            only.y <= COORD_EPSILON &&
            only.x + only.width >= 1 - COORD_EPSILON &&
            only.y + only.height >= 1 - COORD_EPSILON
        ) {
            return [];
        }
    }

    return shapes;
}

export function appendQuadClipPath(section: HTMLElement, doc: Document, shapes: readonly TQuadClipShape[], clipId: string): void {
    if (shapes.length === 0) {
        return;
    }
    const svg = doc.createElementNS(SVG_NS, 'svg');
    svg.classList.add('quadrilateralsContainer');
    svg.setAttribute('aria-hidden', 'true');

    const defs = doc.createElementNS(SVG_NS, 'defs');
    const clipPath = doc.createElementNS(SVG_NS, 'clipPath');
    clipPath.setAttribute('id', clipId);
    clipPath.setAttribute('clipPathUnits', 'objectBoundingBox');

    for (const shape of shapes) {
        if (shape.kind === 'rect') {
            const rectEl = doc.createElementNS(SVG_NS, 'rect');
            rectEl.setAttribute('x', formatCssNumber(shape.x, 6));
            rectEl.setAttribute('y', formatCssNumber(shape.y, 6));
            rectEl.setAttribute('width', formatCssNumber(shape.width, 6));
            rectEl.setAttribute('height', formatCssNumber(shape.height, 6));
            clipPath.append(rectEl);
        } else {
            const polygonEl = doc.createElementNS(SVG_NS, 'polygon');
            const pointsAttr = shape.points.map((pt) => `${formatCssNumber(pt.x, 6)},${formatCssNumber(pt.y, 6)}`).join(' ');
            polygonEl.setAttribute('points', pointsAttr);
            clipPath.append(polygonEl);
        }
    }

    defs.append(clipPath);
    svg.append(defs);
    section.append(svg);
    section.style.clipPath = `url(#${clipId})`;
}

export function parseAnnotationColor(color: TAnnotationColorValue): string | null {
    if (!color) {
        return null;
    }
    if (typeof color === 'string') {
        const trimmed = color.trim();
        if (/^#[0-9a-f]{3}$|^#[0-9a-f]{6}$/iu.test(trimmed)) {
            return trimmed.toLowerCase();
        }
        return null;
    }
    if (typeof color !== 'object') {
        return null;
    }
    const r = (color as { readonly [index: number]: unknown })[0];
    const g = (color as { readonly [index: number]: unknown })[1];
    const b = (color as { readonly [index: number]: unknown })[2];
    if (!isFiniteNumber(r) || !isFiniteNumber(g) || !isFiniteNumber(b)) {
        return null;
    }
    const clamp = (channel: number) => Math.max(0, Math.min(255, Math.round(channel)));
    return `rgb(${clamp(r)}, ${clamp(g)}, ${clamp(b)})`;
}

function resolveBorderStyleCss(style: number | string | undefined): {
    cssStyle: string;
    underlineOnly: boolean;
} {
    if (typeof style === 'string') {
        switch (style.trim().toUpperCase()) {
            case 'D':
            case 'DASHED':
                return { cssStyle: 'dashed', underlineOnly: false };
            case 'B':
            case 'BEVELED':
                return { cssStyle: 'outset', underlineOnly: false };
            case 'I':
            case 'INSET':
                return { cssStyle: 'inset', underlineOnly: false };
            case 'U':
            case 'UNDERLINE':
                return { cssStyle: 'solid', underlineOnly: true };
            default:
                return { cssStyle: 'solid', underlineOnly: false };
        }
    }
    switch (style) {
        case PDF_ANNOTATION_BORDER_STYLE.DASHED:
            return { cssStyle: 'dashed', underlineOnly: false };
        case PDF_ANNOTATION_BORDER_STYLE.BEVELED:
            return { cssStyle: 'outset', underlineOnly: false };
        case PDF_ANNOTATION_BORDER_STYLE.INSET:
            return { cssStyle: 'inset', underlineOnly: false };
        case PDF_ANNOTATION_BORDER_STYLE.UNDERLINE:
            return { cssStyle: 'solid', underlineOnly: true };
        default:
            return { cssStyle: 'solid', underlineOnly: false };
    }
}

export function applyAnnotationBorderStyle(section: HTMLElement, annotation: IRenderablePdfAnnotation): void {
    if (annotation.hasAppearance === true) {
        return;
    }
    const borderStyle = annotation.borderStyle;
    if (!borderStyle || !isFiniteNumber(borderStyle.width) || borderStyle.width <= 0) {
        return;
    }
    const borderColor = parseAnnotationColor(annotation.borderColor ?? annotation.color);
    if (!borderColor) {
        return;
    }

    const widthExpr = `calc(${formatCssNumber(borderStyle.width, 2)}px * var(--total-scale-factor, 1))`;
    const { cssStyle, underlineOnly } = resolveBorderStyleCss(borderStyle.style);

    section.classList.add('hasBorder');
    section.style.borderColor = borderColor;
    if (underlineOnly) {
        section.style.borderStyle = 'none none solid none';
        section.style.borderWidth = `0px 0px ${widthExpr} 0px`;
    } else {
        section.style.borderStyle = cssStyle;
        section.style.borderWidth = widthExpr;
    }

    const rx = isFiniteNumber(borderStyle.horizontalCornerRadius) ? Math.max(0, borderStyle.horizontalCornerRadius) : 0;
    const ry = isFiniteNumber(borderStyle.verticalCornerRadius) ? Math.max(0, borderStyle.verticalCornerRadius) : 0;
    if (rx > 0 || ry > 0) {
        const rxExpr = `calc(${formatCssNumber(rx, 2)}px * var(--total-scale-factor, 1))`;
        const ryExpr = `calc(${formatCssNumber(ry, 2)}px * var(--total-scale-factor, 1))`;
        section.style.borderRadius = `${rxExpr} / ${ryExpr}`;
    }
}
