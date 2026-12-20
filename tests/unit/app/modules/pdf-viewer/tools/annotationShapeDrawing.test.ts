import { describe, expect, it } from 'vitest';
import { DEFAULT_ANNOTATION_SETTINGS } from '@app/constants/annotationDefaults';
import { toCanonicalShapeEntity } from '@app/modules/pdf-viewer/annotations/annotationApplication';
import { asAnnotationId } from '@app/modules/pdf-viewer/engine/annotations/domain/annotationEntity';
import { getPointMinMaxBounds } from '@app/modules/pdf-viewer/engine/pdf-shape-resize/getPointMinMaxBounds';
import { toShapeRect } from '@app/modules/pdf-viewer/engine/pdf-shape-resize/toShapeRect';
import { getAllShapePoints } from '@app/modules/pdf-viewer/engine/pdf-shape-strokes/getAllShapePoints';
import { getShapeStrokePointSets } from '@app/modules/pdf-viewer/engine/pdf-shape-strokes/getShapeStrokePointSets';
import { beginShapeDrawing, createDrawingShape, finishDrawingShape } from '@app/modules/pdf-viewer/tools/annotationShapeDrawing';
import type { IShapeAnnotation, IShapePoint } from '@app/types/annotations';
import { requirePageIndex } from '@contracts/pageNumbers';

const PAGE = requirePageIndex(0);
const SAMPLE_RATE_HZ = 120;

/*
 * The copy-on-every-sample freehand update this suite pins the stroke buffer
 * against, kept as it was before the buffer replaced it. Every sample rebuilt
 * the stroke arrays and rescanned all points for the bounds.
 */
function clampUnit(value: number) {
    if (!Number.isFinite(value)) {
        return 0;
    }
    return Math.min(1, Math.max(0, value));
}

function referenceAppendDrawPoint(points: IShapePoint[], x: number, y: number) {
    const lastPoint = points[points.length - 1];
    if (lastPoint && Math.hypot(lastPoint.x - x, lastPoint.y - y) < 0.001) {
        return points;
    }
    return [
        ...points,
        {
            x,
            y,
        },
    ];
}

function referenceAppendBoundaryPoint(points: IShapePoint[], point: IShapePoint) {
    const lastPoint = points[points.length - 1];
    return lastPoint && lastPoint.x === point.x && lastPoint.y === point.y ? points : [...points, point];
}

function isInsidePage(point: IShapePoint) {
    return point.x >= 0 && point.x <= 1 && point.y >= 0 && point.y <= 1;
}

