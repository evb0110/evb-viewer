import * as v from 'valibot';

/**
 * What recognition read on one page raster, as the Rust OCR writer
 * (`native/pdf-page-ops/src/ocr_layer.rs`, `OcrStructuredPageLayer`) appends
 * it: the raster's size, how its pixels map back to the rendered page, and
 * its blocks, lines and words in recognition order, with boxes in raster
 * pixels, y down. Both sides validate it the same way, down to the bytes:
 * `native/protocol-fixtures/pdf-page-ops-ocr-structured-layer.json` and the
 * refused and accepted edits of it in `pdf-page-ops-ocr-structured-layer-cases.json`
 * are read by both test suites.
 */

/** A serialized page layer's ceiling, `MAX_OCR_PAGE_LAYER_BYTES` in the writer. */
export const OCR_STRUCTURED_PAGE_LAYER_MAX_BYTES = 16 * 1024 * 1024;
/** The writer's bound on any instruction number (`MAX_INSTRUCTION_MAGNITUDE`). */
const MAX_MAGNITUDE = 1e9;
/** The writer's bound on any list's items (`MAX_COLLECTION_ITEMS`). */
const MAX_COLLECTION_ITEMS = 100_000;
/**
 * What the writer refuses in a word: white space at either end as Rust's
 * `str::trim` sees it (Unicode `White_Space`, which JavaScript's `trim` widens
 * with U+FEFF), a control character, and a lone surrogate, which no UTF-8
 * string holds.
 */
const REFUSED_WORD_TEXT = /^\p{White_Space}|\p{White_Space}$|\p{Cc}|\p{Cs}/u;

const finiteSchema = v.pipe(v.number(), v.finite(), v.minValue(-MAX_MAGNITUDE), v.maxValue(MAX_MAGNITUDE));
const rasterSizeSchema = v.pipe(finiteSchema, v.minValue(1));
const boxSchema = v.pipe(
    v.strictTuple([finiteSchema, finiteSchema, finiteSchema, finiteSchema]),
    v.check(([left, top, right, bottom]) => left >= 0 && top >= 0 && left < right && top < bottom, 'A box has positive extents'),
);
/** Semantic role assigned to an OCR text block for layout-preserving exports. */
export const OCR_BLOCK_ROLES = ['body', 'heading', 'table', 'note', 'caption', 'header', 'footer', 'aside'] as const;
export type TOcrBlockRole = (typeof OCR_BLOCK_ROLES)[number];

export const OCR_HEADING_LEVELS = [1, 2, 3] as const;
export type TOcrHeadingLevel = (typeof OCR_HEADING_LEVELS)[number];

/** Bounds on structured table grids carried through the OCR layer and catalog. */
export const OCR_MAX_TABLE_ROWS = 256;
export const OCR_MAX_TABLE_COLS = 64;

const directionSchema = v.picklist(['ltr', 'rtl']);
export const OCR_BLOCK_ROLE_SCHEMA = v.picklist(OCR_BLOCK_ROLES);
export const OCR_HEADING_LEVEL_SCHEMA = v.picklist(OCR_HEADING_LEVELS);
export const OCR_TABLE_CELL_SCHEMA = v.pipe(
    v.strictObject({
        tableId: v.pipe(v.number(), v.safeInteger(), v.minValue(0), v.maxValue(MAX_COLLECTION_ITEMS)),
        row: v.pipe(v.number(), v.safeInteger(), v.minValue(0), v.maxValue(OCR_MAX_TABLE_ROWS - 1)),
        col: v.pipe(v.number(), v.safeInteger(), v.minValue(0), v.maxValue(OCR_MAX_TABLE_COLS - 1)),
        rowSpan: v.optional(v.pipe(v.number(), v.safeInteger(), v.minValue(1), v.maxValue(OCR_MAX_TABLE_ROWS))),
        colSpan: v.optional(v.pipe(v.number(), v.safeInteger(), v.minValue(1), v.maxValue(OCR_MAX_TABLE_COLS))),
    }),
    v.check(
        (cell) => cell.row + (cell.rowSpan ?? 1) <= OCR_MAX_TABLE_ROWS && cell.col + (cell.colSpan ?? 1) <= OCR_MAX_TABLE_COLS,
        'A table cell fits within the table grid bounds',
    ),
);
export type IOcrTableCellLocation = v.InferOutput<typeof OCR_TABLE_CELL_SCHEMA>;

const wordSchema = v.strictObject({
    /** The recognized text, never empty and without surrounding white space or control characters. */
    text: v.pipe(
        v.string(),
        v.minLength(1),
        v.check((text) => !REFUSED_WORD_TEXT.test(text), 'A word holds text without surrounding white space'),
    ),
    /** `[left, top, right, bottom]` of the word's ink. */
    bbox: boxSchema,
    direction: directionSchema,
    /** A space follows the word in the layer's text. */
    spaceAfter: v.boolean(),
});

const lineSchema = v.pipe(
    v.strictObject({
        bbox: boxSchema,
        direction: directionSchema,
        /** hOCR's baseline: `y = slope * x + intercept` from the line box's bottom left corner. */
        baseline: v.optional(v.strictObject({ slope: finiteSchema, intercept: finiteSchema })),
        /** hOCR's `textangle`: degrees the line is turned counterclockwise. */
        textAngle: v.optional(v.pipe(v.number(), v.finite(), v.minValue(-360), v.maxValue(360))),
        /** True when this line starts a new paragraph inside the same block (e.g. hOCR `ocr_par`). */
        paragraphBreak: v.optional(v.boolean()),
        words: v.pipe(v.array(wordSchema), v.minLength(1), v.maxLength(MAX_COLLECTION_ITEMS)),
    }),
    v.check((line) => line.baseline === undefined || line.textAngle === undefined, 'A line has a baseline or a text angle, not both'),
);

