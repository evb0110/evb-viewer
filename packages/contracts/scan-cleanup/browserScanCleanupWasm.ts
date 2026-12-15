import * as v from 'valibot';
import {
    SCAN_CLEANUP_WASM_ATTACHMENT_ANALYSIS,
    SCAN_CLEANUP_WASM_ATTACHMENT_DETAIL_BASE_CLEANED,
    SCAN_CLEANUP_WASM_ATTACHMENT_DETAIL_BASE_METADATA,
    SCAN_CLEANUP_WASM_ATTACHMENT_DETAIL_BASE_SOURCE,
    SCAN_CLEANUP_WASM_ATTACHMENT_HEADER_BYTES,
    SCAN_CLEANUP_WASM_ATTACHMENT_INPUT,
    SCAN_CLEANUP_WASM_ATTACHMENT_TRUSTED_FOREGROUND_SELECTION,
    SCAN_CLEANUP_WASM_ATTACHMENT_TRUSTED_MRC_BACKGROUND,
    SCAN_CLEANUP_WASM_MAX_INK_PRIOR_SAMPLES,
    SCAN_CLEANUP_WASM_MAX_REQUEST_JSON_BYTES,
    SCAN_CLEANUP_WASM_OP_ANALYZE_OCR_LAYOUT,
    SCAN_CLEANUP_WASM_OP_ANALYZE_PAGE,
    SCAN_CLEANUP_WASM_OP_ANALYZE_TABLE_GRID,
    SCAN_CLEANUP_WASM_OP_DETECT_ORIENTATION,
    SCAN_CLEANUP_WASM_OP_PLAN_ANALYSIS,
    SCAN_CLEANUP_WASM_OP_REDUCE_INK_PRIOR,
    SCAN_CLEANUP_WASM_OP_RENDER_PAGE,
    SCAN_CLEANUP_WASM_OP_SAMPLE_INK,
    SCAN_CLEANUP_WASM_OUTPUT_HEADER_BYTES,
    SCAN_CLEANUP_WASM_PLANE_ENCODING_PBM,
    SCAN_CLEANUP_WASM_PLANE_ENCODING_PGM,
    SCAN_CLEANUP_WASM_PLANE_ENCODING_PNG,
    SCAN_CLEANUP_WASM_PLANE_ENCODING_PPM,
    SCAN_CLEANUP_WASM_PLANE_ENCODING_RAW,
    SCAN_CLEANUP_WASM_PLANE_HEADER_BYTES,
    SCAN_CLEANUP_WASM_PLANE_KIND_BILEVEL1,
    SCAN_CLEANUP_WASM_PLANE_KIND_GRAY8,
    SCAN_CLEANUP_WASM_PLANE_KIND_RGB8,
    SCAN_CLEANUP_WASM_PLANE_ROLE_BACKGROUND,
    SCAN_CLEANUP_WASM_PLANE_ROLE_BILEVEL,
    SCAN_CLEANUP_WASM_PLANE_ROLE_COMPOSITE,
    SCAN_CLEANUP_WASM_PLANE_ROLE_FOREGROUND_ALPHA,
    SCAN_CLEANUP_WASM_PLANE_ROLE_FOREGROUND_MASK,
    SCAN_CLEANUP_WASM_PLANE_ROLE_PICTURE_MASK,
    SCAN_CLEANUP_WASM_PLANE_ROLE_TONE_PRESERVATION_ALPHA,
    SCAN_CLEANUP_WASM_PLANES_ENCODED,
    SCAN_CLEANUP_WASM_PLANES_RAW,
    SCAN_CLEANUP_WASM_REQUEST_HEADER_BYTES,
    SCAN_CLEANUP_WASM_REQUEST_MAGIC,
    SCAN_CLEANUP_WASM_REQUEST_VERSION,
    SCAN_CLEANUP_WASM_RESULT_HEADER_BYTES,
    SCAN_CLEANUP_WASM_SUB_PAGE_STAGE_ANALYZE,
    SCAN_CLEANUP_WASM_SUB_PAGE_STAGE_BACKGROUND,
    SCAN_CLEANUP_WASM_SUB_PAGE_STAGE_DECODE,
    SCAN_CLEANUP_WASM_SUB_PAGE_STAGE_DESKEW,
    SCAN_CLEANUP_WASM_SUB_PAGE_STAGE_ENCODE,
    SCAN_CLEANUP_WASM_SUB_PAGE_STAGE_RENDER,
} from '@contracts/scan-cleanup/browserScanCleanupWasm.generated';
import {
    decodeNativeScanCleanupOutputMetadataJson,
    decodeNativeScanCleanupPageResult,
    decodeScanCleanupAnalyzeDetails,
    decodeScanCleanupPlanAnalysisDetails,
    InvalidScanCleanupNativeArtifactError,
    type INativeScanCleanupPageArtifactMetadataV3,
    type TNativeScanCleanupOutputArtifactMetadataV3,
} from '@contracts/scan-cleanup/nativeArtifactCodecs';
import { NATIVE_SCAN_CLEANUP_DOCUMENT_INK_PRIOR_SCHEMA } from '@contracts/scan-cleanup/nativeProtocolV3';
import {
    decodeOcrOrientationPrediction,
    decodeOcrPageLayoutAnalysis,
    decodeOcrTableGridAnalysis,
    type IOcrOrientationPrediction,
    type IOcrPageLayoutAnalysis,
    type IOcrTableGridAnalysis,
    type IOcrTableWordBox,
} from '@contracts/ocrPageLayout';
import type {
    AnalysisJob,
    DetailRenderGeometry,
    DocumentInkSample,
    ReconciliationCandidate,
    ResolvedDocumentInkPrior,
    SubPageStage,
    WasmAnalyzePageRequestV2,
    WasmPlanAnalysisRequestV3,
    WasmReduceInkPriorRequestV3,
    WasmRenderInkConsistencyV3,
    WasmRenderPageRequestV2,
    WasmSampleInkRequestV3,
} from '@contracts/scan-cleanup/nativeWire.generated';

