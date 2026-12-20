import type { TPageIndex } from '@contracts/pageNumbers';
import type { TPenPressureResponse } from '@contracts/shared';
import { createEpochMs } from '@contracts/timestamps';

import type { IAnnotationSettings, IShapeAnnotation, IShapePoint, TDrawableShapeType } from '@app/types/annotations';
import type { IShapeAnnotationConstructionOptions } from '@app/types/shapeAnnotationConstructionOptions';
import { getPointMinMaxBounds } from '@app/modules/pdf-viewer/engine/pdf-shape-resize/getPointMinMaxBounds';
import type { IShapeBounds } from '@app/modules/pdf-viewer/engine/pdf-shape-resize/shapeBounds';
import { toShapeRect } from '@app/modules/pdf-viewer/engine/pdf-shape-resize/toShapeRect';
import { getAllShapePoints } from '@app/modules/pdf-viewer/engine/pdf-shape-strokes/getAllShapePoints';
import { getShapeStrokePointSets } from '@app/modules/pdf-viewer/engine/pdf-shape-strokes/getShapeStrokePointSets';
import { createBrowserSafeId } from '@app/utils/browserSafe';

const MIN_DRAWN_SHAPE_SIZE = 0.005;

/**
 * How far mean pen pressure moves an Ink stroke's width from its preset:
 * the width is `preset * (1 + gain * (pressure - 0.5))`, so neutral pressure
 * keeps the preset whatever the response.
 */
export const PEN_PRESSURE_GAIN = {
    off: 0,
    normal: 1,
    strong: 2,
} as const satisfies Readonly<Record<TPenPressureResponse, number>>;
const MIN_PRESSURE_WIDTH_FACTOR = 0.25;

export interface IBuildShapeAnnotationOptions extends IShapeAnnotationConstructionOptions {
    pageIndex: TPageIndex;
}

interface IShapeDrawingOrigin {
    x: number;
    y: number;
}

function generateShapeId() {
    return createBrowserSafeId('shape');
}

function resolveShapeBounds(shape: Pick<IShapeAnnotation, 'x' | 'y' | 'width' | 'height' | 'points' | 'strokes'>) {
    const bounds = getPointMinMaxBounds(getAllShapePoints(shape));
    if (!bounds) {
        return {
            x: shape.x,
            y: shape.y,
            width: shape.width,
            height: shape.height,
        };
    }

    const rect = toShapeRect(bounds, 0.0001);
    return {
        x: rect.minX,
        y: rect.minY,
        width: rect.maxX - rect.minX,
        height: rect.maxY - rect.minY,
    };
}

/**
 * The geometry of a freehand stroke while it is drawn. It owns its point
 * arrays and appends to them in place, and it widens its bounds with each
 * kept point, so a sample costs one push instead of a copy of every earlier
 * point. Coordinates stay full double precision: the committed stroke must be
 * the exact points the pointer produced.
 */
interface IInkStrokeBuffer {
    strokes: IShapePoint[][];
    bounds: IShapeBounds;
}

function pushInkPoint(buffer: IInkStrokeBuffer, stroke: IShapePoint[], point: IShapePoint) {
    stroke.push(point);
    const { bounds } = buffer;
    bounds.minX = Math.min(bounds.minX, point.x);
    bounds.minY = Math.min(bounds.minY, point.y);
    bounds.maxX = Math.max(bounds.maxX, point.x);
    bounds.maxY = Math.max(bounds.maxY, point.y);
}

function appendDrawPoint(buffer: IInkStrokeBuffer, stroke: IShapePoint[], x: number, y: number) {
    const lastPoint = stroke[stroke.length - 1];
    if (lastPoint && Math.hypot(lastPoint.x - x, lastPoint.y - y) < 0.001) {
        return;
    }
    pushInkPoint(buffer, stroke, {
        x,
        y,
    });
}

// A page-edge crossing is an exact endpoint, so the 0.001 sample filter must
// not move it. Only an identical point is dropped.
function appendBoundaryPoint(buffer: IInkStrokeBuffer, stroke: IShapePoint[], point: IShapePoint) {
    const lastPoint = stroke[stroke.length - 1];
    if (lastPoint && lastPoint.x === point.x && lastPoint.y === point.y) {
        return;
    }
    pushInkPoint(buffer, stroke, point);
}

