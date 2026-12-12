import type {TPdfPageDisplayList} from '@contracts/pdfPageDisplayList';

import {paintPdfPageImage} from '@app/modules/pdf-viewer/runtime/rendering/paintPdfPageImage';

type TPath = Extract<TPdfPageDisplayList[number], {op: 'paint'}>['path'];

function trace(ctx: CanvasPath, path: TPath) {
    const c = path.coords;
    let offset = 0;
    for (const verb of path.ops) {
        switch (verb) {
            case 0:
                ctx.moveTo(c[offset++]!, c[offset++]!);
                break;
            case 1:
                ctx.lineTo(c[offset++]!, c[offset++]!);
                break;
            case 2:
                ctx.bezierCurveTo(c[offset++]!, c[offset++]!, c[offset++]!, c[offset++]!, c[offset++]!, c[offset++]!);
                break;
            case 3:
                ctx.rect(c[offset++]!, c[offset++]!, c[offset++]!, c[offset++]!);
                break;
            case 4:
                ctx.closePath();
                break;
            case 5:
                ctx.quadraticCurveTo(c[offset++]!, c[offset++]!, c[offset++]!, c[offset++]!);
                break;
        }
    }
}

// Paths are constructed in page space. Only the stroke pen and dash pattern
// use the current linear transform. Keep thin rules visible at thumbnail size.
function stroke(ctx: CanvasRenderingContext2D, width: number, matrix: number[] | undefined) {
    ctx.save();
    try {
        if (matrix) {
            ctx.transform(matrix[0]!, matrix[1]!, matrix[2]!, matrix[3]!, 0, 0);
        }
        const {a, b, c, d} = ctx.getTransform();
        const area = Math.abs(a * d - b * c);
        const pen = width || 1;
        const sx = Math.max(width ? 1 : 0, Math.hypot(c, d) / (area * pen));
        const sy = Math.max(width ? 1 : 0, Math.hypot(a, b) / (area * pen));
        if (sx === sy) {
            ctx.lineWidth = pen * sx;
        } else {
            ctx.scale(sx, sy);
            ctx.lineWidth = pen;
            const dashes = ctx.getLineDash();
            if (dashes.length) {
                const scale = Math.max(sx, sy);
                ctx.setLineDash(dashes.map((value) => value / scale));
                ctx.lineDashOffset /= scale;
            }
        }
        ctx.stroke();
    } finally {
        ctx.restore();
    }
}

function transform(ctx: CanvasRenderingContext2D, m: readonly number[]) {
    ctx.transform(m[0]!, m[1]!, m[2]!, m[3]!, m[4]!, m[5]!);
}

export function paintPdfDisplayList(
    ctx: CanvasRenderingContext2D,
    commands: TPdfPageDisplayList,
    viewport: readonly number[],
    device?: readonly number[],
    images?: ReadonlyMap<string, ImageBitmap>,
) {
    const saved: number[] = [];
    const glyphs: Path2D[] = [];
    let width = 1;
    ctx.save();
    try {
        ctx.fillStyle = '#fff';
        ctx.fillRect(0, 0, ctx.canvas.width, ctx.canvas.height);
        ctx.fillStyle = '#000';
        if (device) {
            transform(ctx, device);
        }
        transform(ctx, viewport);
        for (const item of commands) {
            switch (item.op) {
                case 'image': {
                    const image = images?.get(item.resource);
                    if (!image) {
                        throw new Error('Missing decoded page image');
                    }
                    paintPdfPageImage(ctx, item, image);
                    break;
                }
                case 'defineGlyph': {
                    const glyph = new Path2D();
                    trace(glyph, item.path);
                    glyphs.push(glyph);
                    break;
                }
                case 'drawGlyph':
                    ctx.save();
                    try {
                        transform(ctx, item.matrix);
                        ctx.fill(glyphs[item.index]!);
                    } finally {
                        ctx.restore();
                    }
                    break;
                case 'save':
                    ctx.save();
                    saved.push(width);
                    break;
                case 'restore':
                    ctx.restore();
                    width = saved.pop()!;
                    break;
                case 'setFillColor':
                    ctx.fillStyle = 'rgb(' + item.rgb.join(',') + ')';
                    break;
                case 'setStrokeColor':
                    ctx.strokeStyle = 'rgb(' + item.rgb.join(',') + ')';
                    break;
                case 'setLineWidth':
                    width = item.width;
                    break;
                case 'setLineCap':
                    ctx.lineCap = item.cap;
                    break;
                case 'setLineJoin':
                    ctx.lineJoin = item.join;
                    break;
                case 'setMiterLimit':
                    ctx.miterLimit = item.limit;
                    break;
                case 'setLineDash':
                    ctx.setLineDash(item.array);
                    ctx.lineDashOffset = item.phase;
                    break;
                case 'paint':
                    ctx.beginPath();
                    trace(ctx, item.path);
                    if (item.fill) {
                        ctx.fill(item.fill);
                    }
                    if (item.stroke) {
                        stroke(ctx, width, item.strokeMatrix);
                    }
                    if (item.clip) {
                        if (item.stroke) {
                            ctx.beginPath();
                            trace(ctx, item.path);
                        }
                        ctx.clip(item.clip);
                    }
                    break;
            }
        }
    } finally {
        for (let i = 0; i < saved.length; i++) {
            ctx.restore();
        }
        ctx.restore();
        ctx.beginPath();
    }
}