/**
 * A page raster as the engine reads it: PNG, or binary PPM (P6), told apart by
 * signature exactly as the CLI's file readers do.
 */
export type TScanCleanupEncodedRaster = Uint8Array;

/** What a plane is: the files a desktop manifest output can publish. */
export type TScanCleanupWasmPlaneRole =
    'composite' | 'bilevel' | 'background' | 'foreground-mask' | 'foreground-alpha' | 'picture-mask' | 'tone-preservation-alpha';
export type TScanCleanupWasmPlaneKind = 'gray8' | 'rgb8' | 'bilevel1';
export type TScanCleanupWasmPlaneEncoding = 'raw' | 'png' | 'pbm' | 'ppm' | 'pgm';
/** How a preview's composite comes back: pixels, or the CLI's PNG bytes. */
export type TScanCleanupWasmPreviewEncoding = Extract<TScanCleanupWasmPlaneEncoding, 'raw' | 'png'>;
/** How a render's planes come back: pixels, or each plane's CLI file bytes. */
export type TScanCleanupWasmRequestedPlanes = 'raw' | 'encoded';

/**
 * One plane's pixels. Raw planes are row-major with no padding: one byte per
 * pixel for gray8, three for rgb8, and for bilevel1 packed rows of
 * `ceil(width / 8)` bytes, most significant bit first, one for black, as in a
 * PBM P4 payload. Encoded planes are the exact bytes the CLI writes to that
 * plane's destination file.
 */
export interface IScanCleanupWasmPlane {
    role: TScanCleanupWasmPlaneRole;
    kind: TScanCleanupWasmPlaneKind;
    encoding: TScanCleanupWasmPlaneEncoding;
    width: number;
    height: number;
    data: Uint8Array<ArrayBuffer>;
}

/** One output of a preview: its composite. */
export interface IScanCleanupWasmOutput {
    /** The metadata JSON exactly as the CLI writes it beside its output. */
    metadataJson: string;
    metadata: TNativeScanCleanupOutputArtifactMetadataV3;
    plane: IScanCleanupWasmPlane;
}

/** One output of a render: every plane its destination took. */
export interface IScanCleanupWasmRenderedOutput {
    /** The metadata JSON exactly as the CLI's manifest run leaves it. */
    metadataJson: string;
    metadata: TNativeScanCleanupOutputArtifactMetadataV3;
    planes: IScanCleanupWasmPlane[];
}

export interface IScanCleanupWasmPageResult {
    /** The page result JSON exactly as an analyze or render manifest writes it. */
    pageMetadataJson: string;
    pageMetadata: INativeScanCleanupPageArtifactMetadataV3;
}

export interface IScanCleanupWasmRenderPreviewResult extends IScanCleanupWasmPageResult {
    outputs: IScanCleanupWasmOutput[];
    orientation?: IOcrOrientationPrediction;
    layoutAnalysis?: IOcrPageLayoutAnalysis;
}

export interface IScanCleanupWasmRenderPageResult extends IScanCleanupWasmPageResult {
    outputs: IScanCleanupWasmRenderedOutput[];
    orientation?: IOcrOrientationPrediction;
    layoutAnalysis?: IOcrPageLayoutAnalysis;
}

/**
 * The fixed analysis plane that owns a render's decisions: the input itself,
 * or a separate raster, at its own resolution.
 */
export type TScanCleanupWasmAnalysisPlane =
    | {
          source: 'input';
          dpi: number;
      }
    | {
          source: 'raster';
          raster: TScanCleanupEncodedRaster;
          dpi: number;
      };

/**
 * A compact MRC page's extracted layers. The selection is a raster, or the PDF
 * JBIG2 generic region the CLI reads from a `.jb2e` file.
 */
export interface IScanCleanupWasmTrustedMrcLayers {
    selection: Uint8Array;
    selectionEncoding: 'raster' | 'jbig2';
    background: TScanCleanupEncodedRaster;
}

/** The base preview a detail render refines. */
export interface IScanCleanupWasmDetailBase {
    geometry: DetailRenderGeometry;
    /** The base output's metadata JSON, as its render returned it. */
    baseMetadataJson: string;
    baseSource: TScanCleanupEncodedRaster;
    baseCleaned?: TScanCleanupEncodedRaster;
}

type TRenderPage = Omit<WasmRenderPageRequestV2, 'analysisDpi' | 'analysisIsInput' | 'trustedForegroundJbig2' | 'detailRenderPlan'>;

/**
 * Renders one page as a one-page desktop render manifest does: a preview, or
 * a final render with a matched canvas, separable layers, bilevel, picture and
 * tone planes for the destinations `page.outputs` lists.
 */
export interface IScanCleanupWasmRenderPageRequest {
    input: TScanCleanupEncodedRaster;
    page: TRenderPage;
    analysisPlane?: TScanCleanupWasmAnalysisPlane;
    trustedMrc?: IScanCleanupWasmTrustedMrcLayers;
    detail?: IScanCleanupWasmDetailBase;
    planes: TScanCleanupWasmRequestedPlanes;
}