function isInsidePage(point: IShapeDrawingOrigin) {
    return point.x >= 0 && point.x <= 1 && point.y >= 0 && point.y <= 1;
}

/**
 * Where the segment from an inside point to an outside point crosses the page
 * edge, in normalized page coordinates. Scaling and quarter-turn rotation keep
 * that crossing on the same segment, so no pixel-space correction is needed.
 */
function pageEdgeCrossing(inside: IShapeDrawingOrigin, outside: IShapeDrawingOrigin): IShapePoint {
    const dx = outside.x - inside.x;
    const dy = outside.y - inside.y;
    const tx = dx > 0 ? (1 - inside.x) / dx : dx < 0 ? -inside.x / dx : Infinity;
    const ty = dy > 0 ? (1 - inside.y) / dy : dy < 0 ? -inside.y / dy : Infinity;
    const t = Math.min(tx, ty, 1);
    return {
        x: clampUnit(inside.x + t * dx),
        y: clampUnit(inside.y + t * dy),
    };
}

/**
 * Extends a freehand stroke the way Chromium's PDF ink module does: samples
 * off the page draw nothing, leaving the page ends the current path at the
 * edge crossing, and coming back starts a new path at the reentry crossing.
 * The paths stay one shape, so selection, undo and save treat the gesture as
 * one mark instead of joining its pieces along the page edge.
 */
function extendInkStrokes(buffer: IInkStrokeBuffer, previous: IShapeDrawingOrigin, current: IShapeDrawingOrigin) {
    const wasInside = isInsidePage(previous);
    const isInside = isInsidePage(current);
    const last = buffer.strokes[buffer.strokes.length - 1];
    if (wasInside && isInside) {
        if (last) {
            appendDrawPoint(buffer, last, current.x, current.y);
        }
        return;
    }
    if (wasInside) {
        if (last) {
            appendBoundaryPoint(buffer, last, pageEdgeCrossing(previous, current));
        }
        return;
    }
    if (isInside) {
        const reentry: IShapePoint[] = [];
        buffer.strokes.push(reentry);
        appendBoundaryPoint(buffer, reentry, pageEdgeCrossing(current, previous));
        appendDrawPoint(buffer, reentry, current.x, current.y);
    }
}

function getShapePathLength(points: IShapePoint[]) {
    let length = 0;
    for (let index = 1; index < points.length; index += 1) {
        const previous = points[index - 1];
        const current = points[index];
        if (!previous || !current) {
            continue;
        }
        length += Math.hypot(current.x - previous.x, current.y - previous.y);
    }
    return length;
}

function isLineLikeShape(shape: IShapeAnnotation) {
    return shape.type === 'line' || shape.type === 'arrow';
}

function createInitialDrawPoint(x: number, y: number): IShapePoint {
    return {
        x,
        y,
    };
}

function resolveDrawingFillColor(tool: TDrawableShapeType, settings: IAnnotationSettings) {
    if (tool === 'draw' || settings.shapeFillColor === 'transparent') {
        return undefined;
    }
    return settings.shapeFillColor;
}

function resolveDrawingShapeType(tool: TDrawableShapeType) {
    return tool === 'draw' ? 'polyline' : tool;
}

function resolveDrawingStyle(tool: TDrawableShapeType, settings: IAnnotationSettings) {
    if (tool === 'draw') {
        return {
            color: settings.inkColor,
            opacity: settings.inkOpacity,
            strokeWidth: settings.inkThickness,
            fillColor: undefined,
        };
    }

    return {
        color: settings.shapeColor,
        opacity: settings.shapeOpacity,
        strokeWidth: settings.shapeStrokeWidth,
        fillColor: resolveDrawingFillColor(tool, settings),
    };
}

function clampUnit(value: number) {
    if (!Number.isFinite(value)) {
        return 0;
    }
    return Math.min(1, Math.max(0, value));
}

function normalizeOptionalPoint(value: number | undefined, fallback: number) {
    return typeof value === 'number' && Number.isFinite(value) ? clampUnit(value) : fallback;
}

function normalizeOptionalPositiveNumber(value: number | undefined, fallback: number) {
    return typeof value === 'number' && Number.isFinite(value) ? Math.max(0, value) : fallback;
}

