import type { TPdfPageImageCommand } from '@contracts/pdfPageDisplayList';
import { getStencilBitmapRgb } from '@app/modules/pdf-viewer/runtime/rendering/decodePdfPageImageBitmap';

function isOpaqueBlackFillStyle(fillStyle: string | CanvasGradient | CanvasPattern): boolean {
    if (typeof fillStyle !== 'string') {
        return false;
    }
    const normalized = fillStyle.trim().toLowerCase().replace(/\s+/g, '');
    return normalized === '#000000' || normalized === '#000' || normalized === 'rgb(0,0,0)' || normalized === 'rgba(0,0,0,1)';
}

function isOpaqueWhiteFillStyle(fillStyle: string | CanvasGradient | CanvasPattern): boolean {
    if (typeof fillStyle !== 'string') {
        return false;
    }
    const normalized = fillStyle.trim().toLowerCase().replace(/\s+/g, '');
    return normalized === '#ffffff' || normalized === '#fff' || normalized === 'rgb(255,255,255)' || normalized === 'rgba(255,255,255,1)';
}

type TImage = ImageBitmap | OffscreenCanvas;
type TCanvas2DContext = CanvasRenderingContext2D | OffscreenCanvasRenderingContext2D;

function scratch(width: number, height: number) {
    const canvas = new OffscreenCanvas(width, height);
    const ctx = canvas.getContext('2d');
    if (!ctx) {
        throw new Error('Could not allocate a PDF image canvas');
    }
    return ctx;
}

function release(image: TImage) {
    if (image instanceof OffscreenCanvas) {
        image.width = 0;
        image.height = 0;
    }
}

// Halve each axis independently until the final bilinear sample covers at
// most two source pixels. A single large reduction loses fine scan strokes.
function downsample(original: TImage, matrix: DOMMatrix, logicalWidth: number, logicalHeight: number) {
    const inverse = matrix.inverse();
    let x = Math.hypot(inverse.a, inverse.b) * (original.width / logicalWidth);
    let y = Math.hypot(inverse.c, inverse.d) * (original.height / logicalHeight);
    let image = original;
    while ((x > 2 && image.width > 1) || (y > 2 && image.height > 1)) {
        const w = x > 2 ? Math.ceil(image.width / 2) : image.width;
        const h = y > 2 ? Math.ceil(image.height / 2) : image.height;
        const reduced = scratch(w, h);
        reduced.drawImage(image, 0, 0, w, h);
        x *= w / image.width;
        y *= h / image.height;
        if (image !== original) {
            release(image);
        }
        image = reduced.canvas;
    }
    return image;
}

// Smooth only when downscaling in device pixels (minimum singular value < 1),
// so thin strokes are not dropped. Upscaling without PDF /Interpolate stays
// nearest-neighbor, matching ISO 32000-1 §8.9.5.3 and the tile renderer.
const DOWNSCALE_SMOOTH_THRESHOLD_SQ = (1 - 1e-4) ** 2;

function shouldSmooth(matrix: DOMMatrix, logicalWidth: number, logicalHeight: number, bitmapWidth: number, bitmapHeight: number) {
    const sx = logicalWidth / bitmapWidth;
    const sy = logicalHeight / bitmapHeight;
    const a = matrix.a * sx;
    const b = matrix.b * sx;
    const c = matrix.c * sy;
    const d = matrix.d * sy;
    // Derive the squared minimum singular value via det(M)^2 / maxScaleSq
    // to avoid catastrophic cancellation when axis scales differ sharply.
    const x = a * a + b * b;
    const y = c * c + d * d;
    const maxScaleSq = (x + y + Math.hypot(x - y, 2 * (a * c + b * d))) / 2;
    if (maxScaleSq === 0) {
        return true;
    }
    const det = a * d - b * c;
    const minScaleSq = (det * det) / maxScaleSq;
    return minScaleSq < DOWNSCALE_SMOOTH_THRESHOLD_SQ;
}

// Round shared edges in device pixels for axis-aligned tiles, including
// quarter turns and reflections. Keep arbitrary rotations in image space.
function draw(ctx: TCanvas2DContext, image: TImage, width: number, height: number, matrix: DOMMatrix) {
    const { a, b, c, d, e, f } = matrix;
    if ((b === 0 && c === 0) || (a === 0 && d === 0)) {
        const left = Math.round(e - height * c);
        const top = Math.round(f - height * d);
        const x = Math.abs(Math.round(e + width * a) - left) || 1;
        const y = Math.abs(Math.round(f + width * b) - top) || 1;
        ctx.setTransform(Math.sign(a), Math.sign(b), Math.sign(c), Math.sign(d), left, top);
        ctx.drawImage(image, 0, 0, a === 0 ? y : x, a === 0 ? x : y);
    } else {
        ctx.drawImage(image, 0, -height, width, height);
    }
}

export function paintPdfPageImage(ctx: TCanvas2DContext, item: TPdfPageImageCommand, bitmap: ImageBitmap) {
    const { width, height } = item;
    let reduced: TImage | undefined;
    let tinted: OffscreenCanvas | undefined;
    ctx.save();
    try {
        ctx.transform(...item.matrix);
        ctx.scale(1 / width, -1 / height);
        const matrix = ctx.getTransform();
        reduced = downsample(bitmap, matrix, width, height);
        let source = reduced;
        // Tint a stencil mask after reduction: a 300 dpi page mask then
        // costs a canvas near the device size instead of a full-size copy.
        // Worker-decoded stencil bitmaps already carry matching white or black
        // RGB channels (and fallback native stencil pixels are opaque white),
        // so matching opaque white/black stencils draw directly without
        // allocating a scratch tint canvas.
        const stencilRgb = item.mask ? getStencilBitmapRgb(bitmap) : undefined;
        const needsStencilTint =
            item.mask === true &&
            !(
                (stencilRgb !== 'black' && isOpaqueWhiteFillStyle(ctx.fillStyle)) ||
                (stencilRgb === 'black' && isOpaqueBlackFillStyle(ctx.fillStyle))
            );
        if (needsStencilTint) {
            const stencil = scratch(reduced.width, reduced.height);
            tinted = stencil.canvas;
            stencil.drawImage(reduced, 0, 0);
            stencil.globalCompositeOperation = 'source-in';
            stencil.fillStyle = ctx.fillStyle;
            stencil.fillRect(0, 0, reduced.width, reduced.height);
            source = tinted;
        }
        ctx.imageSmoothingEnabled = item.interpolate === true || shouldSmooth(matrix, width, height, bitmap.width, bitmap.height);
        draw(ctx, source, width, height, matrix);
    } finally {
        ctx.restore();
        if (tinted) {
            release(tinted);
        }
        if (reduced && reduced !== bitmap) {
            release(reduced);
        }
    }
}
