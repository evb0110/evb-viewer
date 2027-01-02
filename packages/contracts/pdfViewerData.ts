import { MAX_CATALOG_ENTRIES } from './browserPageOpsWasm.generated';
import { PDF_PAGE_LABEL_STYLE_VALUES } from './pdfPageLabels';
import {
    PDF_VIEWER_ANNOTATIONS_SCHEMA,
    PDF_VIEWER_ANNOTATION_INDEX_SCHEMA,
    PDF_VIEWER_ANNOTATION_INTENT_SCHEMA,
} from './pdfViewerAnnotations';
import * as v from 'valibot';

// Byte limits apply to the original UTF-8 at the WASM boundary.
export const PDF_VIEWER_DATA_MAX_JSON_BYTES = 1024 * 1024;
const finite = v.pipe(v.number(), v.finite());
const pageNumber = v.pipe(v.number(), v.integer(), v.minValue(1), v.maxValue(0xffff_ffff));
const pageIndex = v.pipe(v.number(), v.integer(), v.minValue(0), v.maxValue(0xffff_fffe));
export const PDF_VIEWER_REFERENCE_SCHEMA = v.strictObject({
    num: v.pipe(v.number(), v.integer(), v.minValue(1), v.maxValue(0xffff_ffff)),
    gen: v.pipe(v.number(), v.integer(), v.minValue(0), v.maxValue(65535)),
});

export const PDF_VIEWER_QUERY_SCHEMA = v.variant('kind', [
    v.strictObject({ kind: v.literal('document') }),
    v.strictObject({ kind: v.literal('page'), pageNumber }),
    v.strictObject({ kind: v.literal('labels') }),
    v.strictObject({ kind: v.literal('labelRanges') }),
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

const textItem = v.strictObject({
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
const marker = v.strictObject({
    type: v.picklist(['beginMarkedContent', 'beginMarkedContentProps', 'endMarkedContent']),
    tag: v.exactOptional(v.string()),
    id: v.exactOptional(v.string()),
});
const style = v.strictObject({
    fontFamily: v.string(),
    ascent: v.exactOptional(finite),
    descent: v.exactOptional(finite),
    vertical: v.exactOptional(v.boolean()),
    charWidths: v.exactOptional(v.record(v.string(), finite)),
});
export const PDF_VIEWER_TEXT_CONTENT_SCHEMA = v.strictObject({
    items: v.array(v.union([textItem, marker])),
    styles: v.record(v.string(), style),
    lang: v.nullable(v.string()),
    hasUnsupportedActualText: v.exactOptional(v.boolean()),
    hasUnmappedText: v.exactOptional(v.boolean()),
});

const explicitDestination = v.tupleWithRest(
    [
        v.union([PDF_VIEWER_REFERENCE_SCHEMA, pageIndex]),
        v.strictObject({ name: v.picklist(['XYZ', 'Fit', 'FitH', 'FitV', 'FitR', 'FitB', 'FitBH', 'FitBV']) }),
    ],
    v.nullable(finite),
);

const structureLeaf = v.strictObject({
    type: v.picklist(['content', 'annotation', 'object']),
    id: v.string(),
});
const span = v.exactOptional(v.pipe(v.number(), v.integer(), v.minValue(1), v.maxValue(10_000)));
const structureElement = v.strictObject({
    role: v.string(),
    children: v.array(v.unknown()),
    alt: v.exactOptional(v.string()),
    lang: v.exactOptional(v.string()),
    structId: v.exactOptional(v.string()),
    summary: v.exactOptional(v.string()),
    short: v.exactOptional(v.string()),
    bbox: v.exactOptional(v.strictTuple([finite, finite, finite, finite])),
    headers: v.exactOptional(v.array(v.string())),
    rowSpan: span,
    colSpan: span,
    scope: v.exactOptional(v.picklist(['Row', 'Column', 'Both'])),
});

// Validate each node once, without recursive descent through untrusted IPC data.
const structureTree = v.custom<v.InferOutput<typeof structureElement>>((tree) => {
    const pending = [{ value: tree, depth: 0 }];
    let visited = 0;
    while (pending.length) {
        const { value, depth } = pending.pop()!;
        if (++visited > 32_768 || depth > 129) {
            return false;
        }
        if (depth > 0 && v.is(structureLeaf, value)) {
            continue;
        }
        if (
            !v.is(structureElement, value) ||
            (depth === 0 && value.role !== 'Root') ||
            value.children.length + pending.length + visited > 32_768
        ) {
            return false;
        }
        for (const child of value.children) {
            pending.push({ value: child, depth: depth + 1 });
        }
    }
    return true;
});

const pageLabelRange = v.strictObject({
    pageIndex,
    style: v.exactOptional(v.picklist(PDF_PAGE_LABEL_STYLE_VALUES)),
    prefix: v.exactOptional(v.string()),
    start: v.exactOptional(pageNumber),
});

export const PDF_VIEWER_DATA_SCHEMA = v.variant('kind', [
    v.strictObject({
        kind: v.literal('document'),
        pageCount: pageNumber,
        hasLabels: v.boolean(),
        hasDestinations: v.boolean(),
        rightToLeft: v.optional(v.boolean()),
    }),
    v.strictObject({
        kind: v.literal('page'),
        pageNumber,
        ref: PDF_VIEWER_REFERENCE_SCHEMA,
        view: v.strictTuple([finite, finite, finite, finite]),
        rotation: v.picklist([0, 90, 180, 270]),
        userUnit: v.pipe(finite, v.gtValue(0)),
        hasAnnotations: v.boolean(),
        hasStructure: v.boolean(),
        largeContentSpan: v.optional(v.boolean()),
    }),
    PDF_VIEWER_ANNOTATIONS_SCHEMA,
    v.strictObject({ kind: v.literal('structure'), tree: v.nullable(structureTree) }),
    v.strictObject({ kind: v.literal('sourceDpi'), dpi: v.nullable(v.pipe(finite, v.minValue(0))) }),
    v.strictObject({ kind: v.literal('stampSize'), width: pageNumber, height: pageNumber }),
    v.strictObject({ kind: v.literal('labels'), labels: v.nullable(v.array(v.string())) }),
    v.strictObject({
        kind: v.literal('labelRanges'),
        ranges: v.nullable(v.pipe(v.array(pageLabelRange), v.maxLength(MAX_CATALOG_ENTRIES))),
    }),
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
