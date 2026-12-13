import { assertNever } from './errors';
import type { IPdfPageViewport, IPdfPageViewportCloneOptions, IPdfPageViewportOptions, IPdfPageViewportRawDims, TPdfMatrix } from './types';

export type { IPdfPageViewport, IPdfPageViewportCloneOptions, IPdfPageViewportOptions, IPdfPageViewportRawDims };

type TNormalizedQuarterRotation = 0 | 90 | 180 | 270;

function normalizeZero(value: number): number {
    return value === 0 ? 0 : value;
}

function resolveQuarterRotation(rotation: number): TNormalizedQuarterRotation {
    if (!Number.isFinite(rotation)) {
        throw new RangeError(`PDF page viewport rotation must be finite (received ${String(rotation)})`);
    }
    const normalized = ((rotation % 360) + 360) % 360;
    if (normalized === 0 || normalized === 90 || normalized === 180 || normalized === 270) {
        return normalized;
    }
    throw new RangeError(`PDF page viewport rotation must be a multiple of 90 degrees (received ${String(rotation)})`);
}

function computeLinearMatrix(
    quarterRotation: TNormalizedQuarterRotation,
    totalScale: number,
    dontFlip: boolean,
): readonly [number, number, number, number] {
    const ySign = dontFlip ? 1 : -1;
    switch (quarterRotation) {
        case 0:
            return [totalScale, 0, 0, ySign * totalScale];
        case 90:
            return [0, totalScale, -ySign * totalScale, 0];
        case 180:
            return [-totalScale, 0, 0, -ySign * totalScale];
        case 270:
            return [0, -totalScale, ySign * totalScale, 0];
        default:
            return assertNever(quarterRotation);
    }
}

export function createPdfPageViewport(options: IPdfPageViewportOptions): IPdfPageViewport {
    if (options.viewBox.length < 4) {
        throw new RangeError(`PDF page viewport viewBox must have 4 coordinates (received ${String(options.viewBox.length)})`);
    }

    const x0 = options.viewBox[0]!;
    const y0 = options.viewBox[1]!;
    const x1 = options.viewBox[2]!;
    const y1 = options.viewBox[3]!;
    if (!Number.isFinite(x0) || !Number.isFinite(y0) || !Number.isFinite(x1) || !Number.isFinite(y1)) {
        throw new RangeError('PDF page viewport viewBox coordinates must be finite');
    }
    const viewBox: [number, number, number, number] = [x0, y0, x1, y1];

    const userUnit = options.userUnit ?? 1;
    const { scale, rotation } = options;
    if (!Number.isFinite(scale) || scale <= 0) {
        throw new RangeError(`PDF page viewport scale must be a positive finite number (received ${String(scale)})`);
    }
    if (!Number.isFinite(userUnit) || userUnit <= 0) {
        throw new RangeError(`PDF page viewport userUnit must be a positive finite number (received ${String(userUnit)})`);
    }
    const offsetX = options.offsetX ?? 0;
    const offsetY = options.offsetY ?? 0;
    const dontFlip = options.dontFlip ?? false;

    const quarterRotation = resolveQuarterRotation(rotation);
    const totalScale = scale * userUnit;
    const pageWidth = x1 - x0;
    const pageHeight = y1 - y0;
    const swapsAxes = quarterRotation === 90 || quarterRotation === 270;
    const width = normalizeZero((swapsAxes ? pageHeight : pageWidth) * totalScale);
    const height = normalizeZero((swapsAxes ? pageWidth : pageHeight) * totalScale);

    const [a, b, c, d] = computeLinearMatrix(quarterRotation, totalScale, dontFlip);
    const corner0X = a * x0 + c * y0;
    const corner0Y = b * x0 + d * y0;
    const corner1X = a * x1 + c * y1;
    const corner1Y = b * x1 + d * y1;
    const e = normalizeZero(offsetX - Math.min(corner0X, corner1X));
    const f = normalizeZero(offsetY - Math.min(corner0Y, corner1Y));

    const transform: TPdfMatrix = [normalizeZero(a), normalizeZero(b), normalizeZero(c), normalizeZero(d), e, f];
    const determinant = a * d - b * c;
    const rawDims: IPdfPageViewportRawDims = Object.freeze({
        pageWidth,
        pageHeight,
        pageX: x0,
        pageY: y0,
    });

    return {
        viewBox,
        userUnit,
        scale,
        rotation,
        offsetX,
        offsetY,
        dontFlip,
        width,
        height,
        rawDims,
        transform,
        convertToViewportPoint(x: number, y: number): [number, number] {
            return [normalizeZero(a * x + c * y + e), normalizeZero(b * x + d * y + f)];
        },
        convertToPdfPoint(x: number, y: number): [number, number] {
            const dx = x - e;
            const dy = y - f;
            return [normalizeZero((d * dx - c * dy) / determinant), normalizeZero((a * dy - b * dx) / determinant)];
        },
        clone(overrides: IPdfPageViewportCloneOptions = {}): IPdfPageViewport {
            return createPdfPageViewport({
                viewBox,
                userUnit,
                scale: overrides.scale ?? scale,
                rotation: overrides.rotation ?? rotation,
                offsetX: overrides.offsetX ?? offsetX,
                offsetY: overrides.offsetY ?? offsetY,
                dontFlip: overrides.dontFlip ?? false,
            });
        },
    };
}
