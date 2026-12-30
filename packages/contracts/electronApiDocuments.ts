import type { IPdfNativeTextBoxSourceDescriptor } from '@contracts/nativePdfTextBoxAppearance';
import type { TPageIndex } from '@contracts/pageNumbers';

import { parseDocumentRef, type TDocumentRef } from '@contracts/documentRef';
import type { IPlatformUnsupportedResult, TPlatformUnsupportedReason } from '@contracts/platformUnsupported';
import type { IDocumentRevisionChangedEvent, IDocumentRevisionInfo, TDocumentRevisionToken } from '@contracts/documentRevision';
import { parseDocumentRevisionToken } from '@contracts/documentRevision';
import type { IPdfBox, IMarkerRect, IPoint2D } from '@contracts/geometry';
import type { IPdfAnnotationStampImageReference } from '@contracts/pdfAnnotationParseTypes';
import type { IPdfBookmarkEntry } from '@contracts/pdfBookmarkEntry';
import type { IPdfPageLabelsMutation, IPdfPageLabelRange, TPdfPageLabelStyle } from '@contracts/pdfPageLabels';
import type {
    TPdfAnnotationLineEndStyle,
    TPdfAnnotationMarkupSubtype,
    TPdfAnnotationShapePdfSubtype,
    TPdfAnnotationShapeType,
} from '@contracts/annotations';
import type { IRecentReadingView } from '@contracts/recentReadingView';
import type { IRecentFile, TLeaseId, TRequestId } from '@contracts/shared';
import { parseLeaseId, parseRequestId } from '@contracts/shared';
import { parseEpochMs, type TEpochMs } from '@contracts/timestamps';
import type { TPdfDateString } from '@contracts/pdfDateString';
import type { IPdfConformanceAnalysisOptions, IPdfConformanceProfile, IPdfValidationResult } from '@contracts/pdfConformance';
import type { TMenuEventCallback, TMenuEventUnsubscribe } from '@contracts/electronApiCommon';
import type { ITypedStagedArtifact } from '@contracts/stagedArtifacts';
import type * as PdfAnnotationParse from '@contracts/pdfAnnotationParseTypes';
import type { TOpenFileResult } from '@contracts/pdfOpenFileSchemas';
import * as v from 'valibot';
import type {
    IApplicationMenuDocumentState as TPlatformApplicationMenuDocumentState,
    IPdfNativeNoteTextSaveResult as TPlatformPdfNativeNoteTextSaveResult,
    IPdfOptimizeCandidateResult as TPlatformPdfOptimizeCandidateResult,
    IPdfOptimizeDraftSample as TPlatformPdfOptimizeDraftSample,
    IPdfOptimizeInspection as TPlatformPdfOptimizeInspection,
    IPdfOptimizeOptions as TPlatformPdfOptimizeOptions,
    IPdfOptimizePreviewPair as TPlatformPdfOptimizePreviewPair,
    IPdfOptimizeResult as TPlatformPdfOptimizeResult,
    IPdfPrintLayoutReport as TPlatformPdfPrintLayoutReport,
    IPdfPrintLayoutReportEvent as TPlatformPdfPrintLayoutReportEvent,
    TDocumentSaveResult as TPlatformDocumentSaveResult,
} from '@contracts/documentsPlatformFeatureSchemas';
import type {
    IPdfNativePageGeometry as TPlatformPdfNativePageGeometry,
    IPdfNativePageSizesExactOptions as TPlatformPdfNativePageSizesExactOptions,
    IPdfOpeningGeometry as TPlatformPdfOpeningGeometry,
    IPdfPageDisplayListOptions as TPlatformPdfPageDisplayListOptions,
    IPdfPageDisplayListResult as TPlatformPdfPageDisplayListResult,
    IPdfPageImageOptions as TPlatformPdfPageImageOptions,
    IPdfViewerDataOptions as TPlatformPdfViewerDataOptions,
} from '@contracts/documentsPlatformFeatureNativePageSchemas';
import type { TPdfPageImageResult } from '@contracts/pdfPageImage';
import type { TPdfViewerData } from '@contracts/pdfViewerData';
import type { IPdfDataPrintOptions, IPdfNativePrintDialogOpenedEvent, IPdfPathPrintOptions } from '@contracts/pdfPathPrintOptions';
import type { IPdfPathValidationOptions as TPlatformPdfPathValidationOptions } from '@contracts/pdfValidationPathArgs';
export type { IPdfNativeTextBoxSourceDescriptor };
export type {
    IOpenDjvuResult,
    IOpenPdfResult,
    IPdfNeedsPasswordResult,
    IPdfUnsupportedEncryptionResult,
    TOpenFileResult,
    TPdfOpenFileFailureResult,
} from '@contracts/pdfOpenFileSchemas';
export type {
    IApplicationMenuDocumentState,
    IDocumentSaveFailureResult,
    IDocumentSaveSuccessResult,
    IPdfOptimizeCandidateResult,
    IPdfOptimizeDiagnostics,
    IPdfOptimizeDraftSample,
    IPdfOptimizeInspection,
    IPdfOptimizeOptions,
    IPdfOptimizePreviewPair,
    IPdfOptimizeResult,
    IPdfPrintLayoutReport,
    IPdfPrintLayoutReportEvent,
    TDocumentSaveFailureReason,
    TDocumentSaveResult,
    TPdfPrintAnnotationOmissionReason,
    TPdfPrintLayoutWarning,
} from '@contracts/documentsPlatformFeatureSchemas';
export type {
    IPdfNativePageGeometry,
    IPdfNativePageGeometryPage,
    IPdfNativePageSizesExactOptions,
    IPdfOpeningGeometry,
    IPdfPageDisplayListOptions,
    IPdfPageDisplayListOptionsWire,
    IPdfPageDisplayListResult,
    IPdfPageImageOptions,
    IPdfPageImageOptionsWire,
    IPdfViewerDataOptions,
    IPdfViewerDataOptionsWire,
} from '@contracts/documentsPlatformFeatureNativePageSchemas';
export type { TPdfPageImageRequest, TPdfPageImageResult } from '@contracts/pdfPageImage';
export type { IPdfDataPrintOptions, IPdfNativePrintDialogOpenedEvent, IPdfPathPrintOptions } from '@contracts/pdfPathPrintOptions';
export type { IPdfPathValidationOptions } from '@contracts/pdfValidationPathArgs';

export interface IPdfSerializedSaveOptions {
    expectedDocumentRevisionToken: TDocumentRevisionToken;
    changedObjectRefs?: string[];
    workingCopyOnly?: true;
}

