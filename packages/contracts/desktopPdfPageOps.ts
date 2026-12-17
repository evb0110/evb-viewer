import * as v from 'valibot';
import type { IClassifyPageImagesReport, IInspectPdfOptimizeReport, IOverlayTextInstructions } from '@contracts/browserPageOpsWriters';
import type {
    IRecompressImagesInstructions,
    ISplitPagesInstructions,
    RECOMPRESS_IMAGES_REPORT_SCHEMA,
    REPLACE_PAGE_IMAGES_REPORT_SCHEMA,
    SCAN_CLEANUP_PAGE_OPS_REPORT_SCHEMA,
} from '@contracts/browserPageOpsWriters';
import type { IPageGeometry } from '@contracts/decodePageGeometry';
import type {
    IPdfNativeMutationSet,
    IPdfNativePlacedImage,
    IPdfNativeTextBoxAppearanceMetadata,
    IPdfNativeTextBoxAppearanceRequest,
} from '@contracts/electronApiDocuments';
import type { TNativeErrorCode } from '@contracts/nativeErrors';
import type { IPdfNativeMutationContinuation, IPdfNativePlacedImageNativeToolPayload } from '@contracts/nativePdfMutations';
import type { TPdfAppendAdmission } from '@contracts/pdfAppendAdmission';
import type { PDF_OCR_TEXT_VISIBILITY_REPORT_SCHEMA } from '@contracts/pdfOcrTextVisibility';
import type { TPdfPageDisplayList } from '@contracts/pdfPageDisplayList';
import type { TPdfPageImageRequest, TPdfPageImageResult } from '@contracts/pdfPageImage';
import type { TPdfViewerData, TPdfViewerQuery } from '@contracts/pdfViewerData';
import type {
    IPdfConformanceFactsWire,
    IPdfPrintLayoutReportWire,
    TPdfDecryptOutcomeWire,
    TPdfNativeSaveReportWire,
} from '@contracts/pdfPageOpsWire.generated';
import type { ICropMargins } from '@contracts/shared';
import type { IWasmLinearMemorySample } from '@contracts/wasmLinearMemory';

/**
 * Typed Desktop PageOps requests. Each kind names one existing guest operation
 * (`OPERATION_CODES` in `browserPageOpsWasm.generated.ts`); the Desktop runner
 * encodes the binary frame, opens the host files and decodes the guest output
 * once. Page numbers are 1-based. Paths are absolute host paths the main
 * process already resolved; the guest never sees them.
 */

/** Which pages a Scan Cleanup inspection reads, in the compact form the guest takes. */
export type TScanCleanupInspectSelector =
    { kind: 'all' } | { kind: 'pages'; pages: readonly number[] } | { kind: 'range'; first: number; last: number };

/** One page of the Desktop OCR text layer: the page and the serialized structured layer file it gets. */
export interface IDesktopOcrTextLayerPage {
    pageNumber: number;
    /** Absolute path of the page's serialized `@contracts/ocrStructuredPageLayer` file. */
    source: string;
}

/** Desktop `replace-page-images`: replacement PDFs named by path, projected to source indices by the runner. */
export interface IDesktopReplacePageImagesInstructions {
    pages: readonly {
        pageNumber: number;
        replacement: string;
        replacementPageNumber: number;
    }[];
    maxByteRatio: number;
}

/** `ScanRasterRequest` in `native/pdf-page-ops/src/scan_cleanup_pdf.rs`. */
export interface IScanCleanupRasterInstructions {
    pageNumber: number;
    dpi: number;
    scaleTo?: number;
    renderBox: 'cropBox' | 'mediaBox';
    includeAnnotations?: boolean;
    nativeSamplesOnly?: boolean;
    preferNativeSamples?: boolean;
    slice?: { x: number; y: number; width: number; height: number };
    maxPixels: number;
    maxSourceImagePixels?: number;
}

/**
 * File-backed tiled P6 PPM raster request executed directly inside the PageOps
 * worker via `evb-pdf-tile.wasm`, streaming bounded RGB bands to `outputPath`
 * without transferring full-page RGBA buffers across worker IPC.
 */