function normalizeStyleColor(value: string | undefined, fallback: string) {
    const color = value?.trim();
    return color && color.length > 0 ? color : fallback;
}

function normalizeGeometryPoint(point: IShapePoint): IShapePoint {
    return {
        x: clampUnit(point.x),
        y: clampUnit(point.y),
    };
}

function normalizeGeometryPoints(points: IShapePoint[] | undefined) {
    const normalized = points?.filter((point) => Number.isFinite(point.x) && Number.isFinite(point.y)).map(normalizeGeometryPoint) ?? [];
    return normalized.length > 0 ? normalized : null;
}

function normalizeGeometryStrokes(strokes: IShapePoint[][] | undefined) {
    const normalized = strokes?.map((points) => normalizeGeometryPoints(points) ?? []).filter((points) => points.length > 0) ?? [];
    return normalized.length > 0 ? normalized : null;
}

function resolveGeometryFillColor(tool: TDrawableShapeType, settings: IAnnotationSettings, fillColor: string | null | undefined) {
    if (fillColor === null || fillColor === 'transparent') {
        return undefined;
    }

    const normalized = fillColor?.trim();
    return normalized && normalized.length > 0 ? normalized : resolveDrawingFillColor(tool, settings);
}

function applyGeometryStyle(
    shape: IShapeAnnotation,
    tool: TDrawableShapeType,
    settings: IAnnotationSettings,
    options: IBuildShapeAnnotationOptions,
): IShapeAnnotation {
    const style = resolveDrawingStyle(tool, settings);
    return {
        ...shape,
        color: normalizeStyleColor(options.color, style.color),
        fillColor: resolveGeometryFillColor(tool, settings, options.fillColor),
        opacity: Math.min(1, normalizeOptionalPositiveNumber(options.opacity, style.opacity)),
        strokeWidth: normalizeOptionalPositiveNumber(options.strokeWidth, style.strokeWidth),
    };
}

function applyBoxGeometry(shape: IShapeAnnotation, options: IBuildShapeAnnotationOptions): IShapeAnnotation {
    const startX = clampUnit(options.x);
    const startY = clampUnit(options.y);
    const hasEndPoint = typeof options.x2 === 'number' || typeof options.y2 === 'number';
    if (hasEndPoint) {
        const endX = normalizeOptionalPoint(options.x2, startX);
        const endY = normalizeOptionalPoint(options.y2, startY);
        const minX = Math.min(startX, endX);
        const minY = Math.min(startY, endY);
        return {
            ...shape,
            x: minX,
            y: minY,
            width: Math.abs(endX - startX),
            height: Math.abs(endY - startY),
        };
    }

    return {
        ...shape,
        x: startX,
        y: startY,
        width: Math.min(1 - startX, normalizeOptionalPositiveNumber(options.width, 0)),
        height: Math.min(1 - startY, normalizeOptionalPositiveNumber(options.height, 0)),
    };
}

function applyLineGeometry(shape: IShapeAnnotation, options: IBuildShapeAnnotationOptions): IShapeAnnotation {
    const x = clampUnit(options.x);
    const y = clampUnit(options.y);
    const x2 = normalizeOptionalPoint(options.x2, Math.min(1, x + normalizeOptionalPositiveNumber(options.width, 0)));
    const y2 = normalizeOptionalPoint(options.y2, Math.min(1, y + normalizeOptionalPositiveNumber(options.height, 0)));

    return {
        ...shape,
        x,
        y,
        x2,
        y2,
        width: Math.abs(x2 - x),
        height: Math.abs(y2 - y),
    };
}

function applyInkGeometry(shape: IShapeAnnotation, options: IBuildShapeAnnotationOptions): IShapeAnnotation {
    const fallbackPoints = [
        {
            x: clampUnit(options.x),
            y: clampUnit(options.y),
        },
        {
            x: normalizeOptionalPoint(options.x2, clampUnit(options.x)),
            y: normalizeOptionalPoint(options.y2, clampUnit(options.y)),
        },
    ];
    const normalizedPoints = normalizeGeometryPoints(options.points);
    const strokes = normalizeGeometryStrokes(options.strokes) ?? (normalizedPoints ? [normalizedPoints] : [fallbackPoints]);
    const points = strokes[0] ?? fallbackPoints;
    return {
        ...shape,
        ...resolveShapeBounds({
            ...shape,
            points,
            strokes,
        }),
        points,
        strokes,
        pdfSubtype: 'Ink',
    };
}