export interface IPdfSaveAsOptions {
    optimizeLossless?: boolean;
    stagedOutput?: ITypedStagedArtifact;
    forbidOverwriteOriginal?: true;
    preferDirectCopy?: true;
}

export interface IPdfNativeStagedCommitOptions extends IPdfSerializedSaveOptions {
    identityBindings?: IPdfNativeAnnotationIdentityBinding[];
}

export type TOpenBatchProgressOperation = 'document-open' | 'page-insert';
export { PDF_ANNOTATION_PARSE_MAX_LINE_BYTES } from '@contracts/pdfAnnotationParseTypes';
export type * from '@contracts/pdfAnnotationParseTypes';

export const IPC_DIRECT_BINARY_PAYLOAD_MAX_BYTES = 16 * 1024 * 1024;

const documentRefSchema = v.pipe(
    v.string(),
    v.check((value) => parseDocumentRef(value) !== null),
    v.transform((value) => parseDocumentRef(value) as TDocumentRef),
);
const leaseIdSchema = v.pipe(
    v.string(),
    v.check((value) => parseLeaseId(value) !== null),
    v.transform((value) => parseLeaseId(value) as TLeaseId),
);
const documentRevisionTokenSchema = v.pipe(
    v.string(),
    v.check((value) => parseDocumentRevisionToken(value) !== null),
    v.transform((value) => parseDocumentRevisionToken(value) as TDocumentRevisionToken),
);
const epochMsSchema = v.pipe(
    v.number(),
    v.safeInteger(),
    v.minValue(0, 'invalid file modification time'),
    v.transform((value) => parseEpochMs(value) as TEpochMs),
);
const nonNegativeSafeInteger = v.pipe(v.number(), v.safeInteger(), v.minValue(0));
export const FILE_STAT_RESULT_SCHEMA = v.object({
    size: nonNegativeSafeInteger,
    modifiedAt: v.exactOptional(epochMsSchema),
});
export type IFileStatResult = v.InferOutput<typeof FILE_STAT_RESULT_SCHEMA>;

export const MANAGED_TEMP_FILE_HANDLE_SCHEMA = v.pipe(
    v.object({
        path: documentRefSchema,
        size: nonNegativeSafeInteger,
        sha256: v.pipe(v.string(), v.regex(/^[a-f0-9]{64}$/u)),
        leaseId: leaseIdSchema,
        revision: v.nullable(documentRevisionTokenSchema),
    }),
    v.readonly(),
);
export type IManagedTempFileHandle = v.InferOutput<typeof MANAGED_TEMP_FILE_HANDLE_SCHEMA>;

export const MAX_DOCUMENT_ALLOCATION_BYTES = 512 * 1024 * 1024;

export function assertDocumentAllocationSize(value: unknown, maxBytes = MAX_DOCUMENT_ALLOCATION_BYTES) {
    const parsed = v.safeParse(FILE_STAT_RESULT_SCHEMA, { size: value }, { abortEarly: true });
    if (!parsed.success || parsed.output.size > maxBytes) {
        throw new RangeError(`Document allocation size must be a non-negative safe integer no greater than ${maxBytes} bytes`);
    }
    return parsed.output.size;
}

export type TDocumentChunkSource = Iterable<Uint8Array> | AsyncIterable<Uint8Array>;

const PDF_OPTIMIZE_PROGRESS_PHASES = [
    'preparing',
    'rendering',
    'assembling',
    'compressingImages',
    'optimizing',
    'validating',
    'complete',
] as const;
/** `custom` starts from `highQuality`, or from `lossless` when its settings ask for lossless. */
export const PDF_OPTIMIZE_PRESETS = ['lossless', 'highQuality', 'balancedScanned', 'smallScanned', 'blackAndWhite', 'custom'] as const;
const OPEN_BATCH_PROGRESS_OPERATIONS = ['document-open', 'page-insert'] as const;
const requestIdSchema = v.pipe(
    v.string(),
    v.check((value) => parseRequestId(value) !== null),
    v.transform((value) => parseRequestId(value) as TRequestId),
);
const finiteNumber = v.pipe(v.number(), v.finite());
const progressCountersSchema = v.object({
    processed: v.pipe(finiteNumber, v.minValue(0)),
    total: v.pipe(finiteNumber, v.minValue(0)),
    percent: finiteNumber,
});
const optimizeProgressSchema = v.pipe(
    v.object({
        requestId: requestIdSchema,
        preset: v.picklist(PDF_OPTIMIZE_PRESETS),
        phase: v.picklist(PDF_OPTIMIZE_PROGRESS_PHASES),
        ...progressCountersSchema.entries,
    }),
    v.readonly(),
);
const openBatchProgressSchema = v.pipe(
    v.object({
        operation: v.picklist(OPEN_BATCH_PROGRESS_OPERATIONS),
        requestId: requestIdSchema,
        ...progressCountersSchema.entries,
        elapsedMs: v.pipe(finiteNumber, v.minValue(0)),
        estimatedRemainingMs: v.nullable(finiteNumber),
    }),
    v.readonly(),
);

export type IPdfOptimizeProgress = v.InferOutput<typeof optimizeProgressSchema>;
export type IOpenPdfDirectBatchProgress = v.InferOutput<typeof openBatchProgressSchema>;
export type TOpenDocumentDirectBatchProgress = IOpenPdfDirectBatchProgress;

export interface IDocumentBaselineCheckWaitEvent {
    readonly documentRef: TDocumentRef;
    readonly waiting: boolean;
}

export interface IDocumentsBatchProgress {
    readonly processed: number;
    readonly total: number;
    readonly percent: number;
    readonly elapsedMs: number;
    readonly estimatedRemainingMs: number | null;
}

export interface ICreateCombinedPdfFromFilesOptions {
    onProgress?: (progress: IDocumentsBatchProgress) => void;
    signal?: AbortSignal;
    matchImagePageWidths?: boolean;
}

export type TShowItemInFolderResult = { readonly ok: true } | IPlatformUnsupportedResult;

export const PDF_OPTIMIZE_PRESET_SCHEMA = v.picklist(PDF_OPTIMIZE_PRESETS);
export type TPdfOptimizePreset = v.InferOutput<typeof PDF_OPTIMIZE_PRESET_SCHEMA>;

