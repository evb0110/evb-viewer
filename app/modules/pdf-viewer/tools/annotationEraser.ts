import { assertNever } from '@contracts/assertNever';
import type { AnnotationId, IShapeEntity } from '@app/modules/pdf-viewer/engine/annotations/domain/annotationEntity';
import type { IAnnotationPageDimensions } from '@app/modules/pdf-viewer/engine/annotation-editor-geometry/annotationEditorGeometry';

interface IPoint {
    readonly x: number;
    readonly y: number;
}

type TSegment = readonly [IPoint, IPoint];

const ELLIPSE_SEGMENTS = 48;

function hasFill(shape: IShapeEntity) {
    return Boolean(shape.fill && shape.fill !== 'none' && shape.fill !== 'transparent');
}

function toPagePoint(point: IPoint, page: IAnnotationPageDimensions): IPoint {
    return {
        x: point.x * page.width,
        y: point.y * page.height,
    };
}

function polylineSegments(points: readonly IPoint[], closed: boolean): TSegment[] {
    if (points.length === 1) {
        return [[points[0]!, points[0]!]];
    }
    const segments: TSegment[] = [];
    for (let index = 1; index < points.length; index += 1) {
        segments.push([points[index - 1]!, points[index]!]);
    }
    if (closed && points.length > 2) {
        segments.push([points.at(-1)!, points[0]!]);
    }
    return segments;
}

function ellipsePoints(shape: IShapeEntity): IPoint[] {
    const { left, top, width, height } = shape.rect;
    return Array.from({ length: ELLIPSE_SEGMENTS }, (_, index) => {
        const angle = (index / ELLIPSE_SEGMENTS) * Math.PI * 2;
        return {
            x: left + width / 2 + (Math.cos(angle) * width) / 2,
            y: top + height / 2 + (Math.sin(angle) * height) / 2,
        };
    });
}

/** The outline a shape paints, as the editor layer draws it, in normalized page space. */
function shapeOutline(shape: IShapeEntity): TSegment[] {
    const { left, top, width, height } = shape.rect;
    switch (shape.tool) {
        case 'draw': {
            const strokes = shape.strokes?.length ? shape.strokes : shape.points ? [shape.points] : [];
            return strokes.flatMap((points) => polylineSegments(points, shape.pdfSubtype === 'Polygon'));
        }
        case 'line':
        case 'arrow': {
            const points = shape.points?.length ? shape.points : (shape.strokes?.[0] ?? []);
            const first = points[0] ?? { x: left, y: top };
            const last = points.at(-1) ?? { x: left + width, y: top + height };
            return [[first, last]];
        }
        case 'circle':
            return polylineSegments(ellipsePoints(shape), true);
        case 'rectangle':
            return polylineSegments(
                [
                    { x: left, y: top },
                    { x: left + width, y: top },
                    { x: left + width, y: top + height },
                    { x: left, y: top + height },
                ],
                true,
            );
        default:
            return assertNever(shape.tool);
    }
}

function isInsideFill(shape: IShapeEntity, point: IPoint) {
    const { left, top, width, height } = shape.rect;
    if (shape.tool === 'rectangle') {
        return point.x >= left && point.x <= left + width && point.y >= top && point.y <= top + height;
    }
    if (shape.tool === 'circle' && width > 0 && height > 0) {
        const dx = (point.x - (left + width / 2)) / (width / 2);
        const dy = (point.y - (top + height / 2)) / (height / 2);
        return dx * dx + dy * dy <= 1;
    }
    return false;
}

function cross(origin: IPoint, a: IPoint, b: IPoint) {
    return (a.x - origin.x) * (b.y - origin.y) - (a.y - origin.y) * (b.x - origin.x);
}

function segmentsCross([a, b]: TSegment, [c, d]: TSegment) {
    const abC = cross(a, b, c);
    const abD = cross(a, b, d);
    const cdA = cross(c, d, a);
    const cdB = cross(c, d, b);
    return ((abC > 0 && abD < 0) || (abC < 0 && abD > 0)) && ((cdA > 0 && cdB < 0) || (cdA < 0 && cdB > 0));
}

function pointSegmentDistance(point: IPoint, [a, b]: TSegment) {
    const dx = b.x - a.x;
    const dy = b.y - a.y;
    const lengthSquared = dx * dx + dy * dy;
    const t = lengthSquared === 0 ? 0 : Math.min(1, Math.max(0, ((point.x - a.x) * dx + (point.y - a.y) * dy) / lengthSquared));
    return Math.hypot(point.x - (a.x + t * dx), point.y - (a.y + t * dy));
}

function segmentDistance(first: TSegment, second: TSegment) {
    if (segmentsCross(first, second)) {
        return 0;
    }
    return Math.min(
        pointSegmentDistance(first[0], second),
        pointSegmentDistance(first[1], second),
        pointSegmentDistance(second[0], first),
        pointSegmentDistance(second[1], first),
    );
}

/**
 * The shapes an eraser touches as it moves from `from` to `to`, both in
 * normalized page space. Distances are measured in page points so the
 * eraser stays round on pages that are not square; `radius` is in points and
 * a shape's own half stroke width adds to it.
 */
export function shapesTouchedByEraser(
    shapes: readonly IShapeEntity[],
    from: IPoint,
    to: IPoint,
    radius: number,
    page: IAnnotationPageDimensions,
): AnnotationId[] {
    const path: TSegment = [toPagePoint(from, page), toPagePoint(to, page)];
    return shapes.flatMap((shape) => {
        if (hasFill(shape) && (isInsideFill(shape, from) || isInsideFill(shape, to))) {
            return [shape.identity.id];
        }
        const reach = radius + shape.strokeWidth / 2;
        const touched = shapeOutline(shape).some(
            ([start, end]) => segmentDistance(path, [toPagePoint(start, page), toPagePoint(end, page)]) <= reach,
        );
        return touched ? [shape.identity.id] : [];
    });
}