function createLineDrawingGeometry(tool: TDrawableShapeType, x: number, y: number) {
    if (tool !== 'line' && tool !== 'arrow') {
        return {};
    }

    return {
        x2: x,
        y2: y,
    };
}

function createInkDrawingGeometry(tool: TDrawableShapeType, x: number, y: number) {
    if (tool !== 'draw') {
        return {};
    }

    return {
        points: [createInitialDrawPoint(x, y)],
        strokes: [[createInitialDrawPoint(x, y)]],
        pdfSubtype: 'Ink' as const,
    };
}

function createArrowDrawingGeometry(tool: TDrawableShapeType) {
    if (tool !== 'arrow') {
        return {};
    }

    return { lineEndStyle: 'closedArrow' as const };
}

export function createDrawingShape(
    pageIndex: TPageIndex,
    tool: TDrawableShapeType,
    rawX: number,
    rawY: number,
    settings: IAnnotationSettings,
): IShapeAnnotation {
    // A captured pointer reports positions outside the page. Geometry past the
    // unit square cannot be written to the PDF and blocks the whole save.
    const x = clampUnit(rawX);
    const y = clampUnit(rawY);
    const style = resolveDrawingStyle(tool, settings);
    const createdAt = createEpochMs();
    return {
        id: generateShapeId(),
        type: resolveDrawingShapeType(tool),
        pageIndex,
        x,
        y,
        width: 0,
        height: 0,
        ...createLineDrawingGeometry(tool, x, y),
        ...style,
        ...createInkDrawingGeometry(tool, x, y),
        source: 'local',
        stableKey: `evb-shape:${crypto.randomUUID()}`,
        ...createArrowDrawingGeometry(tool),
        createdAt,
        modifiedAt: createdAt,
    };
}

export function buildShapeAnnotation(options: IBuildShapeAnnotationOptions, settings: IAnnotationSettings): IShapeAnnotation | null {
    const baseShape = applyGeometryStyle(
        createDrawingShape(options.pageIndex, options.tool, options.x, options.y, settings),
        options.tool,
        settings,
        options,
    );
    const shape = (() => {
        if (options.tool === 'draw') {
            return applyInkGeometry(baseShape, options);
        }
        if (options.tool === 'line' || options.tool === 'arrow') {
            return applyLineGeometry(baseShape, options);
        }
        return applyBoxGeometry(baseShape, options);
    })();

    return finishDrawingShape(shape);
}

function isDrawableFinishedShape(shape: IShapeAnnotation) {
    if (shape.type === 'polyline') {
        const length = getShapeStrokePointSets(shape)
            .filter((points) => points.length >= 2)
            .reduce((total, points) => total + getShapePathLength(points), 0);
        return length >= MIN_DRAWN_SHAPE_SIZE;
    }

    if (isLineLikeShape(shape)) {
        const dx = (shape.x2 ?? shape.x) - shape.x;
        const dy = (shape.y2 ?? shape.y) - shape.y;
        return Math.hypot(dx, dy) >= MIN_DRAWN_SHAPE_SIZE;
    }

    return shape.width >= MIN_DRAWN_SHAPE_SIZE && shape.height >= MIN_DRAWN_SHAPE_SIZE;
}

/**
 * Returns the finished drawing, or null when it is too small to keep. A
 * freehand stroke drops the single-point pieces a page exit can leave: they
 * paint nothing and the PDF writer rejects them.
 */
export function finishDrawingShape(shape: IShapeAnnotation): IShapeAnnotation | null {
    if (!isDrawableFinishedShape(shape)) {
        return null;
    }
    if (shape.type !== 'polyline') {
        return shape;
    }
    const strokes = getShapeStrokePointSets(shape).filter((points) => getShapePathLength(points) > 0);
    const points = strokes[0] ?? [];
    return {
        ...shape,
        ...resolveShapeBounds({
            ...shape,
            points,
            strokes,
        }),
        points,
        strokes,
    };
}