export interface IRenderPdfPageTilePpmInstructions {
    pageNumber: number;
    dpi: number;
    box: {
        xPoints: number;
        yPoints: number;
        widthPoints: number;
        heightPoints: number;
    };
    rotation: 0 | 90 | 180 | 270;
    userUnit: number;
    widthPx: number;
    heightPx: number;
    renderBox: 'view' | 'media';
    intent: 'display' | 'print' | 'none';
    layerPolicy?: 'intent-usage' | 'pdf-default' | undefined;
    maxPixels: number;
    maxDimensionPx: number;
}

/** `ExtractMrcLayerRequest` in `native/pdf-page-ops/src/scan_cleanup_pdf.rs`. */
export interface IExtractMrcLayerInstructions {
    pageNumber: number;
    role: 'background' | 'foreground' | 'selectionMask';
    objectNumber: number;
    generationNumber: number;
    expectedFilter: string;
    expectedWidthPx: number;
    expectedHeightPx: number;
    expectedBitsPerComponent: number;
    expectedStreamLength: number;
    parentObjectNumber?: number | null;
    parentGenerationNumber?: number | null;
    expectedDecodePolarity?: string | null;
    expectedPlacement?: readonly [number, number, number, number, number, number] | null;
}

export type TMrcBackgroundFormat = 'png' | 'ppm';

/** `ExtractMrcDecodedRequest` in `native/pdf-page-ops/src/scan_cleanup_pdf.rs`. */
export interface IExtractMrcDecodedInstructions {
    pageNumber: number;
    layer: 'background' | 'foreground' | 'selectionMask';
    backgroundFormat?: TMrcBackgroundFormat;
    maxPixels?: number;
    maxMemoryBytes?: number;
}

/** Pixel and memory bounds of a decoded MRC tuple extraction. */
export interface IExtractMrcDecodedTupleBounds {
    maxPixels?: number;
    maxMemoryBytes?: number;
}

/**
 * A bounded mutation chunk as the engine reads it: no managed references, and
 * each placed image either inline (`bytesBase64`) or read from `bytesPath`,
 * which the runner passes as an out-of-band host source.
 */
export type TDesktopPageOpsMutations = Omit<IPdfNativeMutationSet, 'originalAppearanceSource' | 'placedImages'> & {
    continuation?: IPdfNativeMutationContinuation;
    placedImages?: Array<Omit<IPdfNativePlacedImage, 'source'> | IPdfNativePlacedImageNativeToolPayload>;
};

interface IInput {
    inputPath: string;
}

interface IInputOutput extends IInput {
    outputPath: string;
}

interface IPageSelection {
    /** Pages in caller order; duplicates are kept. */
    pages: readonly number[];
}

/** Maximum JSON payload size accepted from `readPageDisplayList` (1 MiB, excluding the 8-byte response header). */
export const PDF_PAGE_DISPLAY_LIST_MAX_JSON_BYTES = 1024 * 1024;
/** Maximum JSON catalog (outline, page labels, opening page) accepted from `readCatalog`; the walk stops at 100,000 nodes. */
export const PDF_CATALOG_MAX_JSON_BYTES = 64 * 1024 * 1024;
/** Maximum trailing JSON report size accepted from `decodePageImage` (64 KiB, excluding the 16-byte written header). */
export const PDF_PAGE_IMAGE_MAX_REPORT_BYTES = 64 * 1024;

