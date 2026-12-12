import * as v from 'valibot';

export const PDF_RASTER_PROTOCOL_VERSION = 2;
export const PDF_RASTER_PORT_CHANNEL = 'evb-pdf-raster:port';
export const PDF_RASTER_READY_MESSAGE_TYPE = 'evb-pdf-raster:ready';

export const PDF_RASTER_MAX_RANGE_READ_BYTES = 1024 * 1024;
export const PDF_RASTER_MAX_OUTSTANDING_RANGE_REQUESTS = 1;
export const PDF_RASTER_PILOT_TILE_CAP_PX = 1024;
export const PDF_RASTER_MIN_TILE_CAP_PX = 64;
export const PDF_RASTER_MAX_TILE_PACKED_BYTES = PDF_RASTER_PILOT_TILE_CAP_PX * PDF_RASTER_PILOT_TILE_CAP_PX * 3;
export const PDF_RASTER_DEFAULT_MAX_DIMENSION_PX = 40_000;
export const PDF_RASTER_DEFAULT_MAX_PIXELS = 45_000_000;
export const PDF_RASTER_DEFAULT_MAX_AGGREGATE_READ_BYTES = 256 * 1024 * 1024;
export const PDF_RASTER_DEFAULT_MAX_UNIQUE_RANGE_BYTES = 128 * 1024 * 1024;
export const PDF_RASTER_DEFAULT_MAX_SINGLE_RANGE_SPAN_BYTES = 32 * 1024 * 1024;

export interface IPdfRasterLimitPreset {
    readonly maxPixels: number;
    readonly maxDimensionPx: number;
    readonly maxJobTotalPixels?: number;
}

export const PDF_RASTER_LIMIT_PRESETS = {
    default: {
        maxPixels: PDF_RASTER_DEFAULT_MAX_PIXELS,
        maxDimensionPx: PDF_RASTER_DEFAULT_MAX_DIMENSION_PX,
    },
    ocr: {
        maxPixels: PDF_RASTER_DEFAULT_MAX_PIXELS,
        maxDimensionPx: PDF_RASTER_DEFAULT_MAX_DIMENSION_PX,
    },
    optimize: {
        maxPixels: 80_000_000,
        maxDimensionPx: 40_000,
    },
    printRasterFallback: {
        maxPixels: 64_000_000,
        maxDimensionPx: 65_535,
        maxJobTotalPixels: 64_000_000,
    },
    imageExport: {
        maxPixels: 67_076_100,
        maxDimensionPx: 8_190,
    },
    scanCleanupBasePreview: {
        maxPixels: 4_000_000,
        maxDimensionPx: 40_000,
    },
    scanCleanupConversionTonal: {
        maxPixels: 80_000_000,
        maxDimensionPx: 40_000,
    },
    scanCleanupConversionBw: {
        maxPixels: 160_000_000,
        maxDimensionPx: 40_000,
    },
} as const satisfies Record<string, IPdfRasterLimitPreset>;

export type TPdfRasterLimitPresetName = keyof typeof PDF_RASTER_LIMIT_PRESETS;

export const PDF_RASTER_INTENTS = ['display', 'print'] as const;
export type TPdfRasterIntent = (typeof PDF_RASTER_INTENTS)[number];

export const PDF_RASTER_LAYER_POLICIES = ['intent-usage', 'pdf-default'] as const;
export type TPdfRasterLayerPolicy = (typeof PDF_RASTER_LAYER_POLICIES)[number];

export const PDF_RASTER_ANNOTATION_MODES = ['disable', 'enable', 'enable-forms', 'enable-storage'] as const;
export type TPdfRasterAnnotationMode = (typeof PDF_RASTER_ANNOTATION_MODES)[number];

export const PDF_RASTER_CHANNELS = [1, 3] as const;
export type TPdfRasterChannels = (typeof PDF_RASTER_CHANNELS)[number];

export const PDF_RASTER_ROTATIONS = [0, 90, 180, 270] as const;
export type TPdfRasterQuarterRotation = (typeof PDF_RASTER_ROTATIONS)[number];

