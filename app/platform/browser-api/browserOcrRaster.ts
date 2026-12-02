import type {IPdfOperatorList, IPdfPage} from '@app/types/pdfDocument';
import pdfjsRuntime, {AnnotationMode} from '@app/services/pdfjs/runtimeLib';
import {renderBrowserPdfRaster} from '@app/platform/browser-api/browserPdfRaster';
import {
    BROWSER_OCR_MAX_RASTER_PIXELS,
    BROWSER_OCR_MAX_RASTER_DIMENSION_PX,
    type TBrowserOcrEngineRequest,
} from '@contracts/browserOcrEngine';
import {normalizePdfUserUnit} from '@pdf-core/popplerPageGeometry';

// Poppler paints every annotation's appearance into an OCR raster.
export const BROWSER_OCR_ANNOTATION_MODE: number = AnnotationMode.ENABLE;

type TMatrix = [number, number, number, number, number, number];

interface IPageImage {
    width: number;
    height: number;
    dpi: number;
    mask: boolean;
}

/** Transfer painted tiles; workers perform readback and RGB packing. */
export interface IBrowserOcrRaster {
    image: TBrowserOcrEngineRequest['payload']['image'];
}

export class BrowserOcrRasterTooLargeError extends Error {
    public constructor(width: number, height: number, maxPixels = BROWSER_OCR_MAX_RASTER_PIXELS) {
        super(`The page renders to ${width} x ${height} pixels, above the limit of ${maxPixels} pixels`);
        this.name = 'BrowserOcrRasterTooLargeError';
    }
}

const IDENTITY_MATRIX: TMatrix = [1, 0, 0, 1, 0, 0];

function multiply(left: TMatrix, right: TMatrix): TMatrix {
    return [
        left[0] * right[0] + left[2] * right[1],
        left[1] * right[0] + left[3] * right[1],
        left[0] * right[2] + left[2] * right[3],
        left[1] * right[2] + left[3] * right[3],
        left[0] * right[4] + left[2] * right[5] + left[4],
        left[1] * right[4] + left[3] * right[5] + left[5],
    ];
}

function isTypedArray(value: unknown): value is ArrayLike<unknown> {
    return ArrayBuffer.isView(value) && !(value instanceof DataView);
}

function readMatrix(value: unknown): TMatrix | null {
    const entries = Array.isArray(value) ? value : isTypedArray(value) ? Array.from(value) : null;
    if (!entries || entries.length !== 6) {
        return null;
    }
    const matrix: number[] = [];
    for (const entry of entries) {
        if (typeof entry !== 'number' || !Number.isFinite(entry)) {
            return null;
        }
        matrix.push(entry);
    }
    return matrix as TMatrix;
}

function imageSize(value: unknown) {
    if (typeof value !== 'object' || value === null) {
        return null;
    }
    const {width, height} = value as {
        width?: unknown;
        height?: unknown;
    };
    return typeof width === 'number' && typeof height === 'number'
        ? {
              width,
              height,
          }
        : null;
}

/**
 * The images a page paints, with the physical resolution each is drawn at:
 * pixels per physical inch along the image's own axes, accounting for `/UserUnit`.
 */