const PDF_OPTIMIZE_MODES = ['lossless', 'lossy'] as const;
const PDF_OPTIMIZE_COLOR_MODES = ['original', 'grayscale', 'blackAndWhite'] as const;
const PDF_OPTIMIZE_SCOPES = ['all', 'embeddedImagesOnly'] as const;
export type TPdfOptimizeMode = (typeof PDF_OPTIMIZE_MODES)[number];
export type TPdfOptimizeColorMode = (typeof PDF_OPTIMIZE_COLOR_MODES)[number];
/** `embeddedImagesOnly` recompresses the images pages draw and never renders a page. */
export type TPdfOptimizeScope = (typeof PDF_OPTIMIZE_SCOPES)[number];

/** What an Optimize run does; the Rust optimizer applies presets and bounds. */
export interface IPdfOptimizeSettings {
    mode: TPdfOptimizeMode;
    /** Largest DPI (72..600) pages and images keep, or null to keep their resolution. Nothing is upscaled. */
    maxDpi: number | null;
    /** Uniform pixel downscale factor (0.25..1), applied alongside `maxDpi`. */
    imageScale: number;
    /** JPEG quality, 30..95. */
    jpegQuality: number;
    colorMode: TPdfOptimizeColorMode;
    scope: TPdfOptimizeScope;
    /** Re-encode unmasked 8-bit RGB or gray Flate and raw images as JPEG. */
    recompressFlateImages: boolean;
    /** Strip JPEG metadata and re-encode one-bit images as JBIG2 or CCITT Group 4, changing no pixel. */
    losslessImageOptimization: boolean;
    /** Remove pages' embedded `/Thumb` thumbnails. */
    stripThumbnails: boolean;
}

/**
 * Overrides of a preset's settings as they cross IPC: each is checked for
 * kind only; the Rust optimizer owns the bounds.
 */
export const PDF_OPTIMIZE_SETTINGS_OVERRIDES_SCHEMA: v.GenericSchema<unknown, Partial<IPdfOptimizeSettings>> = v.strictObject({
    mode: v.exactOptional(v.picklist(PDF_OPTIMIZE_MODES)),
    maxDpi: v.exactOptional(v.nullable(v.pipe(v.number(), v.finite()))),
    imageScale: v.exactOptional(v.pipe(v.number(), v.finite())),
    jpegQuality: v.exactOptional(v.pipe(v.number(), v.finite())),
    colorMode: v.exactOptional(v.picklist(PDF_OPTIMIZE_COLOR_MODES)),
    scope: v.exactOptional(v.picklist(PDF_OPTIMIZE_SCOPES)),
    recompressFlateImages: v.exactOptional(v.boolean()),
    losslessImageOptimization: v.exactOptional(v.boolean()),
    stripThumbnails: v.exactOptional(v.boolean()),
});

/** An optimized candidate reports at most this many of its changed pages, for choosing a preview page. */
export const PDF_OPTIMIZE_MAX_CHANGED_PAGE_NUMBERS = 50;
/** A preview pair's longer side, in pixels. */
export const PDF_OPTIMIZE_PREVIEW_MAX_DIMENSION = 1200;
export const PDF_OPTIMIZE_DRAFT_MAX_DIMENSION = 768;
/** Both PNGs of a preview pair together. */
export const PDF_OPTIMIZE_PREVIEW_MAX_BYTES = 4 * 1024 * 1024;

export function isPdfOptimizePreset(value: unknown): value is TPdfOptimizePreset {
    return v.is(PDF_OPTIMIZE_PRESET_SCHEMA, value);
}

export type TPdfOptimizeProgressPhase = v.InferOutput<typeof optimizeProgressSchema>['phase'];

export type IDocumentMutationRevisionOptions = Pick<IPdfSerializedSaveOptions, 'expectedDocumentRevisionToken'>;

export const PDF_SERIALIZED_COMMIT_CALLBACKS_SCHEMA = v.object({
    verifyBytesBeforeCommit: v.exactOptional(v.custom<(bytes: Uint8Array) => Promise<void>>((value) => typeof value === 'function')),
    verifyPathBeforeCommit: v.exactOptional(
        v.custom<(path: TDocumentRef, knownSize: number) => Promise<void>>((value) => typeof value === 'function'),
    ),
    assertBeforeCommit: v.exactOptional(v.custom<() => Promise<void> | void>((value) => typeof value === 'function')),
});
export type IPdfSerializedCommitCallbacks = v.InferOutput<typeof PDF_SERIALIZED_COMMIT_CALLBACKS_SCHEMA>;

export interface IPdfNativeAnnotationIdentityBinding {
    /** Canonical application annotation identity from the save frontier. */
    readonly annotationId: string;
    /** Canonical indirect PDF object reference, formatted as `N G R`. */
    readonly pdfRef: string;
}

export { optimizeProgressSchema as PDF_OPTIMIZE_PROGRESS_SCHEMA, openBatchProgressSchema as OPEN_BATCH_PROGRESS_SCHEMA };

export type IPdfNativePageSizesCapability = (
    path: TDocumentRef,
    options: TPlatformPdfNativePageSizesExactOptions,
) => Promise<TPlatformPdfNativePageGeometry>;

export type IPdfPageDisplayListCapability = (
    path: TDocumentRef,
    options: TPlatformPdfPageDisplayListOptions,
) => Promise<TPlatformPdfPageDisplayListResult>;

export type IPdfPageImageCapability = (path: TDocumentRef, options: TPlatformPdfPageImageOptions) => Promise<TPdfPageImageResult>;

export interface IPdfNoteTextUpdate {
    objectNumber: number;
    generationNumber: number;
    text: string;
}

/** A bounded geometry update for an existing indirect annotation. */
export interface IPdfNoteGeometryUpdate {
    objectNumber: number;
    generationNumber: number;
    pageIndex: TPageIndex;
    markerRect: IMarkerRect;
    /** Omitted keeps the imported PDF color. Null removes `/C`. */
    color?: string | null;
    open?: boolean;
}

export type IPdfNativeFreeTextNoteMarkerRect = IMarkerRect;

export interface IPdfNativeFreeTextNote {
    recoveryData?: string;
    pageIndex: TPageIndex;
    stableKey: string;
    text: string;
    markerRect: IPdfNativeFreeTextNoteMarkerRect;
    author?: string | null;
    color?: string | null;
    createdAt?: TEpochMs | null;
    open?: boolean;
}

