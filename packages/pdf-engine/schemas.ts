import * as v from 'valibot';
import { PDF_ENGINE_ERROR_CODES, type IPdfEngineErrorEnvelope } from './errors';
import type { IPdfOutlineAction, IPdfOutlineItem, TPdfOutlineActionValue } from './types';

export const PDF_VIEWER_DATA_MAX_JSON_BYTES = 1024 * 1024;
export const PDF_PAGE_IMAGE_MAX_PIXELS = 16_777_216;
export const PDF_VIEWER_SLICE_MAX_BYTES = 64 * 1024 * 1024;

export const PDF_RASTER_LAYER_POLICIES = ['intent-usage', 'pdf-default'] as const satisfies readonly string[];
export type TPdfRasterLayerPolicy = (typeof PDF_RASTER_LAYER_POLICIES)[number];

const ALLOWED_EXTERNAL_PROTOCOLS = new Set(['http:', 'https:', 'mailto:']);
const SERIALIZABLE_ERROR_PREFIX = 'EVB_SERIALIZABLE_ERROR:';

function isAllowedExternalUrl(rawUrl: string): boolean {
    const normalized = rawUrl.trim();
    if (!normalized) {
        return false;
    }
    try {
        const parsed = new URL(normalized);
        return ALLOWED_EXTERNAL_PROTOCOLS.has(parsed.protocol);
    } catch {
        return false;
    }
}

const finite = v.pipe(v.number(), v.finite());
const nonNegativeFinite = v.pipe(finite, v.minValue(0));
const u32Int = v.pipe(v.number(), v.integer(), v.minValue(0), v.maxValue(0xffff_ffff));
const positiveU32Int = v.pipe(v.number(), v.integer(), v.minValue(1), v.maxValue(0xffff_ffff));
const pageNumber = positiveU32Int;
const pageIndex = v.pipe(v.number(), v.integer(), v.minValue(0), v.maxValue(0xffff_fffe));
const rgbByte = v.pipe(v.number(), v.integer(), v.minValue(0), v.maxValue(255));
const rgbColor = v.strictTuple([rgbByte, rgbByte, rgbByte]);
const quarterRotation = v.picklist([0, 90, 180, 270]);
const tileDimension = v.pipe(v.number(), v.integer(), v.minValue(1), v.maxValue(32_768));

export const PDF_ENGINE_ERROR_ENVELOPE_SCHEMA = v.object({
    code: v.picklist(PDF_ENGINE_ERROR_CODES),
    message: v.string(),
    details: v.optional(v.unknown()),
    retryable: v.optional(v.boolean()),
});

export interface IDecodePdfEngineErrorOptions {
    readonly allowBareJsonString?: boolean;
}

/**
 * Decodes and validates a native WASM error envelope from an unknown value or
 * JSON string (optionally prefixed with `EVB_SERIALIZABLE_ERROR:`).
 */
export function decodePdfEngineErrorEnvelope(value: unknown, options: IDecodePdfEngineErrorOptions = {}): IPdfEngineErrorEnvelope | null {
    let candidate: unknown = value;
    if (typeof value === 'string') {
        const markerIndex = value.indexOf(SERIALIZABLE_ERROR_PREFIX);
        if (markerIndex < 0 && options.allowBareJsonString !== true) {
            return null;
        }
        const encoded = markerIndex >= 0 ? value.slice(markerIndex + SERIALIZABLE_ERROR_PREFIX.length).trim() : value.trim();
        if (!encoded.startsWith('{')) {
            return null;
        }
        try {
            candidate = JSON.parse(encoded) as unknown;
        } catch {
            return null;
        }
    }
    const parsed = v.safeParse(PDF_ENGINE_ERROR_ENVELOPE_SCHEMA, candidate, { abortEarly: true });
    return parsed.success ? parsed.output : null;
}

export const PDF_VIEWER_REFERENCE_SCHEMA = v.strictObject({
    num: positiveU32Int,
    gen: v.pipe(v.number(), v.integer(), v.minValue(0), v.maxValue(65535)),
});