/**
 * A shape following one pointer gesture. `extend` takes each unclamped pointer
 * position; a freehand stroke needs the unclamped previous position to find
 * where the pointer crossed the page edge.
 */
export interface IShapeDrawing {
    extend(rawX: number, rawY: number, pressure?: number): void;
    /**
     * The shape as drawn so far. For a freehand stroke the returned point
     * arrays are the live stroke's own and keep growing with later samples,
     * so read it for one render or pass it to `finishDrawingShape` at the end
     * of the gesture; do not keep it as a snapshot.
     */
    shape(): IShapeAnnotation;
}

function updateOutlineShapeForPoint(shape: IShapeAnnotation, drawOrigin: IShapePoint, rawX: number, rawY: number): IShapeAnnotation {
    const x = clampUnit(rawX);
    const y = clampUnit(rawY);
    if (isLineLikeShape(shape)) {
        return {
            ...shape,
            x2: x,
            y2: y,
        };
    }

    const minX = Math.min(drawOrigin.x, x);
    const minY = Math.min(drawOrigin.y, y);
    const maxX = Math.max(drawOrigin.x, x);
    const maxY = Math.max(drawOrigin.y, y);
    return {
        ...shape,
        x: minX,
        y: minY,
        width: maxX - minX,
        height: maxY - minY,
    };
}

function beginInkDrawing(initial: IShapeAnnotation, rawOrigin: IShapeDrawingOrigin, pressureGain: number): IShapeDrawing {
    // `createDrawingShape` starts the stroke with the single point (x, y).
    const buffer: IInkStrokeBuffer = {
        strokes: getShapeStrokePointSets(initial).map((points) => [...points]),
        bounds: {
            minX: initial.x,
            minY: initial.y,
            maxX: initial.x,
            maxY: initial.y,
        },
    };
    let previous = rawOrigin;
    let hasExtended = false;
    // A PDF Ink annotation has one border width. Track mean contact
    // pressure so preview and persisted geometry use exactly the same
    // width; neutral pressure (0.5) and non-pen strokes keep the preset.
    // `pressureGain` 0 ignores pressure.
    let pressureSum = 0;
    let pressureCount = 0;
    return {
        extend(rawX, rawY, pressure) {
            const current = {
                x: rawX,
                y: rawY,
            };
            if (Number.isFinite(rawX) && Number.isFinite(rawY)) {
                if (pressure !== undefined && pressure > 0 && pressure <= 1 && isInsidePage(current)) {
                    pressureSum += pressure;
                    pressureCount++;
                }
                extendInkStrokes(buffer, previous, current);
                hasExtended = true;
            }
            previous = current;
        },
        shape() {
            if (!hasExtended) {
                return initial;
            }
            const rect = toShapeRect(buffer.bounds, 0.0001);
            return {
                ...initial,
                strokeWidth: pressureCount
                    ? initial.strokeWidth * Math.max(MIN_PRESSURE_WIDTH_FACTOR, 1 + pressureGain * (pressureSum / pressureCount - 0.5))
                    : initial.strokeWidth,
                x: rect.minX,
                y: rect.minY,
                width: rect.maxX - rect.minX,
                height: rect.maxY - rect.minY,
                points: buffer.strokes[0] ?? [],
                strokes: [...buffer.strokes],
            };
        },
    };
}

export function beginShapeDrawing(
    pageIndex: TPageIndex,
    tool: TDrawableShapeType,
    rawX: number,
    rawY: number,
    settings: IAnnotationSettings,
    pressure: TPenPressureResponse = 'normal',
): IShapeDrawing {
    const initial = createDrawingShape(pageIndex, tool, rawX, rawY, settings);
    const rawOrigin = {
        x: rawX,
        y: rawY,
    };
    if (initial.type === 'polyline') {
        return beginInkDrawing(initial, rawOrigin, PEN_PRESSURE_GAIN[pressure]);
    }
    const drawOrigin = normalizeGeometryPoint(rawOrigin);
    let current = initial;
    return {
        extend(rawX, rawY) {
            if (Number.isFinite(rawX) && Number.isFinite(rawY)) {
                current = updateOutlineShapeForPoint(current, drawOrigin, rawX, rawY);
            }
        },
        shape: () => current,
    };
}