export interface IPdfNativeTextBoxMutation {
    source?: IPdfNativeTextBoxSourceDescriptor;
    /** Explicit original-paint restoration, authorized by loaded-source provenance. */
    originalAppearance?:
        | {
              recoveryData: string;
              sourceAnnotationId?: never;
          }
        | {
              sourceAnnotationId: string;
              recoveryData?: never;
          };
    pageIndex: TPageIndex;
    stableKey: string;
    /** Existing PDF object ref when this mutation updates imported FreeText. */
    annotationId?: string | null;
    text: string;
    rect: [number, number, number, number];
    rotation: 0 | 90 | 180 | 270;
    /** Intrinsic page frame for an explicit turn of an existing FreeText annotation. */
    pageRotation?: 0 | 90 | 180 | 270;
    fontSize: number;
    color: [number, number, number];
    author?: string | null;
    createdAt?: number | null;
    modifiedAt?: number | null;
}
/** Exact source primitives from the current native writer parse revision. */
export interface IPdfNativeTextBoxAppearanceRequest {
    page: {
        view: [number, number, number, number];
        rotation: 0 | 90 | 180 | 270;
        userUnit: number;
    };
    textBoxes: Array<{
        textBox: IPdfNativeTextBoxMutation;
        source?: IPdfNativeTextBoxSourceDescriptor;
    }>;
}
export interface IPdfNativeTextBoxAppearanceMetadata {
    textBoxes: Array<{
        stableKey: string;
        /** Reference in the returned one-page appearance PDF. */
        annotationId: string;
        /** Settled appearance bounds. Canonical request geometry is unchanged. */
        rect: [number, number, number, number];
        fittedFontSize: number;
        /** Null when preserving an original producer appearance. */
        lineCount: number | null;
        /** Page-space text clip after frame insets, unknown for original paint. */
        textBounds: [number, number, number, number] | null;
    }>;
}
export interface IPdfNativeTextBoxAppearanceResult extends IPdfNativeTextBoxAppearanceMetadata {
    data: Uint8Array;
}
export type IPdfNativeFreeTextEditor = IPdfNativeTextBoxMutation;
export interface IPdfNativeAnnotationDelete {
    pageIndex: TPageIndex;
    objectNumber?: number;
    generationNumber?: number;
    stableKey?: string;
    createdAt?: TEpochMs | null;
}
export interface IPdfNativeNoteChanges {
    updates?: IPdfNoteTextUpdate[];
    geometryUpdates?: IPdfNoteGeometryUpdate[];
    freeTextNotes?: IPdfNativeFreeTextNote[];
    deletes?: IPdfNativeAnnotationDelete[];
}
export type TPdfNativePageLabelStyle = TPdfPageLabelStyle;
export type IPdfNativePageLabelRange = IPdfPageLabelRange;
export type IPdfNativePageLabelsMutation = IPdfPageLabelsMutation;

export interface IPdfNativeBookmarksMutation {
    totalPages: number;
    untitledLabel: string;
    items: IPdfBookmarkEntry[];
}

export type TPdfNativeShapeType = TPdfAnnotationShapeType;
export type TPdfNativeShapePdfSubtype = TPdfAnnotationShapePdfSubtype;
export type TPdfNativeShapeLineEndStyle = TPdfAnnotationLineEndStyle;

export type IPdfNativeShapePoint = IPoint2D;

export interface IPdfNativeShapeAnnotation {
    author?: string | null;
    id?: string;
    type: TPdfNativeShapeType;
    pageIndex: TPageIndex;
    x: number;
    y: number;
    width: number;
    height: number;
    x2?: number | null;
    y2?: number | null;
    color: string;
    fillColor?: string | null;
    opacity: number;
    strokeWidth: number;
    points?: IPdfNativeShapePoint[];
    strokes?: IPdfNativeShapePoint[][];
    annotationId?: string | null;
    stableKey?: string | null;
    pdfSubtype?: TPdfNativeShapePdfSubtype | null;
    lineStartStyle?: TPdfNativeShapeLineEndStyle | null;
    lineEndStyle?: TPdfNativeShapeLineEndStyle | null;
    createdAt?: TEpochMs | null;
    modifiedAt?: TEpochMs | null;
}

export interface IPdfNativeShapesMutation {
    totalPages: number;
    rewriteShapeState: boolean;
    shapes: IPdfNativeShapeAnnotation[];
    deletedAnnotationIds: string[];
    deletedStableKeys: string[];
}

export type TPdfNativeMarkupSubtype = TPdfAnnotationMarkupSubtype;

export type IPdfNativeMarkupMarkerRect = IMarkerRect;

export interface IPdfNativeMarkupSubtypeHint {
    author?: string | null;
    createdAt?: TEpochMs | null;
    modifiedAt?: TEpochMs | null;
    subtype: TPdfNativeMarkupSubtype;
    pageIndex: TPageIndex;
    markerRect: IPdfNativeMarkupMarkerRect;
    /** One normalized marker rectangle per source text-markup quad. */
    markupGeometry?: IPdfNativeMarkupMarkerRect[] | null;
    /** Canonical application identity for a newly authored markup annotation. */
    appAnnotationId?: string | null;
    annotationId?: string | null;
    color?: string | null;
    opacity?: number | null;
    /** Replacement `/Contents` note text when this hint represents a canonical edit. */
    contents?: string | null;
    id?: string | null;
    pageMarkupIndex?: number | null;
    source?: string | null;
}

export interface IPdfNativeMarkupMutation {
    hints: IPdfNativeMarkupSubtypeHint[];
}

export interface IPdfNativePlacedImage extends IPdfBox {
    author?: string | null;
    pageIndex: TPageIndex;
    stableKey?: string;
    annotationId?: string | null;
    rotationDegrees?: number | null;
    mimeType: 'image/jpeg' | 'image/png';
    source?: IManagedTempFileHandle;
    bytesBase64?: string;
    byteLength?: number;
    sha256?: string;
}

export interface IPdfNativePlacedImageGeometryUpdate extends IPdfBox {
    author?: string | null;
    sourceImage?: IPdfAnnotationStampImageReference;
    pageIndex: TPageIndex;
    stableKey?: string;
    annotationId?: string | null;
    rotationDegrees?: number | null;
}

export interface IPdfNativeOpeningPageMutation {
    totalPages: number;
    pageIndex: TPageIndex | null;
}

export interface IPdfNativePageRotationMutation {
    pageIndex: TPageIndex;
    angle: 90 | 180 | 270;
}

export interface IPdfNativePageCropMutation {
    pageIndex: TPageIndex;
    top: number;
    bottom: number;
    left: number;
    right: number;
    physical?: boolean;
}

