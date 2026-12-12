import { afterEach, describe, expect, it, vi } from 'vitest';
import * as v from 'valibot';
import { PDF_PAGE_DISPLAY_LIST_SCHEMA, type TPdfPageDisplayList } from '@contracts/pdfPageDisplayList';
import { paintPdfDisplayList } from '@app/modules/pdf-viewer/runtime/rendering/paintPdfDisplayList';
import { cast } from '@tests/helpers/cast';

interface IRecordedOp {
    kind: 'fill' | 'stroke' | 'drawImage';
    globalAlpha: number;
    globalCompositeOperation: GlobalCompositeOperation;
    fillStyle: string;
    strokeStyle: string;
}

function createFakeContext(width = 100, height = 100) {
    const ops: IRecordedOp[] = [];
    const stack: Array<{
        globalAlpha: number;
        globalCompositeOperation: GlobalCompositeOperation;
        fillStyle: string;
        strokeStyle: string;
        lineWidth: number;
        lineCap: CanvasLineCap;
        lineJoin: CanvasLineJoin;
        miterLimit: number;
        lineDashOffset: number;
        dash: number[];
    }> = [];
    let dash: number[] = [];

    const ctx = {
        canvas: { width, height },
        globalAlpha: 1,
        globalCompositeOperation: 'source-over' as GlobalCompositeOperation,
        fillStyle: '#000',
        strokeStyle: '#000',
        lineWidth: 1,
        lineCap: 'butt' as CanvasLineCap,
        lineJoin: 'miter' as CanvasLineJoin,
        miterLimit: 10,
        lineDashOffset: 0,
        save: vi.fn(() => {
            stack.push({
                globalAlpha: ctx.globalAlpha,
                globalCompositeOperation: ctx.globalCompositeOperation,
                fillStyle: ctx.fillStyle,
                strokeStyle: ctx.strokeStyle,
                lineWidth: ctx.lineWidth,
                lineCap: ctx.lineCap,
                lineJoin: ctx.lineJoin,
                miterLimit: ctx.miterLimit,
                lineDashOffset: ctx.lineDashOffset,
                dash: [...dash],
            });
        }),
        restore: vi.fn(() => {
            const top = stack.pop();
            if (!top) {
                return;
            }
            ctx.globalAlpha = top.globalAlpha;
            ctx.globalCompositeOperation = top.globalCompositeOperation;
            ctx.fillStyle = top.fillStyle;
            ctx.strokeStyle = top.strokeStyle;
            ctx.lineWidth = top.lineWidth;
            ctx.lineCap = top.lineCap;
            ctx.lineJoin = top.lineJoin;
            ctx.miterLimit = top.miterLimit;
            ctx.lineDashOffset = top.lineDashOffset;
            dash = top.dash;
        }),
        transform: vi.fn(),
        scale: vi.fn(),
        getTransform: vi.fn(() => ({ a: 1, b: 0, c: 0, d: 1, e: 0, f: 0 })),
        setLineDash: vi.fn((next: number[]) => {
            dash = [...next];
        }),
        getLineDash: vi.fn(() => [...dash]),
        beginPath: vi.fn(),
        moveTo: vi.fn(),
        lineTo: vi.fn(),
        bezierCurveTo: vi.fn(),
        quadraticCurveTo: vi.fn(),
        rect: vi.fn(),
        closePath: vi.fn(),
        clip: vi.fn(),
        fillRect: vi.fn(),
        fill: vi.fn(() => {
            ops.push({
                kind: 'fill',
                globalAlpha: ctx.globalAlpha,
                globalCompositeOperation: ctx.globalCompositeOperation,
                fillStyle: ctx.fillStyle,
                strokeStyle: ctx.strokeStyle,
            });
        }),
        stroke: vi.fn(() => {
            ops.push({
                kind: 'stroke',
                globalAlpha: ctx.globalAlpha,
                globalCompositeOperation: ctx.globalCompositeOperation,
                fillStyle: ctx.fillStyle,
                strokeStyle: ctx.strokeStyle,
            });
        }),
        drawImage: vi.fn(() => {
            ops.push({
                kind: 'drawImage',
                globalAlpha: ctx.globalAlpha,
                globalCompositeOperation: ctx.globalCompositeOperation,
                fillStyle: ctx.fillStyle,
                strokeStyle: ctx.strokeStyle,
            });
        }),
    };

    return { ctx, ops, stack };
}