const explicitDestination = v.tupleWithRest(
    [
        v.union([PDF_VIEWER_REFERENCE_SCHEMA, pageIndex]),
        v.strictObject({ name: v.picklist(['XYZ', 'Fit', 'FitH', 'FitV', 'FitR', 'FitB', 'FitBH', 'FitBV']) }),
    ],
    v.nullable(finite),
);

const namedDestination = v.pipe(v.string(), v.minLength(1), v.maxLength(65535));

const textObjectSchema = v.strictObject({
    str: v.string(),
    dir: v.exactOptional(v.picklist(['ltr', 'rtl'])),
});

const borderStyleSchema = v.strictObject({
    width: nonNegativeFinite,
    rawWidth: v.exactOptional(nonNegativeFinite),
    style: v.exactOptional(v.picklist([1, 2, 3, 4, 5])),
    dashArray: v.exactOptional(v.array(nonNegativeFinite)),
    horizontalCornerRadius: v.exactOptional(nonNegativeFinite),
    verticalCornerRadius: v.exactOptional(nonNegativeFinite),
});

const ocgStateActionSchema = v.strictObject({
    state: v.pipe(v.array(v.string()), v.minLength(1)),
    preserveRB: v.exactOptional(v.boolean()),
});

const fileInfoSchema = v.strictObject({
    filename: v.string(),
});

const choiceOptionSchema = v.strictObject({
    exportValue: v.string(),
    displayValue: v.string(),
});

const defaultAppearanceSchema = v.strictObject({
    fontSize: v.exactOptional(nonNegativeFinite),
    fontName: v.exactOptional(v.string()),
    fontColor: v.exactOptional(rgbColor),
});

const safeExternalUrl = v.pipe(v.string(), v.maxLength(8192), v.check(isAllowedExternalUrl, 'url must use an allowed external protocol'));

const safeNamedAction = v.picklist(['NextPage', 'PrevPage', 'FirstPage', 'LastPage', 'GoBack', 'GoForward', 'GoToPage']);

const annotationTypeCode = v.picklist([1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16, 17, 20]);

const quadPointsSchema = v.pipe(
    v.array(finite),
    v.check((points) => points.length > 0 && points.length % 8 === 0, 'quadPoints must be a non-empty multiple of 8 numbers'),
);

/** Continuations are positions in a PDF page's original `/Annots` array. */
export const PDF_VIEWER_ANNOTATION_INDEX_SCHEMA = v.pipe(v.number(), v.integer(), v.minValue(0), v.maxValue(4095));

export const PDF_VIEWER_ANNOTATION_INTENT_SCHEMA = v.picklist(['display', 'print', 'any']);