export interface IPdfNativeMutationSet extends IPdfNativeNoteChanges {
    /** Immutable managed source, leased by the platform for original appearance restoration. */
    originalAppearanceSource?: TDocumentRef;
    textBoxes?: IPdfNativeTextBoxMutation[];
    freeTextEditors?: IPdfNativeFreeTextEditor[];
    pageRotations?: IPdfNativePageRotationMutation[];
    ocrCorrection?: {
        pageIndex: TPageIndex;
        words: Array<{ index: number; before: string; after: string }>;
    };
    pageCrops?: IPdfNativePageCropMutation[];
    pageCropRemovals?: TPageIndex[];
    pageLabels?: IPdfNativePageLabelsMutation;
    bookmarks?: IPdfNativeBookmarksMutation;
    openingPage?: IPdfNativeOpeningPageMutation;
    shapes?: IPdfNativeShapesMutation;
    markup?: IPdfNativeMarkupMutation;
    placedImages?: IPdfNativePlacedImage[];
    placedImageGeometryUpdates?: IPdfNativePlacedImageGeometryUpdate[];
}

export type IPdfNativeNoteTextSaveResult = TPlatformPdfNativeNoteTextSaveResult;

export type IPdfNativeSaveResult = IPdfNativeNoteTextSaveResult;

export interface IPdfSaveAsResult {
    readonly path: TDocumentRef | null;
    readonly validation: IPdfValidationResult | null;
}

export interface IPdfCommittedSaveAsResult extends IPdfSaveAsResult {
    readonly validation: IPdfValidationResult;
}

export interface IDocumentsMenuCapability {
    setMenuDocumentState: (state: boolean | TPlatformApplicationMenuDocumentState) => Promise<void>;
    setMenuTabCount: (tabCount: number) => Promise<void>;
    onPdfOptimizeProgress: (callback: (progress: IPdfOptimizeProgress) => void) => TMenuEventUnsubscribe;
    onMenuOpenPdf: (callback: TMenuEventCallback) => TMenuEventUnsubscribe;
    onMenuInsertImageFromFile: (callback: TMenuEventCallback) => TMenuEventUnsubscribe;
    onMenuPasteImageFromClipboard: (callback: TMenuEventCallback) => TMenuEventUnsubscribe;
    onMenuSave: (callback: TMenuEventCallback) => TMenuEventUnsubscribe;
    onMenuRepairSave: (callback: TMenuEventCallback) => TMenuEventUnsubscribe;
    onMenuOptimizePdfForInteraction: (callback: TMenuEventCallback) => TMenuEventUnsubscribe;
    onMenuSaveAs: (callback: TMenuEventCallback) => TMenuEventUnsubscribe;
    onMenuPrint: (callback: TMenuEventCallback) => TMenuEventUnsubscribe;
    onMenuPrintCurrentPage: (callback: TMenuEventCallback) => TMenuEventUnsubscribe;
    onMenuExportDocx: (callback: TMenuEventCallback) => TMenuEventUnsubscribe;
    onMenuExportImages: (callback: TMenuEventCallback) => TMenuEventUnsubscribe;
    onMenuExportMultiPageTiff: (callback: TMenuEventCallback) => TMenuEventUnsubscribe;
    onMenuZoomIn: (callback: TMenuEventCallback) => TMenuEventUnsubscribe;
    onMenuZoomOut: (callback: TMenuEventCallback) => TMenuEventUnsubscribe;
    onMenuActualSize: (callback: TMenuEventCallback) => TMenuEventUnsubscribe;
    onMenuFitWidth: (callback: TMenuEventCallback) => TMenuEventUnsubscribe;
    onMenuFitHeight: (callback: TMenuEventCallback) => TMenuEventUnsubscribe;
    onMenuCrop: (callback: TMenuEventCallback) => TMenuEventUnsubscribe;
    onMenuNumberPages: (callback: TMenuEventCallback) => TMenuEventUnsubscribe;
    onMenuOpenOcr: (callback: TMenuEventCallback) => TMenuEventUnsubscribe;
    onMenuOpenScanCleanup: (callback: TMenuEventCallback) => TMenuEventUnsubscribe;
    onMenuOpenAnnotations: (callback: TMenuEventCallback) => TMenuEventUnsubscribe;
    onMenuCaptureRegion: (callback: TMenuEventCallback) => TMenuEventUnsubscribe;
    onMenuToggleTextReview: (callback: TMenuEventCallback) => TMenuEventUnsubscribe;
    onMenuToggleContinuousScroll: (callback: TMenuEventCallback) => TMenuEventUnsubscribe;
    onMenuViewModeSingle: (callback: TMenuEventCallback) => TMenuEventUnsubscribe;
    onMenuViewModeFacing: (callback: TMenuEventCallback) => TMenuEventUnsubscribe;
    onMenuViewModeFacingFirstSingle: (callback: TMenuEventCallback) => TMenuEventUnsubscribe;
    onMenuViewRotationCw: (callback: TMenuEventCallback) => TMenuEventUnsubscribe;
    onMenuViewRotationCcw: (callback: TMenuEventCallback) => TMenuEventUnsubscribe;
    onMenuNavigateBack: (callback: TMenuEventCallback) => TMenuEventUnsubscribe;
    onMenuNavigateForward: (callback: TMenuEventCallback) => TMenuEventUnsubscribe;
    onMenuToggleAssistant: (callback: TMenuEventCallback) => TMenuEventUnsubscribe;
    onMenuToggleMaximizePane: (callback: TMenuEventCallback) => TMenuEventUnsubscribe;
    onMenuTogglePenTabletMode: (callback: TMenuEventCallback) => TMenuEventUnsubscribe;
    onMenuNewWhiteboard: (callback: TMenuEventCallback) => TMenuEventUnsubscribe;
    onMenuFind: (callback: TMenuEventCallback) => TMenuEventUnsubscribe;
    onMenuUndo: (callback: TMenuEventCallback) => TMenuEventUnsubscribe;
    onMenuRedo: (callback: TMenuEventCallback) => TMenuEventUnsubscribe;
    onMenuDeletePages: (callback: TMenuEventCallback) => TMenuEventUnsubscribe;
    onMenuExtractPages: (callback: TMenuEventCallback) => TMenuEventUnsubscribe;
    onMenuRotateCw: (callback: TMenuEventCallback) => TMenuEventUnsubscribe;
    onMenuRotateCcw: (callback: TMenuEventCallback) => TMenuEventUnsubscribe;
    onMenuInsertPages: (callback: TMenuEventCallback) => TMenuEventUnsubscribe;
    onMenuOpenRecentFile: (callback: (path: TDocumentRef) => void) => TMenuEventUnsubscribe;
    onMenuOpenExternalPaths: (callback: (paths: TDocumentRef[]) => void) => TMenuEventUnsubscribe;
    onMenuClearRecentFiles: (callback: TMenuEventCallback) => TMenuEventUnsubscribe;
}