describe('PDF_PAGE_DISPLAY_LIST_SCHEMA alpha and blend mode contracts', () => {
    it('accepts valid alpha bounds and all 12 separable Canvas2D blend modes', () => {
        const modes = [
            'source-over',
            'multiply',
            'screen',
            'overlay',
            'darken',
            'lighten',
            'color-dodge',
            'color-burn',
            'hard-light',
            'soft-light',
            'difference',
            'exclusion',
        ] as const;
        const commands: TPdfPageDisplayList = [
            { op: 'setFillAlpha', alpha: 0 },
            { op: 'setStrokeAlpha', alpha: 1 },
            { op: 'setFillAlpha', alpha: 0.35 },
            { op: 'setStrokeAlpha', alpha: 0.85 },
            ...modes.map((mode) => ({ op: 'setBlendMode' as const, mode })),
        ];
        expect(v.safeParse(PDF_PAGE_DISPLAY_LIST_SCHEMA, commands).success).toBe(true);
    });

    it('rejects out-of-range alpha, non-finite alpha, and non-separable or unknown blend modes', () => {
        for (const bad of [
            [{ op: 'setFillAlpha', alpha: -0.01 }],
            [{ op: 'setFillAlpha', alpha: 1.01 }],
            [{ op: 'setStrokeAlpha', alpha: Number.NaN }],
            [{ op: 'setStrokeAlpha', alpha: Number.POSITIVE_INFINITY }],
            [{ op: 'setBlendMode', mode: 'hue' }],
            [{ op: 'setBlendMode', mode: 'saturation' }],
            [{ op: 'setBlendMode', mode: 'color' }],
            [{ op: 'setBlendMode', mode: 'luminosity' }],
            [{ op: 'setBlendMode', mode: 'destination-over' }],
        ]) {
            expect(v.safeParse(PDF_PAGE_DISPLAY_LIST_SCHEMA, bad).success).toBe(false);
        }
    });
});