/**
 * Renders one page as the desktop preview and OCR preprocessing do: every
 * output's composite and no separable layers.
 */
export interface IScanCleanupWasmRenderPreviewRequest {
    input: TScanCleanupEncodedRaster;
    page: Omit<TRenderPage, 'renderMode' | 'outputs'>;
    analysisPlane?: TScanCleanupWasmAnalysisPlane;
    trustedMrc?: IScanCleanupWasmTrustedMrcLayers;
    detail?: IScanCleanupWasmDetailBase;
    planeEncoding: TScanCleanupWasmPreviewEncoding;
}

/** Analyzes one page as an analyze manifest's first pass, or its rerun, does. */
export interface IScanCleanupWasmAnalyzeRequest {
    input: TScanCleanupEncodedRaster;
    page: WasmAnalyzePageRequestV2;
}

/** An analysis, and what document reconciliation reads from its page. */
export interface IScanCleanupWasmAnalyzeResult extends IScanCleanupWasmPageResult {
    reconciliation: ReconciliationCandidate;
}

/**
 * One analyze manifest's pages and the analyses its plan asked for so far. A
 * record is an analyze result handed back unchanged, or a declined alternate.
 */
export type TScanCleanupWasmPlanAnalysisRequest = WasmPlanAnalysisRequestV3;

/** The analyses the engine needs next, or every page's finished metadata. */
export type TScanCleanupWasmPlanAnalysisResult =
    | {
          kind: 'analyze';
          jobs: AnalysisJob[];
      }
    | {
          kind: 'finished';
          pages: IScanCleanupWasmPageResult[];
      };

export type TScanCleanupWasmDocumentInkSample = DocumentInkSample;
export type TScanCleanupWasmDocumentInkPrior = ResolvedDocumentInkPrior;
export type TScanCleanupWasmRenderInkConsistency = WasmRenderInkConsistencyV3;

/** Samples one producer MRC page for document-wide ink calibration. */
export interface IScanCleanupWasmSampleInkRequest {
    page: Omit<WasmSampleInkRequestV3, 'trustedForegroundJbig2'>;
    trustedMrc: IScanCleanupWasmTrustedMrcLayers;
}

/** One sampled producer MRC page, or null when ineligible, incomplete, or carrying no body text. */
export interface IScanCleanupWasmSampleInkResult {
    sample: DocumentInkSample | null;
}

/** Reduces page ink samples into a document-level ink prior. */
export type TScanCleanupWasmReduceInkPriorRequest = WasmReduceInkPriorRequestV3;

/** Resolved document-level ink prior returned by reduction. */
export interface IScanCleanupWasmReduceInkPriorResult {
    documentInkPrior: ResolvedDocumentInkPrior;
}

/** Requests `PageLayoutNet` semantic layout analysis on one OCR page raster (engine op 6). */
export interface IScanCleanupWasmAnalyzeOcrLayoutRequest {
    input: TScanCleanupEncodedRaster;
    sourcePageIndex?: number;
}

/** Requests `TableGridNet` split-and-merge analysis on one normalized table region (engine op 7). */
export interface IScanCleanupWasmAnalyzeTableGridRequest {
    input: TScanCleanupEncodedRaster;
    tableBbox: readonly [number, number, number, number];
    words?: readonly IOcrTableWordBox[];
    sourcePageIndex?: number;
}

/** Requests `OrientationNet` 4-way orientation detection on one OCR page raster (engine op 8). */
export interface IScanCleanupWasmDetectOrientationRequest {
    input: TScanCleanupEncodedRaster;
    sourcePageIndex?: number;
}

/** Result-frame plane codes, shared with the Desktop engine call core. */
export const SCAN_CLEANUP_WASM_PLANE_ROLES: ReadonlyMap<number, TScanCleanupWasmPlaneRole> = new Map([
    [SCAN_CLEANUP_WASM_PLANE_ROLE_COMPOSITE, 'composite'],
    [SCAN_CLEANUP_WASM_PLANE_ROLE_BILEVEL, 'bilevel'],
    [SCAN_CLEANUP_WASM_PLANE_ROLE_BACKGROUND, 'background'],
    [SCAN_CLEANUP_WASM_PLANE_ROLE_FOREGROUND_MASK, 'foreground-mask'],
    [SCAN_CLEANUP_WASM_PLANE_ROLE_FOREGROUND_ALPHA, 'foreground-alpha'],
    [SCAN_CLEANUP_WASM_PLANE_ROLE_PICTURE_MASK, 'picture-mask'],
    [SCAN_CLEANUP_WASM_PLANE_ROLE_TONE_PRESERVATION_ALPHA, 'tone-preservation-alpha'],
]);
export const SCAN_CLEANUP_WASM_PLANE_KINDS: ReadonlyMap<number, TScanCleanupWasmPlaneKind> = new Map([
    [SCAN_CLEANUP_WASM_PLANE_KIND_GRAY8, 'gray8'],
    [SCAN_CLEANUP_WASM_PLANE_KIND_RGB8, 'rgb8'],
    [SCAN_CLEANUP_WASM_PLANE_KIND_BILEVEL1, 'bilevel1'],
]);
export const SCAN_CLEANUP_WASM_PLANE_ENCODINGS: ReadonlyMap<number, TScanCleanupWasmPlaneEncoding> = new Map([
    [SCAN_CLEANUP_WASM_PLANE_ENCODING_RAW, 'raw'],
    [SCAN_CLEANUP_WASM_PLANE_ENCODING_PNG, 'png'],
    [SCAN_CLEANUP_WASM_PLANE_ENCODING_PBM, 'pbm'],
    [SCAN_CLEANUP_WASM_PLANE_ENCODING_PPM, 'ppm'],
    [SCAN_CLEANUP_WASM_PLANE_ENCODING_PGM, 'pgm'],
]);
const REQUESTED_PLANES: Record<TScanCleanupWasmRequestedPlanes, number> = {
    raw: SCAN_CLEANUP_WASM_PLANES_RAW,
    encoded: SCAN_CLEANUP_WASM_PLANES_ENCODED,
};
const SUB_PAGE_STAGES = new Map<number, SubPageStage>([
    [SCAN_CLEANUP_WASM_SUB_PAGE_STAGE_DECODE, 'decode'],
    [SCAN_CLEANUP_WASM_SUB_PAGE_STAGE_BACKGROUND, 'background'],
    [SCAN_CLEANUP_WASM_SUB_PAGE_STAGE_ANALYZE, 'analyze'],
    [SCAN_CLEANUP_WASM_SUB_PAGE_STAGE_DESKEW, 'deskew'],
    [SCAN_CLEANUP_WASM_SUB_PAGE_STAGE_RENDER, 'render'],
    [SCAN_CLEANUP_WASM_SUB_PAGE_STAGE_ENCODE, 'encode'],
]);

