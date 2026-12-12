import { assertNever } from '@contracts/assertNever';
import type { TPdfPageDisplayList } from '@contracts/pdfPageDisplayList';

import { paintPdfPageImage } from '@app/modules/pdf-viewer/runtime/rendering/paintPdfPageImage';

type TPath = Extract<TPdfPageDisplayList[number], { op: 'paint' }>['path'];
type TCanvas2DContext = CanvasRenderingContext2D | OffscreenCanvasRenderingContext2D;

interface ISavedPaintState {
    width: number;
    fillAlpha: number;
    strokeAlpha: number;
}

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
            default:
                assertNever(verb);
        }
    }
}

// Paths are constructed in page space. Only the stroke pen and dash pattern
// use the current linear transform. Keep thin rules visible at thumbnail size.
function stroke(ctx: TCanvas2DContext, width: number, alpha: number, matrix: number[] | undefined) {
    ctx.save();
    try {
        ctx.globalAlpha = alpha;
        if (matrix) {
            ctx.transform(matrix[0]!, matrix[1]!, matrix[2]!, matrix[3]!, 0, 0);
        }
        const { a, b, c, d } = ctx.getTransform();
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

function transform(ctx: TCanvas2DContext, m: readonly number[]) {
    ctx.transform(m[0]!, m[1]!, m[2]!, m[3]!, m[4]!, m[5]!);
}

export function paintPdfDisplayList(
    surface: HTMLCanvasElement | CanvasRenderingContext2D,
    commands: TPdfPageDisplayList,
    viewport: readonly number[],
    device?: readonly number[],
    images?: ReadonlyMap<string, ImageBitmap>,
) {
    // On Chromium, accelerated Path2D fills can quantize glyph edges to four
    // coverage samples. Request software antialiasing when painting outlines
    // and leave image-only pages eligible for acceleration.
    const willReadFrequently = commands.some((item) => item.op === 'drawGlyph');
    const ctx = 'getContext' in surface ? surface.getContext('2d', { alpha: false, willReadFrequently }) : surface;
    if (!ctx) {
        throw new Error('Could not allocate a PDF display list canvas context');
    }
    const saved: ISavedPaintState[] = [];
    const glyphs: Path2D[] = [];
    let width = 1;
    let fillAlpha = 1;
    let strokeAlpha = 1;
    // ISO 32000-1 §11.4.7: the page group starts transparent and composites over
    // opaque white at the end. For `source-over` (Normal) alone, painting directly
    // onto white is algebraically identical; any other separable blend mode needs a
    // transparent OffscreenCanvas layer so it works even on `{alpha: false}` canvases.
    const needsIsolatedBackdrop =
        ctx.canvas.width > 0 && ctx.canvas.height > 0 && commands.some((item) => item.op === 'setBlendMode' && item.mode !== 'source-over');
    let layer: OffscreenCanvas | undefined;
    let target: TCanvas2DContext = ctx;
    ctx.save();
    try {
        ctx.globalAlpha = 1;
        ctx.globalCompositeOperation = 'source-over';
        ctx.fillStyle = '#fff';
        ctx.fillRect(0, 0, ctx.canvas.width, ctx.canvas.height);
        if (needsIsolatedBackdrop) {
            layer = new OffscreenCanvas(ctx.canvas.width, ctx.canvas.height);
            const layerCtx = layer.getContext('2d', { willReadFrequently });
            if (!layerCtx) {
                throw new Error('Could not allocate a PDF blend layer canvas');
            }
            target = layerCtx;
        }
        target.globalAlpha = 1;
        target.globalCompositeOperation = 'source-over';
        target.fillStyle = '#000';
        target.strokeStyle = '#000';
        target.lineWidth = 1;
        target.lineCap = 'butt';
        target.lineJoin = 'miter';
        target.miterLimit = 10;
        target.lineDashOffset = 0;
        if (typeof target.setLineDash === 'function') {
            target.setLineDash([]);
        }
        if (device) {
            transform(target, device);
        }
        transform(target, viewport);
        for (const item of commands) {
            switch (item.op) {
                case 'image': {
                    const image = images?.get(item.resource);
                    if (!image) {
                        throw new Error('Missing decoded page image');
                    }
                    paintPdfPageImage(target, item, image);
                    break;
                }
                case 'defineGlyph': {
                    const glyph = new Path2D();
                    trace(glyph, item.path);
                    glyphs.push(glyph);
                    break;
                }
                case 'drawGlyph':
                    target.save();
                    try {
                        transform(target, item.matrix);
                        target.fill(glyphs[item.index]!);
                    } finally {
                        target.restore();
                    }
                    break;
                case 'save':
                    target.save();
                    saved.push({ width, fillAlpha, strokeAlpha });
                    break;
                case 'restore': {
                    target.restore();
                    const frame = saved.pop();
                    if (!frame) {
                        break;
                    }
                    width = frame.width;
                    fillAlpha = frame.fillAlpha;
                    strokeAlpha = frame.strokeAlpha;
                    target.globalAlpha = fillAlpha;
                    break;
                }
                case 'setFillColor':
                    target.fillStyle = 'rgb(' + item.rgb.join(',') + ')';
                    break;
                case 'setStrokeColor':
                    target.strokeStyle = 'rgb(' + item.rgb.join(',') + ')';
                    break;
                case 'setFillAlpha':
                    fillAlpha = item.alpha;
                    target.globalAlpha = fillAlpha;
                    break;
                case 'setStrokeAlpha':
                    strokeAlpha = item.alpha;
                    break;
                case 'setBlendMode':
                    target.globalCompositeOperation = item.mode;
                    break;
                case 'setLineWidth':
                    width = item.width;
                    break;
                case 'setLineCap':
                    target.lineCap = item.cap;
                    break;
                case 'setLineJoin':
                    target.lineJoin = item.join;
                    break;
                case 'setMiterLimit':
                    target.miterLimit = item.limit;
                    break;
                case 'setLineDash':
                    target.setLineDash(item.array);
                    target.lineDashOffset = item.phase;
                    break;
                case 'paint':
                    target.beginPath();
                    trace(target, item.path);
                    if (item.fill) {
                        target.fill(item.fill);
                    }
                    if (item.stroke) {
                        stroke(target, width, strokeAlpha, item.strokeMatrix);
                    }
                    if (item.clip) {
                        if (item.stroke) {
                            target.beginPath();
                            trace(target, item.path);
                        }
                        target.clip(item.clip);
                    }
                    break;
                default:
                    assertNever(item);
            }
        }
        if (layer) {
            ctx.drawImage(layer, 0, 0);
        }
    } finally {
        for (let i = 0; i < saved.length; i++) {
            target.restore();
        }
        if (layer) {
            layer.width = 0;
            layer.height = 0;
        }
        ctx.restore();
        ctx.beginPath();
    }
}