export const PDF_VIEWER_ANNOTATION_SCHEMA = v.strictObject({
    id: v.pipe(v.string(), v.minLength(1)),
    annotationType: v.exactOptional(annotationTypeCode),
    subtype: v.pipe(v.string(), v.minLength(1)),
    hasAppearance: v.boolean(),
    hasOwnCanvas: v.boolean(),
    annotationFlags: u32Int,
    rect: v.exactOptional(v.strictTuple([finite, finite, finite, finite])),
    quadPoints: v.exactOptional(quadPointsSchema),
    rotation: v.exactOptional(quarterRotation),
    noRotate: v.exactOptional(v.boolean()),
    noHTML: v.exactOptional(v.boolean()),
    hidden: v.exactOptional(v.boolean()),
    oc: v.exactOptional(v.union([v.string(), v.boolean()])),
    color: v.exactOptional(rgbColor),
    backgroundColor: v.exactOptional(rgbColor),
    borderColor: v.exactOptional(rgbColor),
    borderStyle: v.exactOptional(borderStyleSchema),
    contentsObj: v.exactOptional(textObjectSchema),
    overlaidText: v.exactOptional(v.string()),
    overlaidTextClipped: v.exactOptional(v.boolean()),
    titleObj: v.exactOptional(textObjectSchema),
    name: v.exactOptional(v.string()),
    url: v.exactOptional(safeExternalUrl),
    blockedUrlLabel: v.exactOptional(v.pipe(v.string(), v.maxLength(8192), v.regex(/^(?:ftp:\/\/|tel:).+$/u))),
    newWindow: v.exactOptional(v.boolean()),
    dest: v.exactOptional(v.union([namedDestination, explicitDestination])),
    action: v.exactOptional(safeNamedAction),
    setOCGState: v.exactOptional(ocgStateActionSchema),
    file: v.exactOptional(fileInfoSchema),
    fieldType: v.exactOptional(v.picklist(['Btn', 'Tx', 'Ch', 'Sig'])),
    fieldName: v.exactOptional(v.string()),
    fieldValue: v.exactOptional(v.union([v.string(), v.array(v.string())])),
    defaultFieldValue: v.exactOptional(v.union([v.string(), v.array(v.string())])),
    alternativeText: v.exactOptional(v.string()),
    fieldFlags: v.exactOptional(u32Int),
    readOnly: v.exactOptional(v.boolean()),
    required: v.exactOptional(v.boolean()),
    multiLine: v.exactOptional(v.boolean()),
    password: v.exactOptional(v.boolean()),
    comb: v.exactOptional(v.boolean()),
    maxLen: v.exactOptional(positiveU32Int),
    textAlignment: v.exactOptional(v.picklist([0, 1, 2])),
    pushButton: v.exactOptional(v.boolean()),
    checkBox: v.exactOptional(v.boolean()),
    radioButton: v.exactOptional(v.boolean()),
    buttonValue: v.exactOptional(v.string()),
    exportValue: v.exactOptional(v.string()),
    combo: v.exactOptional(v.boolean()),
    multiSelect: v.exactOptional(v.boolean()),
    options: v.exactOptional(v.array(choiceOptionSchema)),
    defaultAppearanceData: v.exactOptional(defaultAppearanceSchema),
});

export const PDF_VIEWER_ANNOTATIONS_SCHEMA = v.strictObject({
    kind: v.literal('annotations'),
    annotations: v.array(PDF_VIEWER_ANNOTATION_SCHEMA),
    nextIndex: v.exactOptional(PDF_VIEWER_ANNOTATION_INDEX_SCHEMA),
});

export type TPdfViewerAnnotationIntent = v.InferOutput<typeof PDF_VIEWER_ANNOTATION_INTENT_SCHEMA>;
export type TPdfViewerAnnotation = v.InferOutput<typeof PDF_VIEWER_ANNOTATION_SCHEMA>;
export type TPdfViewerAnnotations = v.InferOutput<typeof PDF_VIEWER_ANNOTATIONS_SCHEMA>;

export const PDF_VIEWER_QUERY_SCHEMA = v.variant('kind', [
    v.strictObject({ kind: v.literal('document') }),
    v.strictObject({ kind: v.literal('page'), pageNumber }),
    v.strictObject({ kind: v.literal('labels') }),
    v.strictObject({ kind: v.literal('outline') }),
    v.strictObject({ kind: v.literal('metadata') }),
    v.strictObject({
        kind: v.literal('annotations'),
        pageNumber,
        intent: PDF_VIEWER_ANNOTATION_INTENT_SCHEMA,
        includeLinkText: v.exactOptional(v.boolean()),
        startIndex: v.exactOptional(PDF_VIEWER_ANNOTATION_INDEX_SCHEMA),
    }),
    v.strictObject({ kind: v.literal('structure'), pageNumber }),
    v.strictObject({ kind: v.literal('sourceDpi'), pageNumber }),
    v.strictObject({ kind: v.literal('stampSize'), pageNumber, ref: PDF_VIEWER_REFERENCE_SCHEMA }),
    v.strictObject({ kind: v.literal('destination'), name: v.pipe(v.string(), v.maxLength(65535)) }),
    v.strictObject({ kind: v.literal('pageIndex'), ref: PDF_VIEWER_REFERENCE_SCHEMA }),
    v.strictObject({
        kind: v.literal('text'),
        pageNumber,
        options: v.strictObject({
            includeMarkedContent: v.optional(v.boolean()),
            omitUnmappedText: v.optional(v.boolean()),
            disableNormalization: v.optional(v.boolean()),
            textBox: v.optional(v.picklist(['view', 'media'])),
            applyActualText: v.optional(v.boolean()),
            includeAnnotationText: v.optional(v.boolean()),
            includeCharMetrics: v.optional(v.boolean()),
        }),
    }),
]);