export interface IScanCleanupWasmSubPageProgress {
    stage: SubPageStage;
    completed: number;
    total: number;
}

export function decodeScanCleanupWasmSubPageStage(code: number): SubPageStage | null {
    return SUB_PAGE_STAGES.get(code) ?? null;
}
const U32_MAX = 0xffff_ffff;
const UTF8_ENCODER = new TextEncoder();
const REQUEST_MAGIC_BYTES = UTF8_ENCODER.encode(SCAN_CLEANUP_WASM_REQUEST_MAGIC);

export class InvalidScanCleanupWasmResultError extends Error {
    constructor(message: string) {
        super(`The browser cleanup engine returned malformed output: ${message}`);
        this.name = 'InvalidScanCleanupWasmResultError';
    }
}

type TAttachment = readonly [role: number, bytes: Uint8Array | undefined];
type TPresentAttachment = readonly [role: number, bytes: Uint8Array];

/** A validated scan-cleanup WASM request frame ready to measure and write into linear memory. */
export interface IScanCleanupWasmPreparedRequestFrame {
    readonly operation: number;
    readonly planes: number;
    readonly json: Uint8Array;
    readonly attachments: readonly TPresentAttachment[];
}

export function measureScanCleanupWasmRequestFrameBytes(frame: IScanCleanupWasmPreparedRequestFrame): number {
    if (frame.json.byteLength > SCAN_CLEANUP_WASM_MAX_REQUEST_JSON_BYTES) {
        throw new RangeError('Scan-cleanup request JSON exceeds its admission ceiling');
    }
    let payloadBytes = frame.json.byteLength;
    for (const [, bytes] of frame.attachments) {
        if (bytes.byteLength > U32_MAX) {
            throw new RangeError('Scan-cleanup attachment exceeds the 32-bit frame field');
        }
        payloadBytes += bytes.byteLength;
    }
    const headerBytes = SCAN_CLEANUP_WASM_REQUEST_HEADER_BYTES + frame.attachments.length * SCAN_CLEANUP_WASM_ATTACHMENT_HEADER_BYTES;
    const totalBytes = headerBytes + payloadBytes;
    if (!Number.isSafeInteger(totalBytes)) {
        throw new RangeError('Scan-cleanup request frame size overflows safe integer bounds');
    }
    return totalBytes;
}

export function writeScanCleanupWasmRequestFrameInto(frame: IScanCleanupWasmPreparedRequestFrame, target: Uint8Array): void {
    const expectedBytes = measureScanCleanupWasmRequestFrameBytes(frame);
    if (target.byteLength !== expectedBytes) {
        throw new RangeError(
            `Scan-cleanup request frame target length ${String(target.byteLength)} does not match expected ${String(expectedBytes)}`,
        );
    }
    target.set(REQUEST_MAGIC_BYTES, 0);
    const view = new DataView(target.buffer, target.byteOffset, target.byteLength);
    let offset = REQUEST_MAGIC_BYTES.byteLength;
    const write = (value: number) => {
        view.setUint32(offset, value, true);
        offset += 4;
    };
    for (const value of [
        SCAN_CLEANUP_WASM_REQUEST_VERSION,
        frame.operation,
        frame.planes,
        frame.json.byteLength,
        frame.attachments.length,
    ]) {
        write(value);
    }
    for (const [role, bytes] of frame.attachments) {
        write(role);
        write(bytes.byteLength);
    }
    target.set(frame.json, offset);
    offset += frame.json.byteLength;
    for (const [, bytes] of frame.attachments) {
        target.set(bytes, offset);
        offset += bytes.byteLength;
    }
}

function prepareFrame(
    operation: number,
    planes: number,
    request: object,
    attachments: readonly TAttachment[] = [],
): IScanCleanupWasmPreparedRequestFrame {
    const json = UTF8_ENCODER.encode(JSON.stringify(request));
    const present = attachments.filter((entry): entry is TPresentAttachment => entry[1] !== undefined);
    const prepared: IScanCleanupWasmPreparedRequestFrame = {
        operation,
        planes,
        json,
        attachments: present,
    };
    measureScanCleanupWasmRequestFrameBytes(prepared);
    return prepared;
}