const blockSchema = v.pipe(
    v.strictObject({
        role: v.optional(OCR_BLOCK_ROLE_SCHEMA),
        headingLevel: v.optional(OCR_HEADING_LEVEL_SCHEMA),
        tableCell: v.optional(OCR_TABLE_CELL_SCHEMA),
        lines: v.pipe(v.array(lineSchema), v.minLength(1), v.maxLength(MAX_COLLECTION_ITEMS)),
    }),
    v.check((block) => block.headingLevel === undefined || block.role === 'heading', 'Only heading blocks may declare a heading level'),
    v.check((block) => block.tableCell === undefined || block.role === 'table', 'Only table blocks may declare a table cell'),
);

/**
 * `[a, b, c, d, e, f]`: `x' = a x + c y + e`, `y' = b x + d y + f`, mapping the
 * pixels recognition read back to the rendered raster's.
 */
const affineSchema = v.pipe(
    v.strictTuple([finiteSchema, finiteSchema, finiteSchema, finiteSchema, finiteSchema, finiteSchema]),
    v.check(([a, b, c, d]) => Math.abs(a * d - b * c) > 1e-12, 'A preprocessing inverse is invertible'),
);

export const OCR_STRUCTURED_PAGE_LAYER_SCHEMA = v.pipe(
    v.strictObject({
        rasterWidthPx: rasterSizeSchema,
        rasterHeightPx: rasterSizeSchema,
        /**
         * Dimensions of the rendered PDF page raster before any orientation turn
         * when they differ from `(rasterWidthPx, rasterHeightPx)` (e.g. a 90°/270°
         * quarter-turn for OCR). `preprocessInverse` maps recognition pixels into
         * `[0, renderedWidthPx] x [0, renderedHeightPx]`.
         */
        renderedWidthPx: v.optional(rasterSizeSchema),
        renderedHeightPx: v.optional(rasterSizeSchema),
        preprocessInverse: v.optional(affineSchema),
        blocks: v.pipe(v.array(blockSchema), v.maxLength(MAX_COLLECTION_ITEMS)),
    }),
    v.check(
        (layer) => (layer.renderedWidthPx === undefined) === (layer.renderedHeightPx === undefined),
        'Rendered raster dimensions must be declared together',
    ),
    v.check(
        (layer) => layer.renderedWidthPx === undefined || layer.preprocessInverse !== undefined,
        'Rendered raster dimensions require a preprocessing inverse',
    ),
    v.check(
        (layer) =>
            layer.blocks.every((block) =>
                block.lines.every((line) =>
                    [line.bbox, ...line.words.map((word) => word.bbox)].every(
                        ([, , right, bottom]) => right <= layer.rasterWidthPx && bottom <= layer.rasterHeightPx,
                    ),
                ),
            ),
        'Every box fits the recognition raster',
    ),
);

export type IOcrStructuredPageLayer = v.InferOutput<typeof OCR_STRUCTURED_PAGE_LAYER_SCHEMA>;
export type IOcrStructuredLine = IOcrStructuredPageLayer['blocks'][number]['lines'][number];
export type IOcrStructuredWord = IOcrStructuredLine['words'][number];
export type TOcrAffine = NonNullable<IOcrStructuredPageLayer['preprocessInverse']>;

/** An affine 3 x 3 matrix of raster pixels (last row `[0, 0, 1]`) as the layer's `[a, b, c, d, e, f]`. */
export function ocrAffineFromMatrix(matrix: readonly (readonly number[])[]): TOcrAffine {
    const [first, second] = matrix;
    return [first![0]!, second![0]!, first![1]!, second![1]!, first![2]!, second![2]!];
}

/**
 * The layer's bytes as the writer reads them, and as checkpoints store and hash them.
 * Refuses layers whose serialized UTF-8 representation exceeds `OCR_STRUCTURED_PAGE_LAYER_MAX_BYTES`.
 */
export function encodeOcrStructuredPageLayer(layer: IOcrStructuredPageLayer) {
    const bytes = new TextEncoder().encode(JSON.stringify(layer));
    if (bytes.byteLength === 0 || bytes.byteLength > OCR_STRUCTURED_PAGE_LAYER_MAX_BYTES) {
        throw new RangeError(
            `OCR structured page layer must be between 1 and ${OCR_STRUCTURED_PAGE_LAYER_MAX_BYTES} bytes (${bytes.byteLength} bytes)`,
        );
    }
    return bytes;
}

/**
 * The layer `bytes` hold, or null when they hold none the writer would take.
 * Like `serde_json`, the read refuses malformed UTF-8 and a byte order mark.
 */
export function decodeOcrStructuredPageLayer(bytes: Uint8Array): IOcrStructuredPageLayer | null {
    if (bytes.byteLength === 0 || bytes.byteLength > OCR_STRUCTURED_PAGE_LAYER_MAX_BYTES) {
        return null;
    }
    try {
        const text = new TextDecoder('utf-8', { fatal: true, ignoreBOM: true }).decode(bytes);
        const parsed = v.safeParse(OCR_STRUCTURED_PAGE_LAYER_SCHEMA, JSON.parse(text), { abortEarly: true });
        return parsed.success ? parsed.output : null;
    } catch {
        return null;
    }
}