export interface IDocumentDirectOpenRequest {
    password?: string;
    /**
     * Whether this open counts as the reader opening the file now. False when
     * a session restore reopens a tab it already held, so Recent Files keeps
     * when the reader last opened it. Omitted means true.
     */
    recordRecent?: boolean;
}

export interface IDocumentsFileCapability {
    openDocumentDialog: () => Promise<TOpenFileResult | null>;
    openCombineDialog: () => Promise<TOpenFileResult | null>;
    openImageDialog: () => Promise<string | null>;
    openDocumentDirect: (path: TDocumentRef, request?: IDocumentDirectOpenRequest) => Promise<TOpenFileResult | null>;
    openDocumentDirectBatch: (
        paths: TDocumentRef[],
        requestId?: TRequestId,
        options?: { forceCombine?: boolean; matchImagePageWidths?: boolean },
    ) => Promise<TOpenFileResult | null>;
    cancelOpenDocumentDirectBatch?: (requestId: TRequestId) => Promise<boolean>;
    /** Dismisses the notice that a file was kept beside this PDF, so later opens stop showing it. */
    forgetKeptOriginal?: (originalPath: TDocumentRef) => Promise<void>;
    savePdfAs: (
        workingCopyPath: TDocumentRef,
        options: IPdfSaveAsOptions | undefined,
        revisionOptions?: IDocumentMutationRevisionOptions,
    ) => Promise<TDocumentRef | null>;
    savePdfDialog: (suggestedName: string) => Promise<string | null>;
    saveDocxAs: (workingCopyPath: TDocumentRef) => Promise<TDocumentRef | null>;
    readFile: (path: TDocumentRef) => Promise<Uint8Array>;
    readPdfPageLabelRanges: (path: TDocumentRef) => Promise<IPdfPageLabelRange[]>;
    readPdfOpeningPage: (path: TDocumentRef) => Promise<number | null>;
    statFile: (path: TDocumentRef) => Promise<{
        size: number;
        modifiedAt?: TEpochMs;
    }>;
    readFileRange: (path: TDocumentRef, offset: number, length: number) => Promise<Uint8Array>;
    createManagedTempFileHandle?: (path: TDocumentRef) => Promise<IManagedTempFileHandle>;
    releaseManagedTempFileHandle?: (leaseId: TLeaseId) => Promise<boolean>;
    parsePdfAnnotations: PdfAnnotationParse.TPdfAnnotationParse;
    getPdfOpeningGeometry?: (path: TDocumentRef) => Promise<TPlatformPdfOpeningGeometry | null>;
    getPdfNativePageSizes?: IPdfNativePageSizesCapability;
    getPdfPageDisplayList: IPdfPageDisplayListCapability;
    getPdfPageImage: IPdfPageImageCapability;
    getPdfViewerData: (path: TDocumentRef, options: TPlatformPdfViewerDataOptions) => Promise<TPdfViewerData>;
    getDocumentRevision: (path: TDocumentRef) => Promise<IDocumentRevisionInfo>;
    analyzePdfConformance: (path: TDocumentRef, options?: IPdfConformanceAnalysisOptions) => Promise<IPdfConformanceProfile>;
    printPdfData: (
        data: Uint8Array,
        fileName?: string,
        options?: IPdfDataPrintOptions,
    ) => Promise<{
        success: boolean;
        canceled?: boolean;
        error?: string;
        unsupportedReason?: TPlatformUnsupportedReason;
    }>;
    cancelPdfPrint?: (requestId: TRequestId) => Promise<{ canceled: boolean }>;
    printPdfPath: (
        path: TDocumentRef,
        fileName?: string,
        options?: IPdfPathPrintOptions,
    ) => Promise<{
        success: boolean;
        canceled?: boolean;
        error?: string;
        unsupportedReason?: TPlatformUnsupportedReason;
        layoutReport?: TPlatformPdfPrintLayoutReport;
    }>;
    onNativePrintDialogOpened?: (callback: (event: IPdfNativePrintDialogOpenedEvent) => void) => TMenuEventUnsubscribe;
    onPrintLayoutReport?: (callback: (event: TPlatformPdfPrintLayoutReportEvent) => void) => TMenuEventUnsubscribe;
    writeFile: (path: TDocumentRef, data: Uint8Array, options?: IDocumentMutationRevisionOptions) => Promise<boolean>;
    replaceWorkingCopyFromPath: (
        workingCopyPath: TDocumentRef,
        sourcePath: TDocumentRef,
        options?: IDocumentMutationRevisionOptions,
    ) => Promise<boolean>;
    createWorkingCopyFromData: (
        fileName: string,
        data: Uint8Array,
        originalPath?: TDocumentRef,
        password?: string,
    ) => Promise<TDocumentRef>;
    createWorkingCopyFromPath: (sourcePath: TDocumentRef, originalPath?: TDocumentRef, password?: string) => Promise<TDocumentRef>;
    saveFileStructured: (path: TDocumentRef, options?: IDocumentMutationRevisionOptions) => Promise<TPlatformDocumentSaveResult>;
    savePdfData: (
        path: TDocumentRef,
        data: Uint8Array,
        options?: IPdfSerializedSaveOptions,
        commitCallbacks?: IPdfSerializedCommitCallbacks,
    ) => Promise<IPdfValidationResult>;
    repairPdf?: (path: TDocumentRef, options?: IDocumentMutationRevisionOptions) => Promise<IPdfValidationResult>;
    optimizePdfForInteraction?: (path: TDocumentRef, options?: IDocumentMutationRevisionOptions) => Promise<IPdfValidationResult>;
    optimizePdfAsCopy?: (
        path: TDocumentRef,
        options: TPlatformPdfOptimizeOptions,
        requestId?: TRequestId,
        revisionOptions?: IDocumentMutationRevisionOptions,
    ) => Promise<TPlatformPdfOptimizeResult>;
    /**
     * Browser only. Opens the Save As picker synchronously, inside the
     * caller's user gesture, then resolves to an Optimize bound to the chosen
     * target, or null when the picker was canceled. Electron picks its target
     * in `optimizePdfAsCopy` itself and omits this.
     */
    prepareOptimizePdfAsCopy?: (nameFrom: TDocumentRef) => Promise<TPreparedPdfOptimizeCopy | null>;
    /** Where the document's bytes are and what its images and pages are like, read from its current revision. */
    inspectPdfForOptimization?: (
        path: TDocumentRef,
        revisionOptions?: IDocumentMutationRevisionOptions,
    ) => Promise<TPlatformPdfOptimizeInspection>;
    /**
     * Optimizes the document's current revision into a staged candidate and
     * writes nothing the reader sees. A `ready` candidate stays until it is
     * saved, discarded, or its window closes; `cancelPdfOptimize(requestId)`
     * ends the run.
     */
    prepareOptimizedPdfCandidate?: (
        path: TDocumentRef,
        options: TPlatformPdfOptimizeOptions,
        requestId?: TRequestId,
        revisionOptions?: IDocumentMutationRevisionOptions,
    ) => Promise<TPlatformPdfOptimizeCandidateResult>;
    /**
     * Saves a ready candidate as a copy the reader picks, when the document is
     * still at the revision the candidate was made from. Electron opens its
     * Save dialog here; the browser picks its target in
     * `prepareSaveOptimizedPdfCandidate`.
     */
    saveOptimizedPdfCandidate?: (
        path: TDocumentRef,
        candidateId: string,
        revisionOptions?: IDocumentMutationRevisionOptions,
    ) => Promise<TPlatformPdfOptimizeResult>;
    /**
     * Browser only. Opens the Save As picker synchronously, inside the
     * caller's user gesture, then resolves to a save bound to the chosen
     * target, or null when the picker was canceled.
     */
    prepareSaveOptimizedPdfCandidate?: (nameFrom: TDocumentRef) => Promise<TPreparedPdfOptimizeCandidateSave | null>;
    /** Removes a staged candidate; false when it was already gone. */
    discardOptimizedPdfCandidate?: (candidateId: string) => Promise<boolean>;
    /** Ends the `prepareOptimizedPdfCandidate` run started with `requestId`, removing what it staged. */
    cancelPdfOptimize?: (requestId: TRequestId) => Promise<{ canceled: boolean }>;
    /**
     * One page of the document and of a ready candidate, rendered the same
     * way without annotations, for comparing them; null when the page or
     * candidate is gone.
     */
    renderOptimizedPdfPreviewPair?: (
        path: TDocumentRef,
        candidateId: string,
        pageNumber: number,
    ) => Promise<TPlatformPdfOptimizePreviewPair | null>;
    /** A source-only sample of the inspected persisted revision, for a local JPEG draft. */
    capturePdfOptimizeDraftSample?: (
        path: TDocumentRef,
        pageNumber: number,
        requestId: TRequestId,
        revisionToken: TDocumentRevisionToken,
    ) => Promise<TPlatformPdfOptimizeDraftSample | null>;
    cancelPdfOptimizeDraftSample?: (requestId: TRequestId) => Promise<{ canceled: boolean }>;
    applyPdfNativeMutationsToWorkingCopy?: (
        path: TDocumentRef,
        mutations: IPdfNativeMutationSet,
        modifiedAt: TPdfDateString,
        options: IDocumentMutationRevisionOptions,
    ) => Promise<IPdfNativeSaveResult>;
    commitStagedPdfNativeMutations?: (
        path: TDocumentRef,
        stagedOutput: ITypedStagedArtifact,
        options?: IPdfNativeStagedCommitOptions,
    ) => Promise<IPdfNativeSaveResult>;
    /** Consume a native staged receipt as an uncommitted split snapshot. */
    cloneStagedPdfNativeMutationToWorkingCopy?: (stagedOutput: ITypedStagedArtifact, originalPath?: TDocumentRef) => Promise<TDocumentRef>;
    /** Consume a native staged receipt by replacing only the working copy. */
    replaceWorkingCopyFromStagedPdfNativeMutation?: (
        path: TDocumentRef,
        stagedOutput: ITypedStagedArtifact,
        options: IDocumentMutationRevisionOptions,
    ) => Promise<boolean>;
    validatePdfPath: (path: TDocumentRef, options?: TPlatformPdfPathValidationOptions) => Promise<IPdfValidationResult>;
    /**
     * Undo or redo: makes `revision`, one the document keeps for its undo history, current again. Nothing is
     * copied; the document stays the same document.
     */
    restoreDocumentRevision: (
        path: TDocumentRef,
        revision: TDocumentRevisionToken,
        options?: IDocumentMutationRevisionOptions,
    ) => Promise<IDocumentRevisionInfo>;
    /** The revisions the undo history names; the document keeps those and lets the others go. */
    retainDocumentRevisions: (path: TDocumentRef, revisions: TDocumentRevisionToken[]) => Promise<void>;
    cleanupFile: (path: TDocumentRef) => Promise<void>;
    /**
     * Pins `revision`, which must be the document's current one, as an immutable ref a later native read can name,
     * without copying it now: the bytes are copied only before a change to the document could alter them. Desktop
     * only; elsewhere a caller copies the document with `createWorkingCopyFromPath`.
     */
    pinDocumentRevision?: (path: TDocumentRef, revision: TDocumentRevisionToken) => Promise<TDocumentRef>;
    /** Ends a pin `pinDocumentRevision` returned, removing any copy it made. */
    releasePinnedDocumentRevision?: (pinnedRef: TDocumentRef) => Promise<void>;
    setWindowTitle: (title: string) => Promise<void>;
    openExport: (path: TDocumentRef) => Promise<boolean>;
    showItemInFolder: (path: TDocumentRef) => Promise<boolean>;
    /** Creates a blank whiteboard PDF this window may open, and returns it. */
    createWhiteboard: () => Promise<TDocumentRef>;
    /** A one-page blank PDF this window may insert into a whiteboard. */
    createWhiteboardPage: () => Promise<TDocumentRef>;
    onDocumentRevisionChanged: (callback: (event: IDocumentRevisionChangedEvent) => void) => TMenuEventUnsubscribe;
    /** Notifies browser storage that a document's first page is shown, so deferred background work may start. */
    notifyDocumentFirstPageRendered?: (paths: readonly TDocumentRef[]) => void;
    /** Subscribes to Save wait state while a writer waits for a deferred original-file content check to finish. */
    onDocumentBaselineCheckWaitChanged?: (callback: (event: IDocumentBaselineCheckWaitEvent) => void) => TMenuEventUnsubscribe;