function materializeFrame(frame: IScanCleanupWasmPreparedRequestFrame): Uint8Array<ArrayBuffer> {
    const buffer = new Uint8Array(measureScanCleanupWasmRequestFrameBytes(frame));
    writeScanCleanupWasmRequestFrameInto(frame, buffer);
    return buffer;
}

function renderAttachments(request: {
    input: Uint8Array;
    analysisPlane?: TScanCleanupWasmAnalysisPlane;
    trustedMrc?: IScanCleanupWasmTrustedMrcLayers;
    detail?: IScanCleanupWasmDetailBase;
}): TAttachment[] {
    const plane = request.analysisPlane;
    return [
        [SCAN_CLEANUP_WASM_ATTACHMENT_INPUT, request.input],
        [SCAN_CLEANUP_WASM_ATTACHMENT_ANALYSIS, plane?.source === 'raster' ? plane.raster : undefined],
        [SCAN_CLEANUP_WASM_ATTACHMENT_TRUSTED_FOREGROUND_SELECTION, request.trustedMrc?.selection],
        [SCAN_CLEANUP_WASM_ATTACHMENT_TRUSTED_MRC_BACKGROUND, request.trustedMrc?.background],
        [
            SCAN_CLEANUP_WASM_ATTACHMENT_DETAIL_BASE_METADATA,
            request.detail === undefined ? undefined : UTF8_ENCODER.encode(request.detail.baseMetadataJson),
        ],
        [SCAN_CLEANUP_WASM_ATTACHMENT_DETAIL_BASE_SOURCE, request.detail?.baseSource],
        [SCAN_CLEANUP_WASM_ATTACHMENT_DETAIL_BASE_CLEANED, request.detail?.baseCleaned],
    ];
}

function renderPage(request: Omit<IScanCleanupWasmRenderPageRequest, 'planes'>): WasmRenderPageRequestV2 {
    const plane = request.analysisPlane;
    return {
        ...request.page,
        ...(plane === undefined ? {} : { analysisDpi: plane.dpi }),
        ...(plane?.source === 'input' ? { analysisIsInput: true } : {}),
        ...(request.trustedMrc?.selectionEncoding === 'jbig2' ? { trustedForegroundJbig2: true } : {}),
        ...(request.detail === undefined ? {} : { detailRenderPlan: request.detail.geometry }),
        ...(request.page.inkConsistency === undefined ? {} : { inkConsistency: request.page.inkConsistency }),
    };
}

export function prepareScanCleanupWasmRenderPageRequest(request: IScanCleanupWasmRenderPageRequest): IScanCleanupWasmPreparedRequestFrame {
    return prepareFrame(
        SCAN_CLEANUP_WASM_OP_RENDER_PAGE,
        REQUESTED_PLANES[request.planes],
        renderPage(request),
        renderAttachments(request),
    );
}

export function encodeScanCleanupWasmRenderPageRequest(request: IScanCleanupWasmRenderPageRequest) {
    return materializeFrame(prepareScanCleanupWasmRenderPageRequest(request));
}

export function prepareScanCleanupWasmRenderPreviewRequest(
    request: IScanCleanupWasmRenderPreviewRequest,
): IScanCleanupWasmPreparedRequestFrame {
    return prepareFrame(
        SCAN_CLEANUP_WASM_OP_RENDER_PAGE,
        REQUESTED_PLANES[request.planeEncoding === 'png' ? 'encoded' : 'raw'],
        renderPage({
            ...request,
            page: {
                ...request.page,
                renderMode: 'preview',
            },
        }),
        renderAttachments(request),
    );
}

export function encodeScanCleanupWasmRenderPreviewRequest(request: IScanCleanupWasmRenderPreviewRequest) {
    return materializeFrame(prepareScanCleanupWasmRenderPreviewRequest(request));
}

export function prepareScanCleanupWasmAnalyzeRequest(request: IScanCleanupWasmAnalyzeRequest): IScanCleanupWasmPreparedRequestFrame {
    return prepareFrame(SCAN_CLEANUP_WASM_OP_ANALYZE_PAGE, SCAN_CLEANUP_WASM_PLANES_RAW, request.page, [
        [SCAN_CLEANUP_WASM_ATTACHMENT_INPUT, request.input],
    ]);
}

export function encodeScanCleanupWasmAnalyzeRequest(request: IScanCleanupWasmAnalyzeRequest) {
    return materializeFrame(prepareScanCleanupWasmAnalyzeRequest(request));
}

export function prepareScanCleanupWasmPlanAnalysisRequest(
    request: TScanCleanupWasmPlanAnalysisRequest,
): IScanCleanupWasmPreparedRequestFrame {
    return prepareFrame(SCAN_CLEANUP_WASM_OP_PLAN_ANALYSIS, SCAN_CLEANUP_WASM_PLANES_RAW, request);
}

export function encodeScanCleanupWasmPlanAnalysisRequest(request: TScanCleanupWasmPlanAnalysisRequest) {
    return materializeFrame(prepareScanCleanupWasmPlanAnalysisRequest(request));
}

export function prepareScanCleanupWasmSampleInkRequest(request: IScanCleanupWasmSampleInkRequest): IScanCleanupWasmPreparedRequestFrame {
    const payload: WasmSampleInkRequestV3 = {
        ...request.page,
        ...(request.trustedMrc.selectionEncoding === 'jbig2' ? { trustedForegroundJbig2: true } : {}),
    };
    return prepareFrame(SCAN_CLEANUP_WASM_OP_SAMPLE_INK, SCAN_CLEANUP_WASM_PLANES_RAW, payload, [
        [SCAN_CLEANUP_WASM_ATTACHMENT_TRUSTED_FOREGROUND_SELECTION, request.trustedMrc.selection],
        [SCAN_CLEANUP_WASM_ATTACHMENT_TRUSTED_MRC_BACKGROUND, request.trustedMrc.background],
    ]);
}