function pageEdgeCrossing(inside: IShapePoint, outside: IShapePoint): IShapePoint {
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

function referenceExtendInkStrokes(strokes: IShapePoint[][], previous: IShapePoint, current: IShapePoint) {
    const wasInside = isInsidePage(previous);
    const isInside = isInsidePage(current);
    const head = strokes.slice(0, -1);
    const last = strokes[strokes.length - 1] ?? [];
    if (wasInside && isInside) {
        return [...head, referenceAppendDrawPoint(last, current.x, current.y)];
    }
    if (wasInside) {
        return [...head, referenceAppendBoundaryPoint(last, pageEdgeCrossing(previous, current))];
    }
    if (isInside) {
        const reentry = referenceAppendBoundaryPoint([], pageEdgeCrossing(current, previous));
        return [...strokes, referenceAppendDrawPoint(reentry, current.x, current.y)];
    }
    return strokes;
}

function referenceUpdateInk(shape: IShapeAnnotation, rawX: number, rawY: number, previousRawPoint: IShapePoint): IShapeAnnotation {
    if (!Number.isFinite(rawX) || !Number.isFinite(rawY)) {
        return shape;
    }
    const strokes = referenceExtendInkStrokes(getShapeStrokePointSets(shape), previousRawPoint, {
        x: rawX,
        y: rawY,
    });
    const points = strokes[0] ?? [];
    const bounds = getPointMinMaxBounds(getAllShapePoints({ points, strokes }))!;
    const rect = toShapeRect(bounds, 0.0001);
    return {
        ...shape,
        x: rect.minX,
        y: rect.minY,
        width: rect.maxX - rect.minX,
        height: rect.maxY - rect.minY,
        points,
        strokes,
    };
}

/** Exact text of every number, including the sign of zero. */
function serializeGeometry(value: unknown) {
    return JSON.stringify(value, (_key, item: unknown) => (Object.is(item, -0) ? '-0' : item));
}

function geometryOf(shape: Pick<IShapeAnnotation, 'x' | 'y' | 'width' | 'height' | 'points' | 'strokes'>) {
    return {
        x: shape.x,
        y: shape.y,
        width: shape.width,
        height: shape.height,
        points: shape.points,
        strokes: shape.strokes,
    };
}

/** Bounds and per-path lengths: enough to compare an append-only preview at every sample. */
function previewShapeOf(shape: IShapeAnnotation) {
    return serializeGeometry([
        shape.x,
        shape.y,
        shape.width,
        shape.height,
        shape.points?.length,
        shape.strokes?.map((points) => points.length),
    ]);
}

function committedGeometry(shape: IShapeAnnotation | null) {
    if (!shape) {
        return null;
    }
    const entity = toCanonicalShapeEntity(shape, asAnnotationId('stroke'));
    return serializeGeometry({
        shape: geometryOf(shape),
        entity: {
            rect: entity.rect,
            points: entity.points,
            strokes: entity.strokes,
        },
    });
}

function drawWithReference([origin, ...samples]: readonly IShapePoint[]) {
    let draft = createDrawingShape(PAGE, 'draw', origin!.x, origin!.y, DEFAULT_ANNOTATION_SETTINGS);
    let previous = origin!;
    const previews = [previewShapeOf(draft)];
    for (const sample of samples) {
        draft = referenceUpdateInk(draft, sample.x, sample.y, previous);
        previous = sample;
        previews.push(previewShapeOf(draft));
    }
    return {
        previews,
        committed: committedGeometry(finishDrawingShape(draft)),
    };
}

function drawWithBuffer([origin, ...samples]: readonly IShapePoint[]) {
    const drawing = beginShapeDrawing(PAGE, 'draw', origin!.x, origin!.y, DEFAULT_ANNOTATION_SETTINGS);
    const previews = [previewShapeOf(drawing.shape())];
    for (const sample of samples) {
        drawing.extend(sample.x, sample.y);
        previews.push(previewShapeOf(drawing.shape()));
    }
    return {
        previews,
        committed: committedGeometry(finishDrawingShape(drawing.shape())),
    };
}

function mulberry32(seed: number) {
    let state = seed;
    return () => {
        state = (state + 0x6d2b79f5) | 0;
        let value = Math.imul(state ^ (state >>> 15), 1 | state);
        value = (value + Math.imul(value ^ (value >>> 7), 61 | value)) ^ value;
        return ((value ^ (value >>> 14)) >>> 0) / 4294967296;
    };
}

/**
 * A 120 Hz stylus stroke: a looping curve with sensor jitter and short holds
 * whose samples move less than the 0.001 filter, so some are dropped.
 */
function stylusTrace(count: number, amplitude: number, seed: number): IShapePoint[] {
    const random = mulberry32(seed);
    const trace: IShapePoint[] = [];
    for (let index = 0; trace.length < count; index += 1) {
        const time = index / SAMPLE_RATE_HZ;
        const point = {
            x:
                0.5 +
                amplitude * Math.sin(2 * Math.PI * 0.37 * time) +
                0.02 * Math.sin(2 * Math.PI * 3.1 * time) +
                (random() - 0.5) * 0.0004,
            y: 0.5 + amplitude * Math.sin(2 * Math.PI * 0.53 * time + 0.4) + 0.02 * Math.cos(2 * Math.PI * 2.3 * time),
        };
        trace.push(point);
        if (index % 97 === 0) {
            for (let hold = 0; hold < 6; hold += 1) {
                trace.push({
                    x: point.x + (random() - 0.5) * 0.0008,
                    y: point.y + (random() - 0.5) * 0.0008,
                });
            }
        }
    }
    return trace.slice(0, count);
}

/** Exact page-edge and filter-boundary samples spliced into a stroke. */
const EXACT_EDGE_SAMPLES: IShapePoint[] = [
    { x: 0.5, y: 0.5 },
    { x: 0, y: 0.5 },
    { x: 0.001, y: 0.5 },
    { x: 0.0019999, y: 0.5 },
    { x: 0.002, y: 0.5 },
    { x: -0, y: 0.25 },
    { x: 0.9995, y: 0.9995 },
    { x: 1.2, y: 1.2 },
    { x: Number.NaN, y: 0.4 },
    { x: 1, y: 0.75 },
    { x: 1.0000001, y: 0.75 },
    { x: 0.5, y: 1 },
    { x: 0.5, y: 1.3 },
    { x: -0.4, y: -0.4 },
    { x: 0.3, y: 0.3 },
    { x: 0.3, y: 0.3 },
];

describe('freehand stroke buffer', () => {
    it.each([
        ['an on-page stylus stroke', stylusTrace(1_250, 0.3, 17)],
        ['a stroke that leaves and reenters the page', stylusTrace(1_250, 0.62, 29)],
        ['exact edge and 0.001 filter samples', [...stylusTrace(400, 0.3, 41), ...EXACT_EDGE_SAMPLES, ...stylusTrace(400, 0.62, 43)]],
    ])('matches the copy-per-sample stroke at every sample and on commit for %s', (_name, trace) => {
        const reference = drawWithReference(trace);
        const buffered = drawWithBuffer(trace);

        expect(buffered.previews).toEqual(reference.previews);
        expect(reference.committed).not.toBeNull();
        expect(buffered.committed).toBe(reference.committed);
    });

    it('keeps a sample exactly 0.001 from the last kept point, drops a nearer one, and keeps edge crossings exact', () => {
        const drawing = beginShapeDrawing(PAGE, 'draw', 0, 0.5, DEFAULT_ANNOTATION_SETTINGS);
        for (const [x, y] of [
            [0.001, 0.5],
            [0.0019999, 0.5],
            [0.002, 0.5],
            [0.9995, 0.5],
            [1.2, 0.5],
            [1.2, 0.2],
            [0.9995, 0.2],
            [0.9, 0.2],
        ] as const) {
            drawing.extend(x, y);
        }

        expect(drawing.shape().strokes).toEqual([
            [
                { x: 0, y: 0.5 },
                { x: 0.001, y: 0.5 },
                { x: 0.002, y: 0.5 },
                { x: 0.9995, y: 0.5 },
                { x: 1, y: 0.5 },
            ],
            [
                { x: 1, y: 0.2 },
                { x: 0.9, y: 0.2 },
            ],
        ]);
    });

    it('appends each 120 Hz sample once and keeps per-frame preview work under 4 ms at p95', () => {
        // A widening two-turn spiral: every step is at least 0.002, so each
        // sample clears the 0.001 filter and the stroke keeps all 1,200.
        const trace = Array.from({ length: 1_200 }, (_, index) => {
            const angle = (4 * Math.PI * index) / 1_200;
            const radius = 0.2 + index * 0.0002;
            return {
                x: 0.5 + radius * Math.cos(angle),
                y: 0.5 + radius * Math.sin(angle),
            };
        });
        function drawAtFrameRate() {
            const [origin, ...samples] = trace;
            const drawing = beginShapeDrawing(PAGE, 'draw', origin!.x, origin!.y, DEFAULT_ANNOTATION_SETTINGS);
            drawing.extend(samples[0]!.x, samples[0]!.y);
            const stroke = drawing.shape().strokes![0]!;
            const frameMs: number[] = [];
            let rendered = '';
            // A 60 Hz display gets two 120 Hz samples per frame, then renders
            // the preview polyline once, as PdfShapeAnnotation formats it.
            for (let index = 1; index < samples.length; index += 2) {
                const started = performance.now();
                for (const sample of samples.slice(index, index + 2)) {
                    drawing.extend(sample.x, sample.y);
                }
                const preview = drawing.shape();
                rendered = preview.points!.map((point) => `${point.x},${point.y}`).join(' ');
                frameMs.push(performance.now() - started);
            }
            return {
                stroke,
                drawing,
                rendered,
                frameMs,
            };
        }

        drawAtFrameRate();
        const { stroke, drawing, rendered, frameMs } = drawAtFrameRate();
        const finished = finishDrawingShape(drawing.shape())!;
        const sorted = frameMs.toSorted((left, right) => left - right);
        const p95 = sorted[Math.ceil(sorted.length * 0.95) - 1]!;

        expect(stroke).toHaveLength(1_200);
        expect(drawing.shape().strokes).toEqual([stroke]);
        expect(drawing.shape().strokes![0]).toBe(stroke);
        expect(finished.points).toBe(stroke);
        expect(rendered.split(' ')).toHaveLength(1_200);
        expect(p95).toBeLessThan(4);
    });
});

it('uses the same pressure-derived Ink width during preview and on commit, ignoring hover, lift and invalid samples', () => {
    const drawing = beginShapeDrawing(PAGE, 'draw', 0.1, 0.1, { ...DEFAULT_ANNOTATION_SETTINGS, inkThickness: 4 });
    drawing.extend(0.2, 0.2, 0.5);
    drawing.extend(0.3, 0.3, 1);
    drawing.extend(0.4, 0.4, Number.NaN);
    drawing.extend(0.5, 0.5, 0);
    expect(drawing.shape().strokeWidth).toBe(5);
    expect(finishDrawingShape(drawing.shape())?.strokeWidth).toBe(5);
});

it.each([
    ['off', 4, 4],
    ['normal', 2, 6],
    ['strong', 1, 8],
] as const)('scales Ink width by mean pen pressure with the %s response', (response, lightWidth, firmWidth) => {
    const settings = { ...DEFAULT_ANNOTATION_SETTINGS, inkThickness: 4 };
    const light = beginShapeDrawing(PAGE, 'draw', 0.1, 0.1, settings, response);
    light.extend(0.2, 0.2, 0.01);
    light.extend(0.3, 0.3, 0.01);
    const firm = beginShapeDrawing(PAGE, 'draw', 0.1, 0.1, settings, response);
    firm.extend(0.2, 0.2, 1);
    firm.extend(0.3, 0.3, 1);
    expect(light.shape().strokeWidth).toBeCloseTo(lightWidth, 1);
    expect(firm.shape().strokeWidth).toBeCloseTo(firmWidth, 5);
    expect(finishDrawingShape(firm.shape())?.strokeWidth).toBeCloseTo(firmWidth, 5);
});