export const PDF_RASTER_FAILURE_STAGES = [
    'handshake',
    'open',
    'probe',
    'range',
    'render',
    'sink',
    'download',
    'verify',
    'release',
    'close',
] as const;
export type TPdfRasterFailureStage = (typeof PDF_RASTER_FAILURE_STAGES)[number];

export const PDF_RASTER_FAILURE_CODES = [
    'INVALID_MESSAGE',
    'INVALID_STATE',
    'STALE_JOB',
    'DUPLICATE_SEQ',
    'RANGE_OUT_OF_BOUNDS',
    'RANGE_LIMIT_EXCEEDED',
    'RANGE_CONCURRENCY_VIOLATION',
    'SHORT_READ',
    'SOURCE_REPLACED',
    'DOCUMENT_OPEN_FAILED',
    'PAGE_OUT_OF_RANGE',
    'DIMENSION_MISMATCH',
    'RASTER_TOO_LARGE',
    'LAYER_POLICY_UNAVAILABLE',
    'COMPLEXITY_BUDGET_EXCEEDED',
    'STAGING_DISK_BUDGET',
    'RENDER_FAILED',
    'SINK_FAILED',
    'SHORT_WRITE',
    'DOWNLOAD_FAILED',
    'VERIFICATION_FAILED',
    'DEADLINE_EXCEEDED',
    'CANCELED',
    'RENDERER_CRASHED',
    'EXCLUSIVE_RENDERER_UNPROVEN',
    'TERMINATION_UNPROVEN',
    'SCRATCH_BUDGET_EXCEEDED',
] as const;
export type TPdfRasterFailureCode = (typeof PDF_RASTER_FAILURE_CODES)[number];

const nonEmptyIdSchema = v.pipe(v.string(), v.minLength(1), v.maxLength(128));
const nonNegativeSafeIntSchema = v.pipe(v.number(), v.safeInteger(), v.minValue(0));
const positiveSafeIntSchema = v.pipe(v.number(), v.safeInteger(), v.minValue(1));
const positiveFiniteNumberSchema = v.pipe(v.number(), v.finite(), v.gtValue(0));
const finiteNumberSchema = v.pipe(v.number(), v.finite());

export const pdfRasterBoxSchema = v.strictObject({
    xPoints: finiteNumberSchema,
    yPoints: finiteNumberSchema,
    widthPoints: positiveFiniteNumberSchema,
    heightPoints: positiveFiniteNumberSchema,
});
export type IPdfRasterBox = v.InferOutput<typeof pdfRasterBoxSchema>;

export const pdfRasterRegionSchema = v.strictObject({
    x: nonNegativeSafeIntSchema,
    y: nonNegativeSafeIntSchema,
    width: positiveSafeIntSchema,
    height: positiveSafeIntSchema,
});
export type IPdfRasterRegion = v.InferOutput<typeof pdfRasterRegionSchema>;

export const pdfRasterOpenLimitsSchema = v.strictObject({
    maxRangeReadBytes: v.pipe(positiveSafeIntSchema, v.maxValue(PDF_RASTER_MAX_RANGE_READ_BYTES)),
    maxOutstandingRangeRequests: v.literal(PDF_RASTER_MAX_OUTSTANDING_RANGE_REQUESTS),
    maxAggregateReadBytes: positiveSafeIntSchema,
    maxUniqueRangeBytes: positiveSafeIntSchema,
    maxSingleRangeSpanBytes: positiveSafeIntSchema,
    maxTilePx: v.pipe(positiveSafeIntSchema, v.minValue(PDF_RASTER_MIN_TILE_CAP_PX), v.maxValue(PDF_RASTER_PILOT_TILE_CAP_PX)),
    maxDimensionPx: positiveSafeIntSchema,
    maxPixels: positiveSafeIntSchema,
});
export type IPdfRasterOpenLimits = v.InferOutput<typeof pdfRasterOpenLimitsSchema>;

const boundedRangeBytesSchema = v.pipe(
    v.custom<Uint8Array>((value) => value instanceof Uint8Array),
    v.check((value) => value.byteLength >= 1 && value.byteLength <= PDF_RASTER_MAX_RANGE_READ_BYTES, 'Range bytes exceed 1 MiB cap'),
);