const textItemSchema = v.strictObject({
    str: v.string(),
    dir: v.picklist(['ltr', 'rtl', 'ttb']),
    transform: v.strictTuple([finite, finite, finite, finite, finite, finite]),
    width: finite,
    height: finite,
    fontName: v.exactOptional(v.string()),
    hasEOL: v.boolean(),
    actualText: v.exactOptional(v.boolean()),
    spaceWidth: v.exactOptional(finite),
});

const markedContentSchema = v.strictObject({
    type: v.picklist(['beginMarkedContent', 'beginMarkedContentProps', 'endMarkedContent']),
    tag: v.exactOptional(v.string()),
    id: v.exactOptional(v.string()),
});

const textStyleSchema = v.strictObject({
    fontFamily: v.string(),
    ascent: v.exactOptional(finite),
    descent: v.exactOptional(finite),
    vertical: v.exactOptional(v.boolean()),
    charWidths: v.exactOptional(v.record(v.string(), finite)),
});

export const PDF_VIEWER_TEXT_CONTENT_SCHEMA = v.strictObject({
    items: v.array(v.union([textItemSchema, markedContentSchema])),
    styles: v.record(v.string(), textStyleSchema),
    lang: v.nullable(v.string()),
    hasUnsupportedActualText: v.exactOptional(v.boolean()),
    hasUnmappedText: v.exactOptional(v.boolean()),
});

const structureLeafSchema = v.strictObject({
    type: v.picklist(['content', 'annotation', 'object']),
    id: v.string(),
});

const structureSpanSchema = v.exactOptional(v.pipe(v.number(), v.integer(), v.minValue(1), v.maxValue(10_000)));

const structureElementSchema = v.strictObject({
    role: v.string(),
    children: v.array(v.unknown()),
    alt: v.exactOptional(v.string()),
    lang: v.exactOptional(v.string()),
    structId: v.exactOptional(v.string()),
    summary: v.exactOptional(v.string()),
    short: v.exactOptional(v.string()),
    bbox: v.exactOptional(v.strictTuple([finite, finite, finite, finite])),
    headers: v.exactOptional(v.array(v.string())),
    rowSpan: structureSpanSchema,
    colSpan: structureSpanSchema,
    scope: v.exactOptional(v.picklist(['Row', 'Column', 'Both'])),
});

export type TPdfStructureTree = v.InferOutput<typeof structureElementSchema>;

const STRUCTURE_TREE_MAX_NODES = 32_768;
const STRUCTURE_TREE_MAX_DEPTH = 129;

// Validate each node once iteratively without recursive descent through untrusted payloads.
const structureTreeSchema = v.custom<TPdfStructureTree>((tree) => {
    const pending: Array<{ value: unknown; depth: number }> = [{ value: tree, depth: 0 }];
    let visited = 0;
    while (pending.length > 0) {
        const entry = pending.pop();
        if (entry === undefined) {
            break;
        }
        const { value, depth } = entry;
        visited += 1;
        if (visited > STRUCTURE_TREE_MAX_NODES || depth > STRUCTURE_TREE_MAX_DEPTH) {
            return false;
        }
        if (depth > 0 && v.is(structureLeafSchema, value)) {
            continue;
        }
        if (
            !v.is(structureElementSchema, value) ||
            (depth === 0 && value.role !== 'Root') ||
            value.children.length + pending.length + visited > STRUCTURE_TREE_MAX_NODES
        ) {
            return false;
        }
        for (const child of value.children) {
            pending.push({ value: child, depth: depth + 1 });
        }
    }
    return true;
});

