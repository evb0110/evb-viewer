import * as v from 'valibot';
import { PDF_RASTER_LAYER_POLICIES } from './pdfRasterJob';
import { PDF_VIEWER_REFERENCE_SCHEMA } from './pdfViewerData';

export const PDF_PAGE_IMAGE_MAX_PIXELS = 16_777_216;
const dimension = v.pipe(v.number(), v.integer(), v.minValue(1), v.maxValue(32_768));
export const PDF_PAGE_IMAGE_FIELDS = {
    resource: v.pipe(v.string(), v.minLength(1), v.maxLength(4096)),
    width: dimension,
    height: dimension,
};
const pageNumber = v.pipe(v.number(), v.integer(), v.minValue(1), v.maxValue(0xffff_ffff));
const scalar = v.pipe(v.number(), v.finite());
const annotationId = v.pipe(v.string(), v.minLength(1), v.maxLength(128));
const appearanceIndex = v.pipe(v.number(), v.integer(), v.minValue(0), v.maxValue(255));
const edits = v.strictObject({
    documents: v.pipe(
        v.array(v.pipe(v.string(), v.minLength(4), v.maxLength(Math.ceil((16 * 1024 * 1024) / 3) * 4))),
        v.maxLength(256),
        v.check((documents) => documents.reduce((total, document) => total + document.length, 0) <= 45 * 1024 * 1024),
    ),
    entries: v.pipe(
        v.array(
            v.union([
                v.strictObject({ action: v.picklist(['retain', 'delete']), id: annotationId }),
                v.strictObject({
                    action: v.picklist(['append', 'replace']),
                    id: annotationId,
                    appearanceDocument: appearanceIndex,
                    appearanceIndex,
                }),
            ]),
        ),
        v.maxLength(16_384),
    ),
});
const tile = v.strictObject({
    pageNumber,
    width: dimension,
    height: dimension,
    matrix: v.strictTuple([scalar, scalar, scalar, scalar, scalar, scalar]),
    opaque: v.boolean(),
    acceptPixelRuns: v.optional(v.literal(true)),
    intent: v.picklist(['display', 'print', 'none']),
    layerPolicy: v.optional(v.picklist(PDF_RASTER_LAYER_POLICIES)),
    layerIntent: v.optional(v.picklist(['display', 'print'])),
    box: v.optional(v.picklist(['view', 'media'])),
    hiddenAnnotationIds: v.optional(v.pipe(v.array(annotationId), v.maxLength(16_384))),
    annotationId: v.optional(annotationId),
    stamp: v.optional(PDF_VIEWER_REFERENCE_SCHEMA),
    edits: v.optional(edits),
});
export type TPdfPageTileRequest = v.InferOutput<typeof tile>;
const resourceImage = v.strictObject({
    pageNumber,
    ...PDF_PAGE_IMAGE_FIELDS,
    targetWidth: v.optional(dimension),
    targetHeight: v.optional(dimension),
});
export const PDF_VIEWER_SLICE_MAX_BYTES = 64 * 1024 * 1024;
export const PDF_PAGE_IMAGE_REQUEST_SCHEMA = v.pipe(
    v.union([resourceImage, tile]),
    v.check(({ width, height }) => width * height <= PDF_PAGE_IMAGE_MAX_PIXELS),
    v.check((request) => {
        if ('resource' in request) {
            const targetWidth = request.targetWidth ?? request.width;
            const targetHeight = request.targetHeight ?? request.height;
            return targetWidth * targetHeight <= PDF_PAGE_IMAGE_MAX_PIXELS;
        }
        if (request.stamp && (request.intent !== 'none' || request.annotationId || request.hiddenAnnotationIds?.length || request.edits)) {
            return false;
        }
        const [a, b, c, d] = request.matrix;
        const determinant = a * d - b * c;
        return Number.isFinite(determinant) && determinant !== 0;
    }),
);
export type TPdfPageImageRequest = v.InferOutput<typeof PDF_PAGE_IMAGE_REQUEST_SCHEMA>;

export function resolvePdfPageImageEffectiveDimensions(request: TPdfPageImageRequest): { width: number; height: number } {
    if (!('resource' in request)) {
        return { width: request.width, height: request.height };
    }
    return {
        width: request.targetWidth !== undefined ? Math.min(request.targetWidth, request.width) : request.width,
        height: request.targetHeight !== undefined ? Math.min(request.targetHeight, request.height) : request.height,
    };
}
export const PDF_PAGE_IMAGE_REPORT_SCHEMA = v.variant('status', [
    v.strictObject({
        status: v.literal('decoded'),
        format: v.literal('rgba8'),
        width: dimension,
        height: dimension,
        byteLength: v.pipe(v.number(), v.integer(), v.minValue(4), v.maxValue(PDF_PAGE_IMAGE_MAX_PIXELS * 4)),
        isMask: v.boolean(),
        hasAlpha: v.boolean(),
        interpolate: v.boolean(),
        compatibility: v.picklist(['exact', 'near']),
    }),
    v.strictObject({ status: v.literal('unsupported'), reason: v.string() }),
]);
export type TPdfPageImageReport = v.InferOutput<typeof PDF_PAGE_IMAGE_REPORT_SCHEMA>;

export const PDF_PAGE_IMAGE_RESULT_SCHEMA = v.strictObject({
    encoding: v.optional(v.literal('rgba-rle')),
    pixels: v.nullable(
        v.custom<Uint8Array>(
            (value) =>
                value instanceof Uint8Array &&
                value.byteLength > 0 &&
                value.byteLength <= PDF_PAGE_IMAGE_MAX_PIXELS * 4 &&
                value.byteLength % 4 === 0,
        ),
    ),
});
export type TPdfPageImageResult = v.InferOutput<typeof PDF_PAGE_IMAGE_RESULT_SCHEMA>;