export interface IDesktopPageOpsRequestMap {
    pageGeometry: IInput & { pageNumber: number };
    readPageDisplayList: IInput & { pageNumber: number };
    decodePageImage: IInput & { request: TPdfPageImageRequest };
    readViewerData: IInput & { query: TPdfViewerQuery };
    readCatalog: IInput;
    /** A bounded bookmark mutation chunk whose targets the catalog reader resolves. */
    readCatalogWithMutations: IInput & { mutations: TDesktopPageOpsMutations };
    conformance: IInput & { strict?: boolean; withMarkers?: boolean };
    conformanceMarkers: IInput;
    appendAdmission: IInput;
    pageSizes: IInputOutput & { metadataOnly?: boolean };
    annotationNameIndex: IInputOutput;
    embeddedShapeIndex: IInputOutput;
    parseAnnotations: IInputOutput & { modifiedAt: string; pages?: readonly number[] };
    ocrTextVisibility: IInput &
        IPageSelection & {
            stripEvbOcrIncrement?: boolean;
            withEvbOcrText?: boolean;
            sessionId?: number;
        };
    closeOcrTextVisibilitySession: { sessionId: number };
    classifyPageImages: IInput & { pages?: readonly number[] };
    inspectPdfOptimize: IInput;
    inspectScanCleanupPdf: IInput & { selector: TScanCleanupInspectSelector; sessionId?: number };
    closeScanCleanupSession: { sessionId: number };
    deletePages: IInputOutput & IPageSelection;
    extractPages: IInputOutput & IPageSelection;
    reorderPages: IInputOutput & IPageSelection;
    insertPages: IInputOutput & { sourcePaths: readonly [string]; afterPage: number };
    mergePages: IInputOutput & { sourcePaths: readonly string[] };
    saveMutations: IInputOutput & {
        mutations: TDesktopPageOpsMutations;
        modifiedAt: string;
        appearanceSourcePath?: string;
        /** `in-place` appends onto `inputPath` (which must equal `outputPath`); `staged` writes a sibling and renames. */
        mode: 'staged' | 'in-place';
    };
    crop: IInputOutput & IPageSelection & { margins: Omit<ICropMargins, 'physical'>; physical?: boolean };
    removeCrop: IInputOutput & IPageSelection;
    repairPageTree: IInputOutput;
    /**
     * The password's exact bytes. The worker client transfers its own copy to
     * the worker and both sides zero their copies when the request settles.
     */
    decrypt: IInputOutput & { passwordBytes?: Uint8Array };
    ocrTextLayer: IInputOutput & { instructions: { pages: readonly IDesktopOcrTextLayerPage[] } };
    replacePageImages: IInputOutput & { instructions: IDesktopReplacePageImagesInstructions };
    recompressImages: IInputOutput & { instructions: IRecompressImagesInstructions };
    splitPages: IInputOutput & { instructions: ISplitPagesInstructions };
    overlayText: IInputOutput & { sourcePath: string; instructions: IOverlayTextInstructions };
    printLayout: IInputOutput & { viewMode: string; orientation: string };
    textBoxAppearance: { request: IPdfNativeTextBoxAppearanceRequest };
    extractMrcLayer: IInputOutput & { instructions: IExtractMrcLayerInstructions };
    renderScanCleanupRaster: IInputOutput & {
        instructions: IScanCleanupRasterInstructions;
        sessionId?: number;
        keepPartials?: boolean;
    };
    renderPdfPageTilePpm: IInputOutput & {
        instructions: IRenderPdfPageTilePpmInstructions;
    };
    extractMrcDecoded: IInputOutput & {
        instructions: IExtractMrcDecodedInstructions;
        sessionId?: number;
        keepPartials?: boolean;
    };
    extractMrcDecodedTuple: IInput & {
        pageNumber: number;
        backgroundOutputPath: string;
        foregroundOutputPath: string;
        selectionMaskOutputPath: string;
        backgroundFormat?: TMrcBackgroundFormat;
        instructions?: IExtractMrcDecodedTupleBounds;
        sessionId?: number;
    };
}

export type TDesktopPageOpsKind = keyof IDesktopPageOpsRequestMap;

export type TDesktopPageOpsRequest<K extends TDesktopPageOpsKind = TDesktopPageOpsKind> = {
    [P in K]: { kind: P } & IDesktopPageOpsRequestMap[P];
}[K];

interface IWritten {
    written: true;
}

/** A writer that may decline to write: `written` is false when nothing got smaller or changed. */
interface IReportedWrite<TReport> {
    written: boolean;
    report: TReport;
}