const OUTLINE_MAX_ITEMS = 5_000;
const OUTLINE_MAX_DEPTH = 64;
const OUTLINE_ACTION_MAX_SIZE = 65_536;
const OUTLINE_ACTION_MAX_DEPTH = 64;

const OUTLINE_DESTINATION_COORDINATE_COUNTS = {
    XYZ: 3,
    Fit: 0,
    FitH: 1,
    FitV: 1,
    FitR: 4,
    FitB: 0,
    FitBH: 1,
    FitBV: 1,
} as const satisfies Readonly<Record<string, number>>;

const outlineOriginalDestinationSchema = v.pipe(
    v.strictObject({
        kind: v.picklist(['XYZ', 'Fit', 'FitH', 'FitV', 'FitR', 'FitB', 'FitBH', 'FitBV']),
        sourceTarget: v.union([u32Int, PDF_VIEWER_REFERENCE_SCHEMA]),
        coordinates: v.pipe(
            v.array(
                v.nullable(
                    v.pipe(
                        finite,
                        v.check((value) => Number.isFinite(Math.fround(value))),
                    ),
                ),
            ),
            v.maxLength(4),
        ),
    }),
    v.check(
        (value) => value.coordinates.length === OUTLINE_DESTINATION_COORDINATE_COUNTS[value.kind],
        'outline destination coordinate count must match its kind',
    ),
);

function isWithinOutlineActionCeilings(value: unknown): boolean {
    let size = 0;
    const pending: Array<[unknown, number]> = [[value, 0]];
    for (let entry = pending.pop(); entry !== undefined; entry = pending.pop()) {
        const [current, depth] = entry;
        size += 1 + (typeof current === 'string' ? current.length : 0);
        if (size > OUTLINE_ACTION_MAX_SIZE || depth > OUTLINE_ACTION_MAX_DEPTH) {
            return false;
        }
        if (Array.isArray(current)) {
            for (const item of current) {
                pending.push([item, depth + 1]);
            }
        } else if (typeof current === 'object' && current !== null) {
            for (const item of Object.values(current)) {
                pending.push([item, depth]);
            }
        }
    }
    return true;
}

const outlineActionBytesSchema = v.pipe(v.array(rgbByte), v.maxLength(16_383));
const outlineNameSchema = v.union([
    v.strictObject({ name: v.pipe(v.string(), v.maxBytes(16_383)) }),
    v.strictObject({ literal: outlineActionBytesSchema }),
    v.strictObject({ hex: outlineActionBytesSchema }),
]);
const outlineActionDictSchema: v.GenericSchema<unknown, IPdfOutlineAction> = v.lazy(() =>
    v.strictObject({ dict: v.array(v.strictTuple([v.string(), outlineActionValueSchema])) }),
);
const outlineActionValueSchema: v.GenericSchema<unknown, TPdfOutlineActionValue> = v.lazy(() =>
    v.union([
        v.null(),
        v.boolean(),
        v.pipe(v.number(), v.safeInteger()),
        v.strictObject({
            real: v.pipe(
                finite,
                v.check((value) => Number.isFinite(Math.fround(value))),
            ),
        }),
        ...outlineNameSchema.options,
        outlineActionDictSchema,
        v.array(outlineActionValueSchema),
    ]),
);
const outlineActionSchema = v.pipe(
    v.unknown(),
    v.check(isWithinOutlineActionCeilings, 'outline action exceeds size or nesting ceiling'),
    outlineActionDictSchema,
);

const outlineNodeSchema = v.strictObject({
    title: v.string(),
    pageIndex: v.nullable(pageIndex),
    pageYRatio: v.exactOptional(v.nullable(v.pipe(finite, v.minValue(0), v.maxValue(1)))),
    namedDest: v.nullable(v.string()),
    originalDestination: v.exactOptional(outlineOriginalDestinationSchema),
    originalAction: v.exactOptional(outlineActionSchema),
    originalNamedDest: v.exactOptional(outlineNameSchema),
    bold: v.boolean(),
    italic: v.boolean(),
    color: v.nullable(v.string()),
    items: v.array(v.unknown()),
});