describe('paintPdfDisplayList separate fill/stroke alpha and isolated blend backdrop', () => {
    afterEach(() => {
        vi.unstubAllGlobals();
    });

    it('applies separate fill and stroke alpha across combined fill+stroke and save/restore without allocating an OffscreenCanvas for normal blend', () => {
        const offscreenCtor = vi.fn();
        vi.stubGlobal('OffscreenCanvas', offscreenCtor);

        const { ctx, ops, stack } = createFakeContext();
        const commands: TPdfPageDisplayList = [
            { op: 'setFillColor', rgb: [255, 0, 0] },
            { op: 'setStrokeColor', rgb: [0, 0, 255] },
            { op: 'setFillAlpha', alpha: 0.25 },
            { op: 'setStrokeAlpha', alpha: 0.75 },
            {
                op: 'paint',
                path: { ops: [3], coords: [10, 10, 40, 40] },
                fill: 'nonzero',
                stroke: true,
            },
            { op: 'save' },
            { op: 'setFillAlpha', alpha: 0.5 },
            { op: 'setStrokeAlpha', alpha: 0.9 },
            {
                op: 'paint',
                path: { ops: [3], coords: [20, 20, 20, 20] },
                fill: 'nonzero',
                stroke: true,
            },
            { op: 'restore' },
            {
                op: 'paint',
                path: { ops: [3], coords: [50, 50, 10, 10] },
                fill: 'nonzero',
                stroke: true,
            },
        ];

        paintPdfDisplayList(cast(ctx), commands, [1, 0, 0, -1, 0, 100]);

        expect(offscreenCtor).not.toHaveBeenCalled();
        expect(stack).toHaveLength(0);
        expect(ops).toEqual([
            {
                kind: 'fill',
                globalAlpha: 0.25,
                globalCompositeOperation: 'source-over',
                fillStyle: 'rgb(255,0,0)',
                strokeStyle: 'rgb(0,0,255)',
            },
            {
                kind: 'stroke',
                globalAlpha: 0.75,
                globalCompositeOperation: 'source-over',
                fillStyle: 'rgb(255,0,0)',
                strokeStyle: 'rgb(0,0,255)',
            },
            {
                kind: 'fill',
                globalAlpha: 0.5,
                globalCompositeOperation: 'source-over',
                fillStyle: 'rgb(255,0,0)',
                strokeStyle: 'rgb(0,0,255)',
            },
            {
                kind: 'stroke',
                globalAlpha: 0.9,
                globalCompositeOperation: 'source-over',
                fillStyle: 'rgb(255,0,0)',
                strokeStyle: 'rgb(0,0,255)',
            },
            {
                kind: 'fill',
                globalAlpha: 0.25,
                globalCompositeOperation: 'source-over',
                fillStyle: 'rgb(255,0,0)',
                strokeStyle: 'rgb(0,0,255)',
            },
            {
                kind: 'stroke',
                globalAlpha: 0.75,
                globalCompositeOperation: 'source-over',
                fillStyle: 'rgb(255,0,0)',
                strokeStyle: 'rgb(0,0,255)',
            },
        ]);
    });

    it('routes non-normal blend modes through an isolated transparent OffscreenCanvas layer and composites onto white once', () => {
        const layerTarget = createFakeContext(120, 80);
        const createdLayers: Array<{ width: number; height: number; getContext: (type: string) => unknown }> = [];
        vi.stubGlobal(
            'OffscreenCanvas',
            class {
                public width: number;
                public height: number;
                public constructor(width: number, height: number) {
                    this.width = width;
                    this.height = height;
                    createdLayers.push(this);
                }
                public getContext(type: string) {
                    return type === '2d' ? layerTarget.ctx : null;
                }
            },
        );

        const main = createFakeContext(120, 80);
        const commands: TPdfPageDisplayList = [
            { op: 'setBlendMode', mode: 'difference' },
            { op: 'setFillColor', rgb: [204, 51, 25] },
            { op: 'setFillAlpha', alpha: 0.8 },
            { op: 'setStrokeAlpha', alpha: 0.4 },
            {
                op: 'paint',
                path: { ops: [3], coords: [10, 10, 60, 40] },
                fill: 'nonzero',
                stroke: true,
            },
        ];

        paintPdfDisplayList(cast(main.ctx), commands, [1, 0, 0, -1, 0, 80]);

        expect(createdLayers).toHaveLength(1);
        // Layer is released in finally
        expect(createdLayers[0]!.width).toBe(0);
        expect(createdLayers[0]!.height).toBe(0);
        // Main canvas fills white background, then draws the isolated layer once at source-over alpha 1
        expect(main.ctx.fillRect).toHaveBeenCalledWith(0, 0, 120, 80);
        expect(main.ops).toEqual([
            {
                kind: 'drawImage',
                globalAlpha: 1,
                globalCompositeOperation: 'source-over',
                fillStyle: '#fff',
                strokeStyle: '#000',
            },
        ]);
        // Layer receives the actual blended fill and stroke with separate alphas
        expect(layerTarget.ops).toEqual([
            {
                kind: 'fill',
                globalAlpha: 0.8,
                globalCompositeOperation: 'difference',
                fillStyle: 'rgb(204,51,25)',
                strokeStyle: '#000',
            },
            {
                kind: 'stroke',
                globalAlpha: 0.4,
                globalCompositeOperation: 'difference',
                fillStyle: 'rgb(204,51,25)',
                strokeStyle: '#000',
            },
        ]);
    });
});
