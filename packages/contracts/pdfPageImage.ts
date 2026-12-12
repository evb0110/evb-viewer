import * as v from 'valibot';

export const PDF_PAGE_IMAGE_MAX_PIXELS = 16_777_216;
const dimension = v.pipe(v.number(), v.integer(), v.minValue(1), v.maxValue(32_768));
export const PDF_PAGE_IMAGE_FIELDS = {
    resource: v.pipe(v.string(), v.minLength(1), v.maxLength(4096)),
    width: dimension,
    height: dimension,
};
export const PDF_PAGE_IMAGE_REQUEST_SCHEMA = v.pipe(
    v.strictObject({
        pageNumber: v.pipe(v.number(), v.integer(), v.minValue(1), v.maxValue(0xffff_ffff)),
        ...PDF_PAGE_IMAGE_FIELDS,
    }),
    v.check(({width, height}) => width * height <= PDF_PAGE_IMAGE_MAX_PIXELS),
);
export type TPdfPageImageRequest = v.InferOutput<typeof PDF_PAGE_IMAGE_REQUEST_SCHEMA>;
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
    v.strictObject({status: v.literal('unsupported'), reason: v.string()}),
]);
export type TPdfPageImageReport = v.InferOutput<typeof PDF_PAGE_IMAGE_REPORT_SCHEMA>;

export const PDF_PAGE_IMAGE_RESULT_SCHEMA = v.strictObject({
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