/** Validates an outline tree iteratively within the native 5,000-item / 64-depth admission ceilings. */
export const PDF_VIEWER_OUTLINE_ITEMS_SCHEMA = v.custom<readonly IPdfOutlineItem[]>((items) => {
    if (!Array.isArray(items) || items.length > OUTLINE_MAX_ITEMS) {
        return false;
    }
    const pending: Array<{ readonly value: unknown; readonly depth: number }> = [];
    for (let index = items.length - 1; index >= 0; index -= 1) {
        pending.push({ value: items[index], depth: 0 });
    }
    let visited = 0;
    while (pending.length > 0) {
        const entry = pending.pop();
        if (entry === undefined) {
            break;
        }
        const { value, depth } = entry;
        visited += 1;
        if (visited > OUTLINE_MAX_ITEMS || depth >= OUTLINE_MAX_DEPTH) {
            return false;
        }
        if (!v.is(outlineNodeSchema, value)) {
            return false;
        }
        if (value.items.length + pending.length + visited > OUTLINE_MAX_ITEMS) {
            return false;
        }
        for (let index = value.items.length - 1; index >= 0; index -= 1) {
            pending.push({ value: value.items[index], depth: depth + 1 });
        }
    }
    return true;
});

export const PDF_VIEWER_OUTLINE_SCHEMA = v.strictObject({
    kind: v.literal('outline'),
    items: PDF_VIEWER_OUTLINE_ITEMS_SCHEMA,
});

export const PDF_VIEWER_METADATA_SCHEMA = v.strictObject({
    kind: v.literal('metadata'),
    title: v.nullable(v.string()),
    author: v.nullable(v.string()),
    subject: v.nullable(v.string()),
    keywords: v.nullable(v.string()),
    creator: v.nullable(v.string()),
    producer: v.nullable(v.string()),
    creationDate: v.nullable(v.string()),
    modDate: v.nullable(v.string()),
    pdfVersion: v.string(),
    isEncrypted: v.boolean(),
});

export const PDF_VIEWER_DATA_SCHEMA = v.variant('kind', [
    v.strictObject({
        kind: v.literal('document'),
        pageCount: pageNumber,
        hasLabels: v.boolean(),
        hasDestinations: v.boolean(),
    }),
    v.strictObject({
        kind: v.literal('page'),
        pageNumber,
        ref: PDF_VIEWER_REFERENCE_SCHEMA,
        view: v.strictTuple([finite, finite, finite, finite]),
        rotation: quarterRotation,
        userUnit: v.pipe(finite, v.gtValue(0)),
        hasAnnotations: v.boolean(),
        hasStructure: v.boolean(),
    }),
    PDF_VIEWER_ANNOTATIONS_SCHEMA,
    v.strictObject({ kind: v.literal('structure'), tree: v.nullable(structureTreeSchema) }),
    v.strictObject({ kind: v.literal('sourceDpi'), dpi: v.nullable(nonNegativeFinite) }),
    v.strictObject({ kind: v.literal('stampSize'), width: pageNumber, height: pageNumber }),
    v.strictObject({ kind: v.literal('labels'), labels: v.nullable(v.array(v.string())) }),
    PDF_VIEWER_OUTLINE_SCHEMA,
    PDF_VIEWER_METADATA_SCHEMA,
    v.strictObject({ kind: v.literal('destination'), destination: v.nullable(explicitDestination) }),
    v.strictObject({ kind: v.literal('pageIndex'), pageIndex: v.nullable(pageIndex) }),
    v.strictObject({ kind: v.literal('text'), content: PDF_VIEWER_TEXT_CONTENT_SCHEMA }),
    v.strictObject({ kind: v.literal('unsupported') }),
]);