export function encodeScanCleanupWasmSampleInkRequest(request: IScanCleanupWasmSampleInkRequest) {
    return materializeFrame(prepareScanCleanupWasmSampleInkRequest(request));
}

export function prepareScanCleanupWasmReduceInkPriorRequest(
    request: TScanCleanupWasmReduceInkPriorRequest,
): IScanCleanupWasmPreparedRequestFrame {
    if (request.samples.length > SCAN_CLEANUP_WASM_MAX_INK_PRIOR_SAMPLES) {
        throw new RangeError('Scan-cleanup ink prior sample list exceeds its admission ceiling');
    }
    return prepareFrame(SCAN_CLEANUP_WASM_OP_REDUCE_INK_PRIOR, SCAN_CLEANUP_WASM_PLANES_RAW, request);
}

export function encodeScanCleanupWasmReduceInkPriorRequest(request: TScanCleanupWasmReduceInkPriorRequest) {
    return materializeFrame(prepareScanCleanupWasmReduceInkPriorRequest(request));
}

export function prepareScanCleanupWasmAnalyzeOcrLayoutRequest(
    request: IScanCleanupWasmAnalyzeOcrLayoutRequest,
): IScanCleanupWasmPreparedRequestFrame {
    return prepareFrame(
        SCAN_CLEANUP_WASM_OP_ANALYZE_OCR_LAYOUT,
        SCAN_CLEANUP_WASM_PLANES_RAW,
        request.sourcePageIndex === undefined ? {} : { sourcePageIndex: request.sourcePageIndex },
        [[SCAN_CLEANUP_WASM_ATTACHMENT_INPUT, request.input]],
    );
}

export function encodeScanCleanupWasmAnalyzeOcrLayoutRequest(request: IScanCleanupWasmAnalyzeOcrLayoutRequest) {
    return materializeFrame(prepareScanCleanupWasmAnalyzeOcrLayoutRequest(request));
}

export function prepareScanCleanupWasmAnalyzeTableGridRequest(
    request: IScanCleanupWasmAnalyzeTableGridRequest,
): IScanCleanupWasmPreparedRequestFrame {
    return prepareFrame(
        SCAN_CLEANUP_WASM_OP_ANALYZE_TABLE_GRID,
        SCAN_CLEANUP_WASM_PLANES_RAW,
        {
            ...(request.sourcePageIndex === undefined ? {} : { sourcePageIndex: request.sourcePageIndex }),
            tableBbox: request.tableBbox,
            ...(request.words === undefined ? {} : { words: request.words }),
        },
        [[SCAN_CLEANUP_WASM_ATTACHMENT_INPUT, request.input]],
    );
}

export function encodeScanCleanupWasmAnalyzeTableGridRequest(request: IScanCleanupWasmAnalyzeTableGridRequest) {
    return materializeFrame(prepareScanCleanupWasmAnalyzeTableGridRequest(request));
}

export function prepareScanCleanupWasmDetectOrientationRequest(
    request: IScanCleanupWasmDetectOrientationRequest,
): IScanCleanupWasmPreparedRequestFrame {
    return prepareFrame(
        SCAN_CLEANUP_WASM_OP_DETECT_ORIENTATION,
        SCAN_CLEANUP_WASM_PLANES_RAW,
        request.sourcePageIndex === undefined ? {} : { sourcePageIndex: request.sourcePageIndex },
        [[SCAN_CLEANUP_WASM_ATTACHMENT_INPUT, request.input]],
    );
}

export function encodeScanCleanupWasmDetectOrientationRequest(request: IScanCleanupWasmDetectOrientationRequest) {
    return materializeFrame(prepareScanCleanupWasmDetectOrientationRequest(request));
}

class FrameReader {
    private offset = 0;

    private readonly bytes: Uint8Array;

    private readonly view: DataView;

    constructor(bytes: Uint8Array) {
        this.bytes = bytes;
        this.view = new DataView(bytes.buffer, bytes.byteOffset, bytes.byteLength);
    }

    remaining() {
        return this.bytes.byteLength - this.offset;
    }

    u32() {
        if (this.offset + 4 > this.bytes.byteLength) {
            throw new InvalidScanCleanupWasmResultError('truncated header');
        }
        const value = this.view.getUint32(this.offset, true);
        this.offset += 4;
        return value;
    }

    take(length: number) {
        if (this.offset + length > this.bytes.byteLength) {
            throw new InvalidScanCleanupWasmResultError('truncated data');
        }
        const slice = this.bytes.slice(this.offset, this.offset + length);
        this.offset += length;
        return slice;
    }

    text(length: number) {
        return new TextDecoder('utf-8', { fatal: true }).decode(this.take(length));
    }

    end() {
        if (this.offset !== this.bytes.byteLength) {
            throw new InvalidScanCleanupWasmResultError('trailing bytes');
        }
    }
}

const CHANNELS: Record<Exclude<TScanCleanupWasmPlaneKind, 'bilevel1'>, number> = {
    gray8: 1,
    rgb8: 3,
};

