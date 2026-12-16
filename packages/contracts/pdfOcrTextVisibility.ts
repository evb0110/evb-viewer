import * as v from 'valibot';
import { OCR_BLOCK_ROLE_SCHEMA, OCR_HEADING_LEVEL_SCHEMA, OCR_TABLE_CELL_SCHEMA } from '@contracts/ocrStructuredPageLayer';

export const PDF_OCR_TEXT_VISIBILITY_FORMAT = 'evb-pdf-ocr-text-visibility';
export const PDF_OCR_TEXT_VISIBILITY_SCHEMA_VERSION = 5;
export const PDF_OCR_TEXT_VISIBILITY_REPORT_MAX_BYTES = 64 * 1024 * 1024;

const UNIT_COORD_SCHEMA = v.pipe(v.number(), v.finite(), v.minValue(0), v.maxValue(1));

/** Normalized displayed-page `[left, top, right, bottom]` box in `[0, 1]` (top-left origin). */
export type TPdfOcrNormalizedBox = [number, number, number, number];

/**
 * One line of an EVB OCR layer in the layer's text space, y up: its text
 * block, the origins of its first and last glyphs, its baseline, font size,
 * and optional semantic block/paragraph metadata encoded in marked content.
 */
const PDF_OCR_LAYER_LINE_SCHEMA = v.pipe(
    v.strictObject({
        block: v.pipe(v.number(), v.safeInteger(), v.minValue(0)),
        text: v.string(),
        left: v.pipe(v.number(), v.finite()),
        right: v.pipe(v.number(), v.finite()),
        baseline: v.pipe(v.number(), v.finite()),
        size: v.pipe(v.number(), v.finite()),
        role: v.optional(OCR_BLOCK_ROLE_SCHEMA),
        headingLevel: v.optional(OCR_HEADING_LEVEL_SCHEMA),
        paragraphBreak: v.optional(v.boolean()),
        tableCell: v.optional(OCR_TABLE_CELL_SCHEMA),
    }),
    v.check((line) => line.headingLevel === undefined || line.role === 'heading', 'Only heading lines may declare a heading level'),
    v.check((line) => line.tableCell === undefined || line.role === 'table', 'Only table lines may declare a table cell'),
);

export type IPdfOcrLayerLine = v.InferOutput<typeof PDF_OCR_LAYER_LINE_SCHEMA>;

/**
 * One page of `evb-pdf-page-ops ocr-text-visibility` stdout: the existing text
 * the OCR writer would find on the page, read with the scan it replaces text
 * through. `hiddenText` is hidden text needing replacement, including legacy
 * EVB line-wide ActualText with unusable word geometry; `uncertain` names
 * text the inspection could not read or the writer keeps; `unsupported` names
 * why the writer refuses to replace the page; `imageCoverage` is the fraction
 * of the visible page covered by qualifying drawn raster images;
 * `bitonalImageCoverage` is the fraction covered by qualifying 1-bit monochrome
 * (`ImageMask` or `BitsPerComponent == 1`) scan images; `rotation` is the page's
 * clockwise display rotation (`0`, `90`, `180`, or `270`); and `evbOcrLines`
 * are the EVB layer's lines in recognition order when requested.
 */
const PDF_OCR_PAGE_TEXT_VISIBILITY_SCHEMA = v.strictObject({
    pageNumber: v.pipe(v.number(), v.safeInteger(), v.minValue(1)),
    evbOcrLayer: v.boolean(),
    paintedText: v.boolean(),
    hiddenText: v.boolean(),
    uncertain: v.nullable(v.string()),
    unsupported: v.nullable(v.string()),
    evbOcrLines: v.nullable(v.array(PDF_OCR_LAYER_LINE_SCHEMA)),
    imageCoverage: UNIT_COORD_SCHEMA,
    bitonalImageCoverage: UNIT_COORD_SCHEMA,
    rotation: v.picklist([0, 90, 180, 270]),
});

export const PDF_OCR_TEXT_VISIBILITY_REPORT_SCHEMA = v.strictObject({
    format: v.literal(PDF_OCR_TEXT_VISIBILITY_FORMAT),
    schemaVersion: v.literal(PDF_OCR_TEXT_VISIBILITY_SCHEMA_VERSION),
    pages: v.array(PDF_OCR_PAGE_TEXT_VISIBILITY_SCHEMA),
    stripIncrementBase64: v.optional(v.string()),
});

export type IPdfOcrPageTextVisibility = v.InferOutput<typeof PDF_OCR_PAGE_TEXT_VISIBILITY_SCHEMA>;

export const PDF_OCR_TEXT_VISIBILITY_WORKER_REQUEST_SCHEMA = v.object({
    source: v.instance(Blob),
    pages: v.pipe(v.array(v.pipe(v.number(), v.safeInteger(), v.minValue(1))), v.minLength(1)),
    withEvbOcrText: v.boolean(),
    evbOcrTextOnly: v.optional(v.boolean()),
    stripEvbOcrIncrement: v.optional(v.boolean()),
});

/** Encodes the optional wire tail for `OP_OCR_TEXT_VISIBILITY` requests. */
export function encodeOcrTextVisibilityTail(options: object): Uint8Array | undefined {
    const record = options as { withEvbOcrText?: boolean; evbOcrTextOnly?: boolean; stripEvbOcrIncrement?: boolean };
    const flag = record.stripEvbOcrIncrement
        ? 'strip-evb-ocr-increment'
        : record.evbOcrTextOnly
          ? 'evb-ocr-text-only'
          : record.withEvbOcrText
            ? 'with-evb-ocr-text'
            : null;
    return flag === null ? undefined : new TextEncoder().encode(flag);
}

export function decodePdfOcrTextVisibilityReport(value: unknown) {
    return v.parse(PDF_OCR_TEXT_VISIBILITY_REPORT_SCHEMA, value);
}