export type TPdfViewerQuery = v.InferOutput<typeof PDF_VIEWER_QUERY_SCHEMA>;
export type TPdfViewerData = v.InferOutput<typeof PDF_VIEWER_DATA_SCHEMA>;

export function isMatchingPdfViewerDataResult(query: TPdfViewerQuery, data: TPdfViewerData): boolean {
    if (data.kind === 'unsupported') {
        return true;
    }
    if (data.kind !== query.kind) {
        return false;
    }
    return data.kind !== 'page' || (query.kind === 'page' && data.pageNumber === query.pageNumber);
}

const annotationIdSchema = v.pipe(v.string(), v.minLength(1), v.maxLength(128));
const appearanceIndexSchema = v.pipe(v.number(), v.integer(), v.minValue(0), v.maxValue(255));

const tileEditsSchema = v.strictObject({
    documents: v.pipe(
        v.array(v.pipe(v.string(), v.minLength(4), v.maxLength(Math.ceil((16 * 1024 * 1024) / 3) * 4))),
        v.maxLength(256),
        v.check((documents) => documents.reduce((total, document) => total + document.length, 0) <= 45 * 1024 * 1024),
    ),
    entries: v.pipe(
        v.array(
            v.union([
                v.strictObject({ action: v.picklist(['retain', 'delete']), id: annotationIdSchema }),
                v.strictObject({
                    action: v.picklist(['append', 'replace']),
                    id: annotationIdSchema,
                    appearanceDocument: appearanceIndexSchema,
                    appearanceIndex: appearanceIndexSchema,
                }),
            ]),
        ),
        v.maxLength(16_384),
    ),
});

const rawPageTileRequestSchema = v.strictObject({
    pageNumber,
    width: tileDimension,
    height: tileDimension,
    matrix: v.strictTuple([finite, finite, finite, finite, finite, finite]),
    opaque: v.boolean(),
    intent: v.picklist(['display', 'print', 'none']),
    layerPolicy: v.optional(v.picklist(PDF_RASTER_LAYER_POLICIES)),
    layerIntent: v.optional(v.picklist(['display', 'print'])),
    box: v.optional(v.picklist(['view', 'media'])),
    hiddenAnnotationIds: v.optional(v.pipe(v.array(annotationIdSchema), v.maxLength(16_384))),
    annotationId: v.optional(annotationIdSchema),
    stamp: v.optional(PDF_VIEWER_REFERENCE_SCHEMA),
    edits: v.optional(tileEditsSchema),
});

export const PDF_PAGE_TILE_REQUEST_SCHEMA = v.pipe(
    rawPageTileRequestSchema,
    v.check(({ width, height }) => width * height <= PDF_PAGE_IMAGE_MAX_PIXELS, 'Tile pixel count exceeds maximum'),
    v.check((request) => {
        if (request.stamp && (request.intent !== 'none' || request.annotationId || request.hiddenAnnotationIds?.length || request.edits)) {
            return false;
        }
        const [a, b, c, d] = request.matrix;
        const determinant = a * d - b * c;
        return Number.isFinite(determinant) && determinant !== 0;
    }, 'Tile request matrix must be invertible and stamp requests must not mix annotation options'),
);

export type TPdfPageTileRequest = v.InferOutput<typeof PDF_PAGE_TILE_REQUEST_SCHEMA>;

export const PDF_PAGE_IMAGE_RESULT_SCHEMA = v.strictObject({
    pixels: v.nullable(
        v.custom<Uint8Array<ArrayBuffer>>(
            (value) =>
                value instanceof Uint8Array &&
                value.buffer instanceof ArrayBuffer &&
                value.byteLength > 0 &&
                value.byteLength <= PDF_PAGE_IMAGE_MAX_PIXELS * 4 &&
                value.byteLength % 4 === 0,
        ),
    ),
});

export type TPdfPageImageResult = v.InferOutput<typeof PDF_PAGE_IMAGE_RESULT_SCHEMA>;