function readPlane(reader: FrameReader): IScanCleanupWasmPlane {
    const role = SCAN_CLEANUP_WASM_PLANE_ROLES.get(reader.u32());
    const kind = SCAN_CLEANUP_WASM_PLANE_KINDS.get(reader.u32());
    const encoding = SCAN_CLEANUP_WASM_PLANE_ENCODINGS.get(reader.u32());
    const width = reader.u32();
    const height = reader.u32();
    const dataLength = reader.u32();
    if (!role || !kind || !encoding || width === 0 || height === 0) {
        throw new InvalidScanCleanupWasmResultError('unknown output plane');
    }
    const rawLength = kind === 'bilevel1' ? Math.ceil(width / 8) * height : width * height * CHANNELS[kind];
    if (encoding === 'raw' && dataLength !== rawLength) {
        throw new InvalidScanCleanupWasmResultError('raw plane length does not match its dimensions');
    }
    return {
        role,
        kind,
        encoding,
        width,
        height,
        data: reader.take(dataLength),
    };
}

function decodeFrame(output: Uint8Array) {
    if (output.byteLength < SCAN_CLEANUP_WASM_RESULT_HEADER_BYTES) {
        throw new InvalidScanCleanupWasmResultError('truncated header');
    }
    const reader = new FrameReader(output);
    const pageLength = reader.u32();
    const detailsLength = reader.u32();
    const outputCount = reader.u32();
    const pageMetadataJson = reader.text(pageLength);
    const detailsJson = reader.text(detailsLength);
    if (outputCount > reader.remaining() / SCAN_CLEANUP_WASM_OUTPUT_HEADER_BYTES) {
        throw new InvalidScanCleanupWasmResultError('output count exceeds the frame');
    }
    const outputs: IScanCleanupWasmRenderedOutput[] = [];
    for (let index = 0; index < outputCount; index += 1) {
        const metadataLength = reader.u32();
        const planeCount = reader.u32();
        const metadataJson = reader.text(metadataLength);
        if (planeCount > reader.remaining() / SCAN_CLEANUP_WASM_PLANE_HEADER_BYTES) {
            throw new InvalidScanCleanupWasmResultError('plane count exceeds the frame');
        }
        outputs.push({
            metadataJson,
            metadata: decodeNativeScanCleanupOutputMetadataJson(metadataJson),
            planes: Array.from({ length: planeCount }, () => readPlane(reader)),
        });
    }
    reader.end();
    return {
        pageMetadataJson,
        detailsJson,
        outputs,
    };
}

function decodeAnalysisDetails<TResult>(detailsJson: string, decode: (json: string) => TResult): TResult {
    try {
        return decode(detailsJson);
    } catch (error) {
        if (error instanceof InvalidScanCleanupNativeArtifactError) {
            throw new InvalidScanCleanupWasmResultError(error.message);
        }
        throw error;
    }
}

function decodeDetails(detailsJson: string, field: string, accepts: (value: unknown) => boolean): unknown {
    let details: unknown;
    try {
        details = JSON.parse(detailsJson);
    } catch {
        throw new InvalidScanCleanupWasmResultError('details are not JSON');
    }
    const value = typeof details === 'object' && details !== null ? (details as Record<string, unknown>)[field] : undefined;
    if (!accepts(value)) {
        throw new InvalidScanCleanupWasmResultError(`details carry no valid ${field}`);
    }
    return value;
}

/**
 * Decodes optional fused `OrientationNet` output from a `render-page`
 * response's `detailsJson`. Empty details, `{"orientation": null}`, or any
 * malformed orientation payload return `undefined` without failing
 * preprocessing.
 */
export function decodeScanCleanupRenderPageOrientationDetails(detailsJson: string): IOcrOrientationPrediction | undefined {
    if (detailsJson.length === 0) {
        return undefined;
    }
    let parsed: unknown;
    try {
        parsed = JSON.parse(detailsJson);
    } catch {
        return undefined;
    }
    if (typeof parsed !== 'object' || parsed === null || !('orientation' in parsed)) {
        return undefined;
    }
    const orientation = (parsed as { orientation: unknown }).orientation;
    if (orientation === null || orientation === undefined) {
        return undefined;
    }
    return decodeOcrOrientationPrediction(orientation) ?? undefined;
}

/**
 * Decodes optional fused `PageLayoutNet` output from a `render-page`
 * response's `detailsJson`. Empty details, `{"layoutAnalysis": null}`, or any
 * malformed layout payload return `undefined` without failing preprocessing.
 */
export function decodeScanCleanupRenderPageLayoutDetails(detailsJson: string): IOcrPageLayoutAnalysis | undefined {
    if (detailsJson.length === 0) {
        return undefined;
    }
    let parsed: unknown;
    try {
        parsed = JSON.parse(detailsJson);
    } catch {
        return undefined;
    }
    if (typeof parsed !== 'object' || parsed === null || !('layoutAnalysis' in parsed)) {
        return undefined;
    }
    const layoutAnalysis = (parsed as { layoutAnalysis: unknown }).layoutAnalysis;
    if (layoutAnalysis === null || layoutAnalysis === undefined) {
        return undefined;
    }
    return decodeOcrPageLayoutAnalysis(layoutAnalysis) ?? undefined;
}

export function decodeScanCleanupWasmRenderPageResult(output: Uint8Array): IScanCleanupWasmRenderPageResult {
    const { pageMetadataJson, detailsJson, outputs } = decodeFrame(output);
    const orientation = decodeScanCleanupRenderPageOrientationDetails(detailsJson);
    const layoutAnalysis = decodeScanCleanupRenderPageLayoutDetails(detailsJson);
    return {
        ...decodeNativeScanCleanupPageResult(pageMetadataJson),
        outputs,
        ...(orientation === undefined ? {} : { orientation }),
        ...(layoutAnalysis === undefined ? {} : { layoutAnalysis }),
    };
}