const boundedTileBytesSchema = v.pipe(
    v.custom<Uint8Array>((value) => value instanceof Uint8Array),
    v.check(
        (value) => value.byteLength >= 1 && value.byteLength <= PDF_RASTER_MAX_TILE_PACKED_BYTES,
        'Tile packed payload exceeds bounded 1024x1024x3 cap',
    ),
);

export const pdfRasterMainToRendererMessageSchema = v.variant('type', [
    v.strictObject({
        type: v.literal('open'),
        v: v.literal(PDF_RASTER_PROTOCOL_VERSION),
        job: nonEmptyIdSchema,
        revision: nonEmptyIdSchema,
        length: positiveSafeIntSchema,
        engineIdentity: nonEmptyIdSchema,
        limits: pdfRasterOpenLimitsSchema,
    }),
    v.strictObject({
        type: v.literal('range'),
        job: nonEmptyIdSchema,
        requestId: positiveSafeIntSchema,
        offset: nonNegativeSafeIntSchema,
        bytes: boundedRangeBytesSchema,
    }),
    v.strictObject({
        type: v.literal('rangeError'),
        job: nonEmptyIdSchema,
        requestId: positiveSafeIntSchema,
        code: v.picklist(PDF_RASTER_FAILURE_CODES),
        reason: v.string(),
    }),
    v.strictObject({
        type: v.literal('probePage'),
        job: nonEmptyIdSchema,
        seq: positiveSafeIntSchema,
        page: positiveSafeIntSchema,
        deadline: positiveSafeIntSchema,
    }),
    v.strictObject({
        type: v.literal('render'),
        job: nonEmptyIdSchema,
        seq: positiveSafeIntSchema,
        page: positiveSafeIntSchema,
        box: pdfRasterBoxSchema,
        rotation: v.picklist(PDF_RASTER_ROTATIONS),
        userUnit: positiveFiniteNumberSchema,
        dpi: positiveFiniteNumberSchema,
        region: v.optional(pdfRasterRegionSchema),
        width: positiveSafeIntSchema,
        height: positiveSafeIntSchema,
        intent: v.picklist(PDF_RASTER_INTENTS),
        layerPolicy: v.optional(v.picklist(PDF_RASTER_LAYER_POLICIES)),
        annotations: v.picklist(PDF_RASTER_ANNOTATION_MODES),
        channels: v.picklist(PDF_RASTER_CHANNELS),
        deadline: positiveSafeIntSchema,
    }),
    v.strictObject({
        type: v.literal('tileAck'),
        job: nonEmptyIdSchema,
        seq: positiveSafeIntSchema,
        tileIndex: nonNegativeSafeIntSchema,
    }),
    v.strictObject({
        type: v.literal('cancel'),
        job: nonEmptyIdSchema,
        reason: v.optional(v.string()),
    }),
    v.strictObject({
        type: v.literal('close'),
        job: nonEmptyIdSchema,
    }),
]);
export type TPdfRasterMainToRendererMessage = v.InferOutput<typeof pdfRasterMainToRendererMessageSchema>;