    recentFiles: {
        get: () => Promise<IRecentFile[]>;
        remove: (path: TDocumentRef) => Promise<void>;
        /** Removes the entry when its file is gone; true when it did. */
        removeIfMissing: (path: TDocumentRef) => Promise<boolean>;
        clear: () => Promise<void>;
        /** The view a reader left this working copy's source at, while its bytes are unchanged. */
        readingView: (workingCopy: TDocumentRef) => Promise<IRecentReadingView | null>;
        /** Updates an existing Recent entry only; a forgotten file stays forgotten. */
        rememberReadingView: (workingCopy: TDocumentRef, view: IRecentReadingView) => Promise<undefined>;
    };

    /**
     * Synchronous native path extraction for file inputs. Browser File ingestion
     * for open/drop flows must use registerFilesForOpen so ingestion failures
     * reach the caller before a document ref is opened.
     */
    getPathForFile: (file: File) => TDocumentRef;
    /**
     * Synchronous native path extraction for file inputs. Browser File ingestion
     * for open/drop flows must use registerFilesForOpen so ingestion failures
     * reach the caller before document refs are opened.
     */
    getPathsForFiles: (files: File[]) => TDocumentRef[];
    registerFilesForOpen: (files: File[]) => Promise<TDocumentRef[]>;
    /** Combines picked files into a new working copy named `fileName`, written where it is stored; returns its path. */
    createCombinedPdfWorkingCopyFromFiles?: (
        files: File[],
        fileName: string,
        options?: ICreateCombinedPdfFromFilesOptions,
    ) => Promise<TDocumentRef>;
}