export function decodeScanCleanupWasmRenderPreviewResult(output: Uint8Array): IScanCleanupWasmRenderPreviewResult {
    const { outputs, ...page } = decodeScanCleanupWasmRenderPageResult(output);
    return {
        ...page,
        outputs: outputs.map(({ planes, ...rendered }) => {
            const [plane] = planes;
            if (planes.length !== 1 || plane?.role !== 'composite') {
                throw new InvalidScanCleanupWasmResultError('a preview output carries its composite only');
            }
            return {
                ...rendered,
                plane,
            };
        }),
    };
}

export function decodeScanCleanupWasmAnalyzeResult(output: Uint8Array): IScanCleanupWasmAnalyzeResult {
    const { pageMetadataJson, detailsJson, outputs } = decodeFrame(output);
    if (outputs.length !== 0) {
        throw new InvalidScanCleanupWasmResultError('an analysis carries no outputs');
    }
    return {
        ...decodeNativeScanCleanupPageResult(pageMetadataJson),
        ...decodeAnalysisDetails(detailsJson, decodeScanCleanupAnalyzeDetails),
    };
}

export function decodeScanCleanupWasmPlanAnalysisResult(output: Uint8Array): TScanCleanupWasmPlanAnalysisResult {
    const { pageMetadataJson, detailsJson, outputs } = decodeFrame(output);
    if (pageMetadataJson !== '' || outputs.length !== 0) {
        throw new InvalidScanCleanupWasmResultError('an analysis plan carries no page');
    }
    return decodeAnalysisDetails(detailsJson, decodeScanCleanupPlanAnalysisDetails);
}

const inkUnitFraction = v.pipe(v.number(), v.finite(), v.minValue(0), v.maxValue(1));
const inkPositiveInteger = v.pipe(v.number(), v.finite(), v.integer(), v.minValue(1));
const documentInkSampleSchema = v.strictObject({
    metrics: v.strictObject({
        inkFraction: inkUnitFraction,
        erosionSurvival: inkUnitFraction,
    }),
    width: inkPositiveInteger,
    height: inkPositiveInteger,
});

export function decodeScanCleanupWasmSampleInkResult(output: Uint8Array): IScanCleanupWasmSampleInkResult {
    const { pageMetadataJson, detailsJson, outputs } = decodeFrame(output);
    if (pageMetadataJson !== '' || outputs.length !== 0) {
        throw new InvalidScanCleanupWasmResultError('an ink sample carries no page or outputs');
    }
    const sample = decodeDetails(
        detailsJson,
        'sample',
        (value) => value === null || v.safeParse(documentInkSampleSchema, value, { abortEarly: true }).success,
    ) as DocumentInkSample | null;
    return { sample };
}

export function decodeScanCleanupWasmReduceInkPriorResult(output: Uint8Array): IScanCleanupWasmReduceInkPriorResult {
    const { pageMetadataJson, detailsJson, outputs } = decodeFrame(output);
    if (pageMetadataJson !== '' || outputs.length !== 0) {
        throw new InvalidScanCleanupWasmResultError('an ink prior reduction carries no page or outputs');
    }
    const documentInkPrior = decodeDetails(
        detailsJson,
        'documentInkPrior',
        (value) => v.safeParse(NATIVE_SCAN_CLEANUP_DOCUMENT_INK_PRIOR_SCHEMA, value, { abortEarly: true }).success,
    ) as ResolvedDocumentInkPrior;
    return { documentInkPrior };
}

export function decodeScanCleanupWasmAnalyzeOcrLayoutResult(output: Uint8Array): IOcrPageLayoutAnalysis {
    const { pageMetadataJson, detailsJson, outputs } = decodeFrame(output);
    if (pageMetadataJson !== '' || outputs.length !== 0) {
        throw new InvalidScanCleanupWasmResultError('an OCR layout analysis carries no page or outputs');
    }
    const decoded = decodeOcrPageLayoutAnalysis(detailsJson);
    if (decoded === null) {
        throw new InvalidScanCleanupWasmResultError('invalid OCR layout analysis JSON');
    }
    return decoded;
}

export function decodeScanCleanupWasmAnalyzeTableGridResult(output: Uint8Array): IOcrTableGridAnalysis {
    const { pageMetadataJson, detailsJson, outputs } = decodeFrame(output);
    if (pageMetadataJson !== '' || outputs.length !== 0) {
        throw new InvalidScanCleanupWasmResultError('a table grid analysis carries no page or outputs');
    }
    const decoded = decodeOcrTableGridAnalysis(detailsJson);
    if (decoded === null) {
        throw new InvalidScanCleanupWasmResultError('invalid table grid analysis JSON');
    }
    return decoded;
}

export function decodeScanCleanupWasmDetectOrientationResult(output: Uint8Array): IOcrOrientationPrediction {
    const { pageMetadataJson, detailsJson, outputs } = decodeFrame(output);
    if (pageMetadataJson !== '' || outputs.length !== 0) {
        throw new InvalidScanCleanupWasmResultError('an orientation prediction carries no page or outputs');
    }
    const decoded = decodeOcrOrientationPrediction(detailsJson);
    if (decoded === null) {
        throw new InvalidScanCleanupWasmResultError('invalid orientation prediction JSON');
    }
    return decoded;
}