function readPageImages(operatorList: IPdfOperatorList, userUnit = 1) {
    const {OPS} = pdfjsRuntime;
    const unit = normalizePdfUserUnit(userUnit);
    const images: IPageImage[] = [];
    const stack: Array<TMatrix | null> = [];
    const annotationStack: number[] = [];
    let ctm: TMatrix | null = IDENTITY_MATRIX;
    const record = (
        size: {
            width: number;
            height: number;
        } | null,
        mask: boolean,
    ) => {
        if (!ctm) {
            return;
        }
        const scaleX = Math.hypot(ctm[0], ctm[1]);
        const scaleY = Math.hypot(ctm[2], ctm[3]);
        if (!size || size.width <= 0 || size.height <= 0 || scaleX <= 0 || scaleY <= 0) {
            return;
        }
        const rawDpi = Math.max((size.width * 72) / (scaleX * unit), (size.height * 72) / (scaleY * unit));
        images.push({
            width: size.width,
            height: size.height,
            dpi: unit === 1 ? Math.round(rawDpi) : Math.max(1, Math.round(rawDpi)),
            mask,
        });
    };
    operatorList.fnArray.forEach((fn, index) => {
        const args = operatorList.argsArray[index] ?? [];
        switch (fn) {
            case OPS.save:
                stack.push(ctm);
                break;
            case OPS.restore:
                if (stack.length > (annotationStack.at(-1) ?? -1) + 1) {
                    ctm = stack.pop() ?? ctm;
                }
                break;
            case OPS.transform: {
                const matrix = readMatrix(args);
                if (ctm && matrix) {
                    ctm = multiply(ctm, matrix);
                }
                break;
            }
            case OPS.paintFormXObjectBegin: {
                stack.push(ctm);
                const matrix = readMatrix(args[0]);
                if (ctm && matrix) {
                    ctm = multiply(ctm, matrix);
                }
                break;
            }
            case OPS.paintFormXObjectEnd:
                if (stack.length > (annotationStack.at(-1) ?? -1) + 1) {
                    ctm = stack.pop() ?? ctm;
                }
                break;
            case OPS.beginAnnotation: {
                annotationStack.push(stack.length);
                stack.push(ctm);
                const placement = readMatrix(args[2]);
                const appearance = args[3] === undefined || args[3] === null ? IDENTITY_MATRIX : readMatrix(args[3]);
                ctm = placement && appearance ? multiply(placement, appearance) : null;
                break;
            }
            case OPS.endAnnotation: {
                const depth = annotationStack.pop();
                if (depth !== undefined) {
                    if (stack.length > depth + 1) {
                        stack.length = depth + 1;
                    }
                    ctm = stack.pop() ?? ctm;
                }
                break;
            }
            case OPS.paintImageXObject:
                record(
                    typeof args[1] === 'number' && typeof args[2] === 'number'
                        ? {
                              width: args[1],
                              height: args[2],
                          }
                        : null,
                    false,
                );
                break;
            case OPS.paintInlineImageXObject:
                record(imageSize(args[0]), false);
                break;
            case OPS.paintImageMaskXObject:
                record(imageSize(args[0]), true);
                break;
        }
    });
    return images;
}

/**
 * The resolution of a page's scan: its largest image, or the stencil mask
 * drawn over it when the mask covers it and is finer, the rule desktop
 * applies to `pdfimages` output. Undefined for a page without an image.
 */
export function readPageSourceDpi(operatorList: IPdfOperatorList, userUnit = 1) {
    const images = readPageImages(operatorList, userUnit);
    const area = (image: IPageImage) => image.width * image.height;
    const dominant = images.filter((image) => !image.mask).sort((left, right) => area(right) - area(left) || right.dpi - left.dpi)[0];
    if (!dominant) {
        return undefined;
    }
    const mask = images.filter((image) => image.mask).sort((left, right) => area(right) - area(left) || right.dpi - left.dpi)[0];
    return mask && area(mask) >= area(dominant) * 0.95 && mask.dpi > dominant.dpi ? mask.dpi : dominant.dpi;
}

export async function readBrowserOcrPageSourceDpi(page: IPdfPage, userUnit?: number) {
    return readPageSourceDpi(await page.getOperatorList({annotationMode: BROWSER_OCR_ANNOTATION_MODE}), userUnit);
}

/**
 * Renders the page view (crop box, rotation, and `/UserUnit`) at physical `dpi`
 * the way desktop's Poppler renders it for OCR: RGB on white, annotations included.
 * Large pages render in tiles and are assembled into one raster, since recognizing
 * tiles separately would change Tesseract's layout analysis.
 */
function getBrowserOcrViewport(page: IPdfPage, dpi: number) {
    return page.getViewport({scale: dpi / 72});
}

function getViewportRasterSize(viewport: {width: number; height: number}) {
    return {
        width: Math.max(1, Math.ceil(viewport.width)),
        height: Math.max(1, Math.ceil(viewport.height)),
    };
}

/** The pixel size of the raster OCR reads at `dpi`, which its word rectangles are measured in. */
export function getBrowserOcrRasterSize(page: IPdfPage, dpi: number) {
    return getViewportRasterSize(getBrowserOcrViewport(page, dpi));
}

export function renderBrowserOcrRaster(page: IPdfPage, dpi: number, signal: AbortSignal): Promise<IBrowserOcrRaster> {
    const viewport = getBrowserOcrViewport(page, dpi);
    return renderBrowserPdfRaster(page, viewport, signal, {
        region: {
            x: 0,
            y: 0,
            ...getViewportRasterSize(viewport),
        },
        annotationMode: BROWSER_OCR_ANNOTATION_MODE,
        maxPixels: BROWSER_OCR_MAX_RASTER_PIXELS,
        maxDimensionPx: BROWSER_OCR_MAX_RASTER_DIMENSION_PX,
        tooLarge: (width, height) => new BrowserOcrRasterTooLargeError(width, height),
    });
}
