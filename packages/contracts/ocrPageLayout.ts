import * as v from 'valibot';

/**
 * Compact page-layout perception output produced by `evb-ml` (`PageLayoutNet`)
 * via `evb-scan-cleanup` (`OP_ANALYZE_OCR_LAYOUT`), independent of whether scan
 * cleanup preprocessing is enabled.
 *
 * `roleGridBase64` holds `9 * gridWidth * gridHeight` unsigned bytes (`0..=255`
 * mapping `[0, 1]`), laid out as channel-major `[channel][y * gridWidth + x]`
 * over the unletterboxed displayed page in channel order:
 * `0=body, 1=heading, 2=table, 3=figure, 4=note, 5=header_footer, 6=caption, 7=aside, 8=col_gutter`.
 */
export const OCR_PAGE_LAYOUT_GRID_CHANNELS = 9;
export const OCR_PAGE_LAYOUT_CHANNEL = {
    body: 0,
    heading: 1,
    table: 2,
    figure: 3,
    note: 4,
    headerFooter: 5,
    caption: 6,
    aside: 7,
    colGutter: 8,
} as const;

const unitCoord = v.pipe(v.number(), v.finite(), v.minValue(0), v.maxValue(1));

const normalizedBoxSchema = v.pipe(
    v.strictTuple([unitCoord, unitCoord, unitCoord, unitCoord]),
    v.check(([x1, y1, x2, y2]) => x1 < x2 && y1 < y2, 'A normalized box has positive extents'),
);

export const OCR_LAYOUT_REGION_BOX_SCHEMA = v.strictObject({
    bbox: normalizedBoxSchema,
    confidence: unitCoord,
});

export const OCR_COLUMN_GUTTER_SCHEMA = v.pipe(
    v.strictObject({
        x: unitCoord,
        yTop: unitCoord,
        yBottom: unitCoord,
        confidence: unitCoord,
    }),
    v.check((gutter) => gutter.yTop < gutter.yBottom, 'A column gutter has positive vertical extent'),
);

export const OCR_PAGE_LAYOUT_ANALYSIS_SCHEMA = v.strictObject({
    gridWidth: v.pipe(v.number(), v.safeInteger(), v.minValue(1), v.maxValue(256)),
    gridHeight: v.pipe(v.number(), v.safeInteger(), v.minValue(1), v.maxValue(256)),
    /** Base64-encoded `[9, gridHeight, gridWidth]` u8 probability grid (`0..=255`). */
    roleGridBase64: v.string(),
    columnGutters: v.array(OCR_COLUMN_GUTTER_SCHEMA),
    tableBoxes: v.array(OCR_LAYOUT_REGION_BOX_SCHEMA),
    figureBoxes: v.array(OCR_LAYOUT_REGION_BOX_SCHEMA),
});

export type IOcrLayoutRegionBox = v.InferOutput<typeof OCR_LAYOUT_REGION_BOX_SCHEMA>;
export type IOcrColumnGutter = v.InferOutput<typeof OCR_COLUMN_GUTTER_SCHEMA>;
export type IOcrPageLayoutAnalysis = v.InferOutput<typeof OCR_PAGE_LAYOUT_ANALYSIS_SCHEMA>;

export function decodeOcrPageLayoutAnalysis(value: unknown): IOcrPageLayoutAnalysis | null {
    let candidate = value;
    if (typeof candidate === 'string') {
        try {
            candidate = JSON.parse(candidate) as unknown;
        } catch {
            return null;
        }
    }
    const parsed = v.safeParse(OCR_PAGE_LAYOUT_ANALYSIS_SCHEMA, candidate, { abortEarly: true });
    return parsed.success ? parsed.output : null;
}

/** Decodes `roleGridBase64` into raw channel-major bytes, or null if malformed/wrong length. */
export function decodeOcrLayoutRoleGrid(analysis: IOcrPageLayoutAnalysis): Uint8Array | null {
    const expected = OCR_PAGE_LAYOUT_GRID_CHANNELS * analysis.gridWidth * analysis.gridHeight;
    try {
        const binary = atob(analysis.roleGridBase64);
        if (binary.length !== expected) {
            return null;
        }
        const bytes = new Uint8Array(expected);
        for (let index = 0; index < expected; index += 1) {
            bytes[index] = binary.charCodeAt(index);
        }
        return bytes;
    } catch {
        return null;
    }
}

export const OCR_TABLE_WORD_BOX_SCHEMA = v.strictObject({
    bbox: normalizedBoxSchema,
});

export const OCR_TABLE_DECODED_CELL_SCHEMA = v.strictObject({
    row: v.pipe(v.number(), v.safeInteger(), v.minValue(0)),
    col: v.pipe(v.number(), v.safeInteger(), v.minValue(0)),
    rowSpan: v.pipe(v.number(), v.safeInteger(), v.minValue(1)),
    colSpan: v.pipe(v.number(), v.safeInteger(), v.minValue(1)),
    bbox: normalizedBoxSchema,
});

export const OCR_TABLE_GRID_ANALYSIS_SCHEMA = v.strictObject({
    rows: v.pipe(v.number(), v.safeInteger(), v.minValue(0)),
    cols: v.pipe(v.number(), v.safeInteger(), v.minValue(0)),
    confidence: unitCoord,
    rowCuts: v.array(unitCoord),
    colCuts: v.array(unitCoord),
    cells: v.array(OCR_TABLE_DECODED_CELL_SCHEMA),
});

export type IOcrTableWordBox = v.InferOutput<typeof OCR_TABLE_WORD_BOX_SCHEMA>;
export type IOcrTableGridAnalysis = v.InferOutput<typeof OCR_TABLE_GRID_ANALYSIS_SCHEMA>;

export function decodeOcrTableGridAnalysis(value: unknown): IOcrTableGridAnalysis | null {
    let candidate = value;
    if (typeof candidate === 'string') {
        try {
            candidate = JSON.parse(candidate) as unknown;
        } catch {
            return null;
        }
    }
    const parsed = v.safeParse(OCR_TABLE_GRID_ANALYSIS_SCHEMA, candidate, { abortEarly: true });
    return parsed.success ? parsed.output : null;
}

/** Calibrated abstention gates matching `evb_ml::orientation` (0% false rotations on held-out upright books). */
export const OCR_ORIENTATION_CONFIDENCE_THRESHOLD = 0.95;
export const OCR_ORIENTATION_HAS_TEXT_THRESHOLD = 0.65;

export const OCR_ORIENTATION_DEGREES_SCHEMA = v.picklist([0, 90, 180, 270]);
export type TOcrOrientationDegrees = v.InferOutput<typeof OCR_ORIENTATION_DEGREES_SCHEMA>;

export const OCR_ORIENTATION_PREDICTION_SCHEMA = v.strictObject({
    detectedDegrees: OCR_ORIENTATION_DEGREES_SCHEMA,
    confidence: unitCoord,
    hasText: unitCoord,
    probabilities: v.strictTuple([unitCoord, unitCoord, unitCoord, unitCoord]),
});

export type IOcrOrientationPrediction = v.InferOutput<typeof OCR_ORIENTATION_PREDICTION_SCHEMA>;

export function decodeOcrOrientationPrediction(value: unknown): IOcrOrientationPrediction | null {
    let candidate = value;
    if (typeof candidate === 'string') {
        try {
            candidate = JSON.parse(candidate) as unknown;
        } catch {
            return null;
        }
    }
    const parsed = v.safeParse(OCR_ORIENTATION_PREDICTION_SCHEMA, candidate, { abortEarly: true });
    return parsed.success ? parsed.output : null;
}