/** A Scan Cleanup raster or MRC receipt; `partialPath` names the kept staging file when the caller asked for partials. */
export interface IScanCleanupWrittenReport {
    written: boolean;
    report: Readonly<Record<string, unknown>>;
    partialPath?: string;
}

export interface IDesktopPageOpsReplyMap {
    pageGeometry: IPageGeometry;
    readPageDisplayList: { commands: TPdfPageDisplayList | null };
    decodePageImage: TPdfPageImageResult;
    readViewerData: TPdfViewerData;
    /** The catalog record; callers keep only the parts they read. */
    readCatalog: Readonly<Record<string, unknown>>;
    /** The resolved metadata snapshot; callers decode it with their own untitled label. */
    readCatalogWithMutations: Readonly<Record<string, unknown>>;
    conformance: IPdfConformanceFactsWire;
    conformanceMarkers: Readonly<Record<string, unknown>>;
    appendAdmission: TPdfAppendAdmission;
    pageSizes: IWritten;
    annotationNameIndex: IWritten;
    embeddedShapeIndex: IWritten;
    parseAnnotations: IWritten;
    ocrTextVisibility: v.InferOutput<typeof PDF_OCR_TEXT_VISIBILITY_REPORT_SCHEMA>;
    closeOcrTextVisibilitySession: { closed: true };
    classifyPageImages: IClassifyPageImagesReport;
    inspectPdfOptimize: IInspectPdfOptimizeReport;
    /** The Scan Cleanup inspection record, decoded by the shared inspection parser. */
    inspectScanCleanupPdf: Readonly<Record<string, unknown>>;
    closeScanCleanupSession: { closed: true };
    deletePages: IWritten;
    extractPages: IWritten;
    reorderPages: IWritten;
    insertPages: IWritten;
    mergePages: IWritten;
    /** The save report; callers that need identity bindings decode it with `parseNativePdfSaveReport`. */
    saveMutations: { report: TPdfNativeSaveReportWire };
    crop: IWritten;
    removeCrop: IWritten;
    repairPageTree: IWritten;
    decrypt: TPdfDecryptOutcomeWire;
    ocrTextLayer: IWritten;
    replacePageImages: IReportedWrite<v.InferOutput<typeof REPLACE_PAGE_IMAGES_REPORT_SCHEMA>>;
    recompressImages: IReportedWrite<v.InferOutput<typeof RECOMPRESS_IMAGES_REPORT_SCHEMA>>;
    splitPages: IReportedWrite<v.InferOutput<typeof SCAN_CLEANUP_PAGE_OPS_REPORT_SCHEMA>>;
    overlayText: IReportedWrite<v.InferOutput<typeof SCAN_CLEANUP_PAGE_OPS_REPORT_SCHEMA>>;
    printLayout: IReportedWrite<IPdfPrintLayoutReportWire>;
    textBoxAppearance: { pdfBytes: Uint8Array; metadata: IPdfNativeTextBoxAppearanceMetadata };
    extractMrcLayer: IScanCleanupWrittenReport;
    renderScanCleanupRaster: IScanCleanupWrittenReport;
    renderPdfPageTilePpm: {
        written: true;
        width: number;
        height: number;
        byteLength: number;
    };
    extractMrcDecoded: IScanCleanupWrittenReport;
    /** The tuple receipt: `status: 'extracted'` with three verified partial receipts, or the guest's refusal. */
    extractMrcDecodedTuple: { report: Readonly<Record<string, unknown>> };
}

/** Memory telemetry every reply carries (PW-02a). */
export interface IDesktopPageOpsReplyMemory extends IWasmLinearMemorySample {
    /** Effective limit after the worker has applied the request's session changes. */
    retirementLimitBytes: number;
    /** Includes an invalidated instance whose backing memory may still reside in the worker. */
    retireWorker: boolean;
}

