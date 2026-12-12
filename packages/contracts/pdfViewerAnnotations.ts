import { inspectAllowedExternalUrl } from '@contracts/externalUrl';
import * as v from 'valibot';

const finite = v.pipe(v.number(), v.finite());
const nonNegativeFinite = v.pipe(finite, v.minValue(0));
const u32Int = v.pipe(v.number(), v.integer(), v.minValue(0), v.maxValue(0xffff_ffff));
const positiveU32Int = v.pipe(v.number(), v.integer(), v.minValue(1), v.maxValue(0xffff_ffff));
const pageIndex = v.pipe(v.number(), v.integer(), v.minValue(0), v.maxValue(0xffff_fffe));
const rgbByte = v.pipe(v.number(), v.integer(), v.minValue(0), v.maxValue(255));
const rgbColor = v.strictTuple([rgbByte, rgbByte, rgbByte]);
const quarterRotation = v.picklist([0, 90, 180, 270]);

const reference = v.strictObject({
    num: positiveU32Int,
    gen: v.pipe(v.number(), v.integer(), v.minValue(0), v.maxValue(65535)),
});

const explicitDestination = v.tupleWithRest(
    [
        v.union([reference, pageIndex]),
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

const safeExternalUrl = v.pipe(
    v.string(),
    v.maxLength(8192),
    v.check((value) => inspectAllowedExternalUrl(value).ok, 'url must use an allowed external protocol'),
);

const safeNamedAction = v.picklist(['NextPage', 'PrevPage', 'FirstPage', 'LastPage', 'GoBack', 'GoForward', 'GoToPage']);

const annotationTypeCode = v.picklist([1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16, 17, 20]);

const quadPointsSchema = v.pipe(
    v.array(finite),
    v.check((points) => points.length > 0 && points.length % 8 === 0, 'quadPoints must be a non-empty multiple of 8 numbers'),
);

// Continuations are positions in a PDF page's original /Annots array.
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