export interface IDocumentsPickerCapability extends Pick<
    IDocumentsFileCapability,
    | 'openDocumentDialog'
    | 'openCombineDialog'
    | 'openImageDialog'
    | 'getPathForFile'
    | 'getPathsForFiles'
    | 'registerFilesForOpen'
    | 'createCombinedPdfWorkingCopyFromFiles'
> {}

export interface IDocumentsOpenCapability extends Pick<
    IDocumentsFileCapability,
    'openDocumentDirect' | 'openDocumentDirectBatch' | 'cancelOpenDocumentDirectBatch' | 'forgetKeptOriginal'
> {
    onOpenDocumentDirectBatchProgress: (callback: (progress: TOpenDocumentDirectBatchProgress) => void) => TMenuEventUnsubscribe;
}

export interface IDocumentsWorkingCopyCapability extends Pick<
    IDocumentsFileCapability,
    | 'createWorkingCopyFromData'
    | 'createWorkingCopyFromPath'
    | 'parsePdfAnnotations'
    | 'restoreDocumentRevision'
    | 'retainDocumentRevisions'
    | 'cleanupFile'
    | 'pinDocumentRevision'
    | 'releasePinnedDocumentRevision'
> {}

export interface IDocumentsReadCapability extends Pick<
    IDocumentsFileCapability,
    | 'readFile'
    | 'readPdfPageLabelRanges'
    | 'readPdfOpeningPage'
    | 'statFile'
    | 'readFileRange'
    | 'createManagedTempFileHandle'
    | 'releaseManagedTempFileHandle'
    | 'getPdfOpeningGeometry'
    | 'getPdfNativePageSizes'
    | 'getPdfPageDisplayList'
    | 'getPdfPageImage'
    | 'getPdfViewerData'
    | 'getDocumentRevision'
    | 'onDocumentRevisionChanged'
    | 'notifyDocumentFirstPageRendered'
    | 'onDocumentBaselineCheckWaitChanged'
> {}

export interface IDocumentsPdfValidationCapability extends Pick<IDocumentsFileCapability, 'analyzePdfConformance' | 'validatePdfPath'> {}
/**
 * A renderer-local Optimize bound to the target its preparation picked: the
 * four `optimizePdfAsCopy` arguments and the request's cancel signal. Never
 * a worker or IPC wire shape.
 */
export type TPreparedPdfOptimizeCopy = (
    ...args: [...Parameters<NonNullable<IDocumentsFileCapability['optimizePdfAsCopy']>>, signal?: AbortSignal]
) => Promise<TPlatformPdfOptimizeResult>;
/**
 * A renderer-local save of an optimized candidate bound to the target its
 * preparation picked: the `saveOptimizedPdfCandidate` arguments. Never a
 * worker or IPC wire shape.
 */
export type TPreparedPdfOptimizeCandidateSave = (
    ...args: Parameters<NonNullable<IDocumentsFileCapability['saveOptimizedPdfCandidate']>>
) => Promise<TPlatformPdfOptimizeResult>;

export interface IDocumentsPdfExternalCapability extends Pick<
    IDocumentsFileCapability,
    'printPdfData' | 'cancelPdfPrint' | 'printPdfPath' | 'onNativePrintDialogOpened' | 'onPrintLayoutReport'
> {}
export interface IDocumentsPdfPersistenceCapability extends Pick<
    IDocumentsFileCapability,
    | 'savePdfAs'
    | 'savePdfDialog'
    | 'saveDocxAs'
    | 'writeFile'
    | 'replaceWorkingCopyFromPath'
    | 'saveFileStructured'
    | 'savePdfData'
    | 'repairPdf'
    | 'optimizePdfForInteraction'
    | 'optimizePdfAsCopy'
    | 'prepareOptimizePdfAsCopy'
    | 'inspectPdfForOptimization'
    | 'prepareOptimizedPdfCandidate'
    | 'saveOptimizedPdfCandidate'
    | 'prepareSaveOptimizedPdfCandidate'
    | 'discardOptimizedPdfCandidate'
    | 'cancelPdfOptimize'
    | 'renderOptimizedPdfPreviewPair'
    | 'capturePdfOptimizeDraftSample'
    | 'cancelPdfOptimizeDraftSample'
    | 'applyPdfNativeMutationsToWorkingCopy'
    | 'commitStagedPdfNativeMutations'
    | 'cloneStagedPdfNativeMutationToWorkingCopy'
    | 'replaceWorkingCopyFromStagedPdfNativeMutation'
> {}

export interface IDocumentsFileIoCapability extends IDocumentsReadCapability, IDocumentsPdfPersistenceCapability {}

export interface IDocumentsPdfCapability extends IDocumentsPdfValidationCapability, IDocumentsPdfExternalCapability {}

export interface IDocumentsRecentFilesCapability extends Pick<IDocumentsFileCapability, 'recentFiles'> {}

export interface IDocumentsWindowCapability extends Pick<
    IDocumentsFileCapability,
    'setWindowTitle' | 'showItemInFolder' | 'openExport' | 'createWhiteboard' | 'createWhiteboardPage'
> {}