export type TDesktopPageOpsReply<K extends TDesktopPageOpsKind = TDesktopPageOpsKind> = {
    [P in K]:
        | ({ id: number; kind: P; ok: true; data: IDesktopPageOpsReplyMap[P] } & Partial<IDesktopPageOpsReplyMemory>)
        | ({ id: number; kind: P; ok: false; nativeErrorCode?: TNativeErrorCode; error: string } & Partial<IDesktopPageOpsReplyMemory>);
}[K];

/** The two engine sessions a Desktop PageOps worker can hold, keyed by request kind. */
export type TDesktopPageOpsSessionNamespace = 'ocr-visibility' | 'scan-cleanup-inspect';

/** Where a request's session lives, so the client routes it to the worker that holds it. */
export function getDesktopPageOpsSessionAffinity(
    request: TDesktopPageOpsRequest,
): { namespace: TDesktopPageOpsSessionNamespace; sessionId: number; closes: boolean } | null {
    switch (request.kind) {
        case 'ocrTextVisibility':
            return request.sessionId === undefined ? null : { namespace: 'ocr-visibility', sessionId: request.sessionId, closes: false };
        case 'closeOcrTextVisibilitySession':
            return { namespace: 'ocr-visibility', sessionId: request.sessionId, closes: true };
        case 'inspectScanCleanupPdf':
        case 'renderScanCleanupRaster':
        case 'extractMrcDecoded':
        case 'extractMrcDecodedTuple':
            return request.sessionId === undefined
                ? null
                : { namespace: 'scan-cleanup-inspect', sessionId: request.sessionId, closes: false };
        case 'closeScanCleanupSession':
            return { namespace: 'scan-cleanup-inspect', sessionId: request.sessionId, closes: true };
        default:
            return null;
    }
}

/** PDF conformance facts, as `conformance` returns them. */
export const PDF_CONFORMANCE_FACTS_SCHEMA = v.object({
    isSigned: v.boolean(),
    isEncrypted: v.boolean(),
    isTagged: v.boolean(),
    hasAcroForm: v.boolean(),
    hasXfa: v.boolean(),
    hasAcroFormFields: v.nullable(v.boolean()),
    needsRendering: v.nullable(v.boolean()),
    pdfaLevel: v.nullable(v.string()),
    pdfaMetadataReason: v.picklist(['present', 'absent', 'no-claim', 'too-large', 'malformed']),
}) satisfies v.GenericSchema<unknown, IPdfConformanceFactsWire>;

const POSITIVE_FINITE_NUMBER_SCHEMA = v.pipe(
    v.number(),
    v.finite(),
    v.check((value) => value > 0, 'Must be a positive finite number'),
);

const POSITIVE_SAFE_INT_SCHEMA = v.pipe(v.number(), v.safeInteger(), v.minValue(1));

export const RENDER_PDF_PAGE_TILE_PPM_INSTRUCTIONS_SCHEMA = v.strictObject({
    pageNumber: POSITIVE_SAFE_INT_SCHEMA,
    dpi: POSITIVE_FINITE_NUMBER_SCHEMA,
    box: v.strictObject({
        xPoints: v.pipe(v.number(), v.finite()),
        yPoints: v.pipe(v.number(), v.finite()),
        widthPoints: POSITIVE_FINITE_NUMBER_SCHEMA,
        heightPoints: POSITIVE_FINITE_NUMBER_SCHEMA,
    }),
    rotation: v.picklist([0, 90, 180, 270]),
    userUnit: POSITIVE_FINITE_NUMBER_SCHEMA,
    widthPx: POSITIVE_SAFE_INT_SCHEMA,
    heightPx: POSITIVE_SAFE_INT_SCHEMA,
    renderBox: v.picklist(['view', 'media']),
    intent: v.picklist(['display', 'print', 'none']),
    layerPolicy: v.optional(v.picklist(['intent-usage', 'pdf-default'])),
    maxPixels: POSITIVE_SAFE_INT_SCHEMA,
    maxDimensionPx: POSITIVE_SAFE_INT_SCHEMA,
}) satisfies v.GenericSchema<unknown, IRenderPdfPageTilePpmInstructions>;