export const pdfRasterRendererToMainMessageSchema = v.variant('type', [
    v.strictObject({
        type: v.literal('ready'),
        job: nonEmptyIdSchema,
        nonce: nonEmptyIdSchema,
        engineIdentity: nonEmptyIdSchema,
    }),
    v.strictObject({
        type: v.literal('opened'),
        job: nonEmptyIdSchema,
        numPages: positiveSafeIntSchema,
    }),
    v.strictObject({
        type: v.literal('pageProbed'),
        job: nonEmptyIdSchema,
        seq: positiveSafeIntSchema,
        page: positiveSafeIntSchema,
        view: v.tuple([finiteNumberSchema, finiteNumberSchema, finiteNumberSchema, finiteNumberSchema]),
        userUnit: positiveFiniteNumberSchema,
        rotate: v.picklist(PDF_RASTER_ROTATIONS),
    }),
    v.strictObject({
        type: v.literal('read'),
        job: nonEmptyIdSchema,
        revision: nonEmptyIdSchema,
        requestId: positiveSafeIntSchema,
        offset: nonNegativeSafeIntSchema,
        length: v.pipe(positiveSafeIntSchema, v.maxValue(PDF_RASTER_MAX_RANGE_READ_BYTES)),
    }),
    v.strictObject({
        type: v.literal('tile'),
        job: nonEmptyIdSchema,
        seq: positiveSafeIntSchema,
        tileIndex: nonNegativeSafeIntSchema,
        left: nonNegativeSafeIntSchema,
        top: nonNegativeSafeIntSchema,
        tileWidth: v.pipe(positiveSafeIntSchema, v.maxValue(PDF_RASTER_PILOT_TILE_CAP_PX)),
        tileHeight: v.pipe(positiveSafeIntSchema, v.maxValue(PDF_RASTER_PILOT_TILE_CAP_PX)),
        bytes: boundedTileBytesSchema,
    }),
    v.strictObject({
        type: v.literal('pageComplete'),
        job: nonEmptyIdSchema,
        seq: positiveSafeIntSchema,
        bytes: positiveSafeIntSchema,
    }),
    v.strictObject({
        type: v.literal('failed'),
        job: nonEmptyIdSchema,
        seq: v.optional(positiveSafeIntSchema),
        stage: v.picklist(PDF_RASTER_FAILURE_STAGES),
        code: v.picklist(PDF_RASTER_FAILURE_CODES),
        reason: v.string(),
    }),
    v.strictObject({
        type: v.literal('closed'),
        job: nonEmptyIdSchema,
    }),
]);
export type TPdfRasterRendererToMainMessage = v.InferOutput<typeof pdfRasterRendererToMainMessageSchema>;

const rgbaArrayBufferSchema = v.pipe(
    v.custom<ArrayBuffer>((value) => value instanceof ArrayBuffer),
    v.check(
        (value) => value.byteLength >= 4 && value.byteLength <= PDF_RASTER_PILOT_TILE_CAP_PX * PDF_RASTER_PILOT_TILE_CAP_PX * 4,
        'Tile RGBA buffer exceeds pilot 1024x1024 cap',
    ),
);

const packedTileArrayBufferSchema = v.pipe(
    v.custom<ArrayBuffer>((value) => value instanceof ArrayBuffer),
    v.check(
        (value) => value.byteLength >= 1 && value.byteLength <= PDF_RASTER_MAX_TILE_PACKED_BYTES,
        'Tile packed buffer exceeds bounded 1024x1024x3 cap',
    ),
);

export const pdfRasterRendererToSinkMessageSchema = v.variant('type', [
    v.strictObject({
        type: v.literal('begin'),
        job: nonEmptyIdSchema,
        seq: positiveSafeIntSchema,
        width: positiveSafeIntSchema,
        height: positiveSafeIntSchema,
        channels: v.picklist(PDF_RASTER_CHANNELS),
        tileCapPx: v.pipe(positiveSafeIntSchema, v.minValue(PDF_RASTER_MIN_TILE_CAP_PX), v.maxValue(PDF_RASTER_PILOT_TILE_CAP_PX)),
    }),
    v.strictObject({
        type: v.literal('tile'),
        job: nonEmptyIdSchema,
        seq: positiveSafeIntSchema,
        tileIndex: nonNegativeSafeIntSchema,
        left: nonNegativeSafeIntSchema,
        top: nonNegativeSafeIntSchema,
        tileWidth: v.pipe(positiveSafeIntSchema, v.maxValue(PDF_RASTER_PILOT_TILE_CAP_PX)),
        tileHeight: v.pipe(positiveSafeIntSchema, v.maxValue(PDF_RASTER_PILOT_TILE_CAP_PX)),
        rgbaBuffer: rgbaArrayBufferSchema,
        returnBuffer: v.optional(packedTileArrayBufferSchema),
    }),
    v.strictObject({
        type: v.literal('finish'),
        job: nonEmptyIdSchema,
        seq: positiveSafeIntSchema,
    }),
    v.strictObject({
        type: v.literal('release'),
        job: nonEmptyIdSchema,
        seq: positiveSafeIntSchema,
    }),
    v.strictObject({
        type: v.literal('abort'),
        job: nonEmptyIdSchema,
        seq: v.optional(positiveSafeIntSchema),
    }),
]);
export type TPdfRasterRendererToSinkMessage = v.InferOutput<typeof pdfRasterRendererToSinkMessageSchema>;

export const pdfRasterSinkToRendererMessageSchema = v.variant('type', [
    v.strictObject({
        type: v.literal('ready'),
        job: nonEmptyIdSchema,
        seq: positiveSafeIntSchema,
        headerBytes: positiveSafeIntSchema,
        expectedTotalBytes: positiveSafeIntSchema,
    }),
    v.strictObject({
        type: v.literal('packedTile'),
        job: nonEmptyIdSchema,
        seq: positiveSafeIntSchema,
        tileIndex: nonNegativeSafeIntSchema,
        left: nonNegativeSafeIntSchema,
        top: nonNegativeSafeIntSchema,
        tileWidth: v.pipe(positiveSafeIntSchema, v.maxValue(PDF_RASTER_PILOT_TILE_CAP_PX)),
        tileHeight: v.pipe(positiveSafeIntSchema, v.maxValue(PDF_RASTER_PILOT_TILE_CAP_PX)),
        packedBuffer: packedTileArrayBufferSchema,
        packedByteLength: v.pipe(positiveSafeIntSchema, v.maxValue(PDF_RASTER_MAX_TILE_PACKED_BYTES)),
        bytesWritten: positiveSafeIntSchema,
    }),
    v.strictObject({
        type: v.literal('completed'),
        job: nonEmptyIdSchema,
        seq: positiveSafeIntSchema,
        bytes: positiveSafeIntSchema,
    }),
    v.strictObject({
        type: v.literal('released'),
        job: nonEmptyIdSchema,
        seq: positiveSafeIntSchema,
    }),
    v.strictObject({
        type: v.literal('aborted'),
        job: nonEmptyIdSchema,
        seq: v.optional(positiveSafeIntSchema),
    }),
    v.strictObject({
        type: v.literal('error'),
        job: nonEmptyIdSchema,
        seq: v.optional(positiveSafeIntSchema),
        stage: v.picklist(PDF_RASTER_FAILURE_STAGES),
        code: v.picklist(PDF_RASTER_FAILURE_CODES),
        reason: v.string(),
    }),
]);
export type TPdfRasterSinkToRendererMessage = v.InferOutput<typeof pdfRasterSinkToRendererMessageSchema>;

export const pdfRasterPortHandshakeSchema = v.strictObject({
    type: v.literal(PDF_RASTER_PORT_CHANNEL),
    job: nonEmptyIdSchema,
    nonce: nonEmptyIdSchema,
});
export type IPdfRasterPortHandshake = v.InferOutput<typeof pdfRasterPortHandshakeSchema>;

export function parsePdfRasterMainToRendererMessage(value: unknown): TPdfRasterMainToRendererMessage | null {
    const result = v.safeParse(pdfRasterMainToRendererMessageSchema, value, { abortEarly: true });
    return result.success ? result.output : null;
}

export function parsePdfRasterRendererToMainMessage(value: unknown): TPdfRasterRendererToMainMessage | null {
    const result = v.safeParse(pdfRasterRendererToMainMessageSchema, value, { abortEarly: true });
    return result.success ? result.output : null;
}

export function parsePdfRasterRendererToSinkMessage(value: unknown): TPdfRasterRendererToSinkMessage | null {
    const result = v.safeParse(pdfRasterRendererToSinkMessageSchema, value, { abortEarly: true });
    return result.success ? result.output : null;
}

export function parsePdfRasterSinkToRendererMessage(value: unknown): TPdfRasterSinkToRendererMessage | null {
    const result = v.safeParse(pdfRasterSinkToRendererMessageSchema, value, { abortEarly: true });
    return result.success ? result.output : null;
}

export function parsePdfRasterPortHandshake(value: unknown): IPdfRasterPortHandshake | null {
    const result = v.safeParse(pdfRasterPortHandshakeSchema, value, { abortEarly: true });
    return result.success ? result.output : null;
}
