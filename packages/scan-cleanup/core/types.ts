import type {
    INativeScanCleanupOutputMetadataV3,
    IScanCleanupDocumentPrior,
    IScanCleanupDetectionResult,
    IScanCleanupOptions,
    IScanCleanupPagePlanEvidence,
    IScanCleanupPlacementAnchorSummary,
    IScanCleanupPlacementAnchor,
    IScanCleanupSourcePageMetadata,
    TNativeScanCleanupDocumentInkPriorV3,
    TNativeScanCleanupProgressV3,
    TScanCleanupLayoutByPage,
    TScanCleanupOutputHalf,
    TScanCleanupOutputMode,
    TScanCleanupPageRotation,
} from '@contracts/scan-cleanup/electronApiScanCleanup';
import type { IDesktopPageOpsReplyMap, TDesktopPageOpsKind, TDesktopPageOpsRequest } from '@contracts/desktopPdfPageOps';
import type { TQpdfCommand } from '@contracts/qpdfCommand';
import type { IScanCleanupRuntimePolicy } from '@contracts/resourcePolicies';
import type { IPdfPageSizeStore } from '@evb/scan-cleanup/core/pdfPageSizes';

export type TScanCleanupLog = (level: 'debug' | 'warn' | 'error', message: string) => void;

export const SCAN_CLEANUP_ASSEMBLER_BACKENDS = [
    'native-pdf-image-combine',
    'host-wasm-pdf-image-combine',
    'native-pdf-page-ops',
    'cli-wasm-pdf-image-combine',
    'cli-fallback-img2pdf-qpdf',
    'cli-fallback-wasm-or-img2pdf-qpdf',
    'cli-fallback-qpdf-page-ops',
    'source-preserved',
    'browser-wasm-pdf-image-combine',
    'browser-wasm-pdf-page-ops',
] as const;
export type TScanCleanupAssemblerBackend = (typeof SCAN_CLEANUP_ASSEMBLER_BACKENDS)[number];

export const SCAN_CLEANUP_TRANSPORT_MODES = ['engine', 'file-ppm', 'file-png', 'source-preserved', 'browser-wasm-encoded'] as const;
export type TScanCleanupTransportMode = (typeof SCAN_CLEANUP_TRANSPORT_MODES)[number];

export interface IPdfPageSize {
    pageNumber: number;
    xPoints: number;
    yPoints: number;
    widthPoints: number;
    heightPoints: number;
    rotation: number;
    /**
     * Effective quarter-turn `/Rotate` Poppler 26.02.0 computes from integer
     * `/Rotate` entries along the `/Kids` chain, `null` when Poppler's
     * interpretation is statically unknown, or `undefined` for legacy/mock producers.
     */
    popplerRotation?: 0 | 90 | 180 | 270 | null;
    /** PDF page UserUnit; omitted by legacy geometry producers. */
    userUnit?: number;
    /**
     * The page's physical MediaBox, when a PDF tool exposed it separately
     * from the CropBox view. Most consumers should use the effective
     * x/width fields above. These fields let the raster adapter reject a
     * clearly broken, undersized CropBox without changing ordinary crops.
     */
    mediaXPoints?: number;
    mediaYPoints?: number;
    mediaWidthPoints?: number;
    mediaHeightPoints?: number;
    /** The original CropBox, retained when a compatibility fallback chose MediaBox. */
    cropXPoints?: number;
    cropYPoints?: number;
    cropWidthPoints?: number;
    cropHeightPoints?: number;
    /** The rectangle the caller must ask Poppler to render for this page. */
    renderBox?: 'cropbox' | 'mediabox';
    allImagesPageAligned?: boolean;
    dominantImageWidthPx?: number;
    dominantImageHeightPx?: number;
    dominantImageWidthPoints?: number;
    dominantImageHeightPoints?: number;
}

/** Whether a page-size sidecar inspected image streams for dominant-raster facts. */
export type TPdfPageSizeDominantImageAnalysis = 'performed' | 'unavailable' | 'skipped' | 'unknown';

/**
 * One bounded window from the file-backed page geometry protocol. `offset`
 * and `byteLength` identify the JSONL record in the sidecar. They are safe
 * JavaScript numbers after checked u64 conversion by the reader.
 */
export interface IPdfPageSizeChunk {
    pageCount: number;
    /** `/Pages /Count` declared by the native page tree, when present. */
    declaredPageCount?: number;
    /** Number of reachable leaf pages validated by the native walker. */
    reachablePageCount?: number;
    chunkIndex: number;
    firstPageNumber: number;
    offset: number;
    byteLength: number;
    pages: IPdfPageSize[];
    /** Old JSON/fallback producers omit this header-only capability. */
    dominantImageAnalysis?: TPdfPageSizeDominantImageAnalysis;
}

/**
 * Positional consumers read this geometry as `pageSizes[pageNumber - 1]`, so a
 * full-length array whose records are out of order hands one page another
 * page's paper, DPI, placement and text-layer matrix without ever looking
 * wrong. The two real decoders already answer `1..N`; this is the admission
 * check for an injected or directly supplied array, and it rejects rather than
 * sorts so the broken producer is the thing that surfaces.
 */
export function assertCanonicalPdfPageSizes(pageSizes: readonly IPdfPageSize[], context: string) {
    for (const [index, pageSize] of pageSizes.entries()) {
        if (pageSize.pageNumber !== index + 1) {
            throw new Error(
                `${context} received page geometry out of document order: expected page ${String(index + 1)} at index ${String(index)}, received page ${String(pageSize.pageNumber)}`,
            );
        }
    }
}

export interface IDetectedPageRaster {
    dpi: number;
    width: number;
    height: number;
    hasBilevelLayer?: boolean;
    hasDominantBilevelLayer?: boolean;
    backgroundDpi?: number;
}

/**
 * Bounded access to the source's raster facts. Native retention must expose
 * one page at a time so a long document never leaves a raster map in memory.
 * `documentDpi` is the optional scalar fallback for pages without a detected
 * raster record.
 */
export interface IScanCleanupPageRasterSource {
    detected: boolean;
    documentDpi?: number | null;
    /** Counted without retaining the page-indexed raster facts. */
    compactLayeredPageCount?: number;
    /** True once every document page has had a raster fact lookup. */
    compactLayeredPageCountComplete?: boolean;
    /** Pages a structural probe could not inventory completely; their counts stay unproven. */
    incompleteRasterInventoryPages?: readonly number[];
    /** Typed D23 encrypted-input outcome when inventory could not inspect the PDF directly. */
    encryptedOutcome?: TPdfEncryptedAccessOutcome;
    /** Record a bounded raster observation when the accessor itself is not the observer. */
    recordPageRaster?: (pageNumber: number, raster: IDetectedPageRaster | undefined) => void;
    getPageRaster: (pageNumber: number) => Promise<IDetectedPageRaster | undefined> | IDetectedPageRaster | undefined;
}

/**
 * File-backed detection results for document-scale runs. The implementation
 * keeps the JSON records on disk and exposes only the requested page window;
 * callers must not turn the whole document back into a JavaScript collection.
 */
export interface IScanCleanupResultStore<TRecord> {
    readonly pageCount: number;
    readonly resultCount: number;
    /**
     * The files a store it created keeps its records in, in the format
     * `openFileBackedScanCleanupResultStore` reads. Absent when the store
     * does not own such files.
     */
    readonly persistedFiles?:
        | {
              readonly recordsPath: string;
              readonly indexPath: string;
          }
        | undefined;
    append: (result: TRecord) => Promise<void>;
    replace: (pageNumber: number, result: TRecord) => Promise<void>;
    getPage: (pageNumber: number) => Promise<TRecord | undefined>;
    readRange: (firstPageNumber: number, lastPageNumberExclusive: number) => Promise<TRecord[]>;
    forEachChunk: (onChunk: (results: readonly TRecord[], firstPageNumber: number) => Promise<void> | void) => Promise<void>;
    close: () => Promise<void>;
}

/**
 * Detection returns this store open on success. Reconciliation, preview, and
 * conversion consumers own the successful handoff and must close it after
 * their last bounded read. Detection closes it itself on cancellation or
 * failure, before releasing the source document.
 */
export interface IScanCleanupDetectionResultStore extends IScanCleanupResultStore<IScanCleanupDetectionResult> {}

export type TPdfEncryptedAccessOutcome =
    | {
          readonly kind: 'plain';
      }
    | {
          readonly kind: 'decrypted';
          readonly encryptionRevision: number | null;
      }
    | {
          readonly kind: 'needs-password';
          readonly code: 'needs-password';
          readonly message: string;
      }
    | {
          readonly kind: 'too-large';
          readonly code: 'too-large';
          readonly message: string;
      }
    | {
          readonly kind: 'truncated';
          readonly code: 'corrupt-xref' | 'io';
          readonly message: string;
      }
    | {
          readonly kind: 'unsupported-filter';
          readonly code: 'unsupported-filter';
          readonly message: string;
      }
    | {
          readonly kind: 'canceled';
          readonly code: 'CANCELED';
          readonly message: string;
      }
    | {
          readonly kind: 'source-replaced';
          readonly code: 'SOURCE_REPLACED';
          readonly message: string;
      }
    | {
          readonly kind: 'budget-exceeded';
          readonly code: 'MEMORY_BUDGET_EXCEEDED' | 'STAGING_DISK_BUDGET';
          readonly message: string;
      }
    | {
          readonly kind: 'failed';
          readonly code: string;
          readonly message: string;
      };

export interface ISourceDpiDetectionResult {
    detected: boolean;
    documentDpi: number | null;
    compactLayeredPageCount?: number;
    compactLayeredPageCountComplete?: boolean;
    /**
     * Pages this detection could not inventory completely. A raster source
     * built from such a result cannot prove its document-wide counts.
     */
    incompleteRasterInventoryPages?: readonly number[];
    encryptedOutcome?: TPdfEncryptedAccessOutcome;
    recordPageRaster?: (pageNumber: number, raster: IDetectedPageRaster | undefined) => void;
    getPageRaster: (pageNumber: number) => Promise<IDetectedPageRaster | undefined> | IDetectedPageRaster | undefined;
}

export function isScanCleanupCompactLayeredRaster(raster: IDetectedPageRaster | undefined) {
    return (
        raster?.hasBilevelLayer === true &&
        raster.backgroundDpi !== undefined &&
        Number.isFinite(raster.backgroundDpi) &&
        raster.backgroundDpi > 0
    );
}

export function resolveSourceDpi(value: number | null | undefined, fallback = 300) {
    const safeFallback = Number.isFinite(fallback) && fallback > 0 ? Math.max(1, Math.round(fallback)) : 300;
    const candidate = value ?? safeFallback;
    return Number.isFinite(candidate) && candidate > 0 ? Math.max(1, Math.round(candidate)) : safeFallback;
}

export function normalizeScanCleanupUserUnit(userUnit?: number): number {
    return typeof userUnit === 'number' && Number.isFinite(userUnit) && userUnit > 0 ? userUnit : 1;
}

export function buildScanCleanupPdfPageGeometry(
    page: Pick<IPdfPageSize, 'xPoints' | 'yPoints' | 'widthPoints' | 'heightPoints' | 'rotation' | 'userUnit'>,
    sourceDpi: number,
) {
    const userUnit = normalizeScanCleanupUserUnit(page.userUnit);
    return {
        xPoints: page.xPoints,
        yPoints: page.yPoints,
        widthPoints: page.widthPoints,
        heightPoints: page.heightPoints,
        rotation: page.rotation,
        sourceDpi,
        ...(userUnit === 1 ? {} : { userUnit }),
    };
}

export function scaleScanCleanupDpiForPoppler(physicalDpi: number, userUnit?: number): number {
    const scaled = physicalDpi * normalizeScanCleanupUserUnit(userUnit);
    const rounded = Math.round(scaled);
    return Math.abs(scaled - rounded) <= 1e-9 ? rounded : scaled;
}

export function scaleScanCleanupSourceDpiForUserUnit(rawDpi: number, userUnit?: number): number {
    if (!Number.isFinite(rawDpi) || rawDpi <= 0) {
        return rawDpi;
    }
    const unit = normalizeScanCleanupUserUnit(userUnit);
    return unit === 1 ? rawDpi : Math.max(1, Math.round(rawDpi / unit));
}

export function scaleDetectedPageRasterForUserUnit(
    raster: IDetectedPageRaster | undefined,
    userUnit?: number,
): IDetectedPageRaster | undefined {
    if (raster === undefined) {
        return undefined;
    }
    const unit = normalizeScanCleanupUserUnit(userUnit);
    if (unit === 1) {
        return raster;
    }
    return {
        ...raster,
        dpi: scaleScanCleanupSourceDpiForUserUnit(raster.dpi, unit),
        ...(raster.backgroundDpi === undefined ? {} : { backgroundDpi: scaleScanCleanupSourceDpiForUserUnit(raster.backgroundDpi, unit) }),
    };
}

/** Read verified dominant-image metadata as one bounded physical page raster fact. */
export function detectPageRasterFromPageSize(page: IPdfPageSize): IDetectedPageRaster | undefined {
    const {
        dominantImageWidthPx: width,
        dominantImageHeightPx: height,
        dominantImageWidthPoints: widthPoints,
        dominantImageHeightPoints: heightPoints,
    } = page;
    if (
        width === undefined ||
        height === undefined ||
        widthPoints === undefined ||
        heightPoints === undefined ||
        !Number.isSafeInteger(width) ||
        !Number.isSafeInteger(height) ||
        width <= 0 ||
        height <= 0 ||
        !Number.isFinite(widthPoints) ||
        !Number.isFinite(heightPoints) ||
        widthPoints <= 0 ||
        heightPoints <= 0
    ) {
        return undefined;
    }
    const userUnit = normalizeScanCleanupUserUnit(page.userUnit);
    const dpi = Math.max((width / (widthPoints * userUnit)) * 72, (height / (heightPoints * userUnit)) * 72);
    if (!Number.isFinite(dpi) || dpi <= 0) {
        return undefined;
    }
    return {
        dpi: Math.max(1, Math.round(dpi)),
        width,
        height,
    };
}

export function detectSourceDpiFromPageSizes(pageSizes: readonly IPdfPageSize[]): ISourceDpiDetectionResult | null {
    if (pageSizes.length === 0) {
        return null;
    }
    const rasterByPage = new Map<number, IDetectedPageRaster>();
    for (const page of pageSizes) {
        const raster = detectPageRasterFromPageSize(page);
        if (raster === undefined) {
            return null;
        }
        rasterByPage.set(page.pageNumber, raster);
    }
    let documentDpi = 0;
    for (const [, raster] of rasterByPage) {
        documentDpi = Math.max(documentDpi, raster.dpi);
    }
    return {
        detected: true,
        documentDpi: documentDpi > 0 ? documentDpi : null,
        compactLayeredPageCountComplete: false,
        getPageRaster: (pageNumber) => rasterByPage.get(pageNumber),
    };
}

export interface IPdfMrcLayers {
    backgroundDpi: number;
    backgroundPath: string;
    foregroundDpi: number;
    foregroundHeight: number;
    foregroundPath: string;
    foregroundWidth: number;
    selectionMaskDecode: 'default' | 'inverted';
    selectionMaskPath: string;
}

export interface IScanCleanupRunCommandOptions {
    cwd?: string;
    env?: NodeJS.ProcessEnv;
    timeoutMs?: number;
    maxStdoutBytes?: number;
    maxStderrBytes?: number;
    rejectOnStdoutTruncation?: boolean;
    allowedExitCodes?: number[];
    signal?: AbortSignal;
    cancelGroup?: string;
    commandLabel?: string;
    onStdout?: (chunk: string) => void;
    onStderr?: (chunk: string) => void;
    onTerminationProof?: (proof: Promise<boolean>) => void;
    log?: TScanCleanupLog;
}

export interface IScanCleanupProcessResult {
    exitCode: number;
    stdout: string;
    stderr: string;
}

/** Runs a real OS or native-oracle command (Poppler, native Scan Cleanup or image Combine). */
export type TScanCleanupRunCommand = (
    command: string,
    args: string[],
    options?: IScanCleanupRunCommandOptions,
) => Promise<IScanCleanupProcessResult>;

export interface IScanCleanupRunPageOpsOptions extends Pick<
    IScanCleanupRunCommandOptions,
    'signal' | 'timeoutMs' | 'cancelGroup' | 'commandLabel' | 'onTerminationProof'
> {
    /** Largest guest JSON or report accepted before decoding; over it the request fails `too-large`. */
    maxResponseBytes?: number;
}

/** Runs one typed PageOps request against the PageOps WASM at `wasmPath` and resolves its decoded result. */
export type TScanCleanupRunPageOps = <K extends TDesktopPageOpsKind>(
    wasmPath: string,
    request: TDesktopPageOpsRequest<K>,
    options?: IScanCleanupRunPageOpsOptions,
) => Promise<IDesktopPageOpsReplyMap[K]>;

export type TScanCleanupRunQpdfOptions = Pick<
    IScanCleanupRunCommandOptions,
    | 'signal'
    | 'timeoutMs'
    | 'cancelGroup'
    | 'commandLabel'
    | 'allowedExitCodes'
    | 'maxStdoutBytes'
    | 'maxStderrBytes'
    | 'rejectOnStdoutTruncation'
    | 'onTerminationProof'
    | 'log'
>;

/** Runs one named qpdf command with the qpdf at `qpdfBinary`; each host maps it to its own engine. */
export type TScanCleanupRunQpdf = (
    qpdfBinary: string,
    command: TQpdfCommand,
    options?: TScanCleanupRunQpdfOptions,
) => Promise<IScanCleanupProcessResult>;

export type TScanCleanupGetPageCount = (pdfPath: string, options?: { signal?: AbortSignal }) => Promise<number>;

export interface IReadPdfPageSizesOptions {
    pdfPageOpsBinary: string;
    qpdfBinary?: string;
    tempDir: string;
    signal?: AbortSignal;
    cancelGroup?: string;
    log: TScanCleanupLog;
    runPageOps: TScanCleanupRunPageOps;
    /** Skip dominant-image inspection when the sidecar is an exact geometry snapshot. */
    nativeMetadataOnly?: boolean;
}

/**
 * Open a bounded page-geometry view. The returned store owns its current
 * chunk and must be closed by the conversion or detection caller.
 */
export type TScanCleanupGetPageSizeStore = (
    pdfPath: string,
    options: IReadPdfPageSizesOptions,
) => Promise<IPdfPageSizeStore> | IPdfPageSizeStore;

export type TScanCleanupGetPageSizeChunks = (pdfPath: string, options: IReadPdfPageSizesOptions) => AsyncGenerator<IPdfPageSizeChunk>;

export type TScanCleanupDetectSourceDpi = (
    pdfPath: string,
    log: TScanCleanupLog,
    signal?: AbortSignal,
    pageNumbers?: readonly number[],
    onProgress?: (completedPages: number, totalPages: number) => void,
    runPageOps?: TScanCleanupRunPageOps,
    options?: {
        pdfPageOpsBinary?: string | null;
    },
) => Promise<IScanCleanupPageRasterSource>;

export const SCAN_CLEANUP_HOST_RASTER_SENTINEL = 'host-raster:scan-cleanup' as const;
export const SCAN_CLEANUP_RASTER_RECIPE_VERSION = 3 as const;
export const SCAN_CLEANUP_RASTER_POLICY_VERSION = 2 as const;

export interface IScanCleanupSourceWitness {
    readonly dev: string;
    readonly ino: string;
    readonly size: string;
    readonly mtimeNs: string;
}

export interface IScanCleanupRasterBox {
    readonly xPoints: number;
    readonly yPoints: number;
    readonly widthPoints: number;
    readonly heightPoints: number;
}

export interface IScanCleanupRasterRoi {
    readonly x: number;
    readonly y: number;
    readonly width: number;
    readonly height: number;
}

export type TScanCleanupQuarterRotation = 0 | 90 | 180 | 270;
export type TScanCleanupRasterBackend = 'exact-scan' | 'host';
export type TScanCleanupRasterGrid = 'cropbox' | 'mediabox' | 'mediabox-slice';
/** Maximum cumulative P6 bytes retained in a single host raster batch (1 GiB). */
export const SCAN_CLEANUP_BATCH_MAX_RETAINED_P6_BYTES = 1024 * 1024 * 1024;

export interface IScanCleanupRasterPaintPolicy {
    readonly intent: 'display' | 'print';
    readonly annotations: 'disable' | 'enable' | 'enable-forms' | 'enable-storage';
    readonly layerPolicy: 'intent-usage' | 'pdf-default';
    readonly channels: 1 | 3;
    readonly whiteRgb: readonly [255, 255, 255];
}

export interface IScanCleanupRasterProducerIdentity {
    readonly recipeVersion: number;
    readonly policyVersion: number;
    readonly rasterProtocolVersion: number;
    readonly rasterHostBundleDigest: string | null;
    readonly pageOpsWasmSha256: string | null;
    readonly tileWasmSha256: string | null;
    readonly paintPolicy: IScanCleanupRasterPaintPolicy;
}

export interface IScanCleanupRasterRenderLimits {
    expectedWidthPx: number;
    expectedHeightPx: number;
    maxPixels: number;
    maxDimensionPx: number;
    scaleToFitPx?: number;
}

export type TScanCleanupRasterLimitPreset = 'scanCleanupBasePreview' | 'scanCleanupConversionTonal' | 'scanCleanupConversionBw';

export interface IScanCleanupRasterRenderRequest {
    sourcePdfPath: string;
    sourceRevision?: string | undefined;
    sourceWitness?: IScanCleanupSourceWitness | undefined;
    assertRevisionCurrent?: (() => Promise<void>) | undefined;
    pageNumber: number;
    outputPath: string;
    format: 'ppm' | 'png';
    /** Canonical physical DPI; never pre-multiplied by PDF `/UserUnit`. */
    physicalDpi: number;
    /** Unscaled PDF user-space box (derived from `CropBox ∩ MediaBox`, or `MediaBox`). */
    box?: IScanCleanupRasterBox | undefined;
    renderBox?: 'cropbox' | 'mediabox' | undefined;
    grid?: TScanCleanupRasterGrid | undefined;
    rotation?: TScanCleanupQuarterRotation | undefined;
    userUnit?: number | undefined;
    /** Optional integer top-left device pixel ROI relative to the selected box. */
    roi?: IScanCleanupRasterRoi | undefined;
    pageGeometry?: IPdfPageSize | undefined;
    limits?: IScanCleanupRasterRenderLimits | undefined;
    limitPreset?: TScanCleanupRasterLimitPreset | undefined;
    whiteRgb?: readonly [255, 255, 255] | undefined;
    annotations?: 'exclude' | 'include' | undefined;
    deadlineMs?: number | undefined;
    signal?: AbortSignal | undefined;
    log: TScanCleanupLog;
    onTerminationProof?: ((proof: Promise<boolean>) => void) | undefined;
}

export interface IScanCleanupRasterRenderResult {
    width: number;
    height: number;
    backend: TScanCleanupRasterBackend;
    grid: TScanCleanupRasterGrid;
    box: IScanCleanupRasterBox;
    rotation: TScanCleanupQuarterRotation;
    userUnit: number;
    physicalDpi: number;
    roi?: IScanCleanupRasterRoi | undefined;
    engineIdentity?: string | undefined;
}

export interface IScanCleanupRasterPageProbeResult {
    pageNumber: number;
    box: IScanCleanupRasterBox;
    rotation: TScanCleanupQuarterRotation;
    userUnit: number;
}

export type TScanCleanupRenderPageStructured = (request: IScanCleanupRasterRenderRequest) => Promise<IScanCleanupRasterRenderResult>;

export type TScanCleanupProbePageGeometry = (input: {
    sourcePdfPath: string;
    sourceRevision?: string | undefined;
    sourceWitness?: IScanCleanupSourceWitness | undefined;
    pageNumber: number;
    deadlineMs?: number | undefined;
    signal?: AbortSignal | undefined;
    log?: TScanCleanupLog | undefined;
}) => Promise<IScanCleanupRasterPageProbeResult>;

export type TScanCleanupRenderPage = (
    paths: Pick<IScanCleanupWorkerPaths, 'pdftoppmBinary'>,
    log: TScanCleanupLog,
    pageNumber: number,
    sourcePdfPath: string,
    outputPath: string,
    dpi: number,
    popplerEnv?: NodeJS.ProcessEnv,
    signal?: AbortSignal,
    crop?: {
        x: number;
        y: number;
        width: number;
        height: number;
    },
    limits?: IScanCleanupRasterRenderLimits,
    renderBox?: 'auto' | 'cropbox' | 'mediabox',
    annotations?: 'include' | 'exclude',
    onTerminationProof?: (proof: Promise<boolean>) => void,
) => Promise<void>;

export type TScanCleanupResolveExpectedRasterBackend = (input: {
    sourcePdfPath: string;
    pageNumber: number;
    physicalDpi: number;
    pageGeometry: IPdfPageSize | undefined;
    limits: IScanCleanupRasterRenderLimits;
    limitPreset?: TScanCleanupRasterLimitPreset | undefined;
    signal?: AbortSignal | undefined;
}) => Promise<TScanCleanupRasterBackend | null> | TScanCleanupRasterBackend | null;

/**
 * The sidecar adapter is a transport: it reports the decoded native frame and
 * nothing else. Stage naming, percentage, ETA, and weighted bands belong to the
 * workflow that ran the sidecar, which is the only owner that knows what the
 * frame means for the run the user is watching.
 */
export type TScanCleanupSidecarProgress = (nativeProgress: TNativeScanCleanupProgressV3) => void | Promise<void>;

export interface IScanCleanupExecutedEngineModule {
    variant: 'single' | 'threads';
    moduleSha256: string;
}

export interface IScanCleanupSidecarResult {
    documentInkPrior?: TNativeScanCleanupDocumentInkPriorV3;
    /** Wasm engine module variant(s) and SHA-256 digest(s) actually executed during this manifest run. */
    executedEngineModules?: readonly IScanCleanupExecutedEngineModule[];
}

export type TScanCleanupRunSidecar = (
    binaryPath: string,
    manifestPath: string,
    signal: AbortSignal,
    log: TScanCleanupLog,
    onProgress: TScanCleanupSidecarProgress,
    options?: {
        priority?: 'background';
        allowedPathRoot: string;
        /**
         * Explicit opt-in when `disposableScratchRoot` (or `allowedPathRoot`) is a
         * fresh, private, disposable run scratch directory owned as a single
         * disposable unit.
         */
        disposableScratchPublication?: boolean;
        /** Private per-run scratch root containing the manifest and destinations when narrower than `allowedPathRoot`. */
        disposableScratchRoot?: string;
        /** Broker-admitted thread cap forwarded into the native sidecar's Rayon pools. */
        maxThreads?: number;
        /** Resident memory reserved by overlapping raster producers sharing the same conversion lease. */
        reservedProducerResidentBytes?: number;
        /**
         * Receives a promise that settles after deferred publication recovery
         * completes. Callers owning the manifest scratch must retain it until
         * this promise resolves successfully.
         */
        onRecoveryPending?: (recovery: Promise<boolean>) => void | Promise<void>;
        onResult?: (result: IScanCleanupSidecarResult) => void | Promise<void>;
        onTerminationProof?: (proof: Promise<boolean>) => void;
    },
) => Promise<void>;

export type TScanCleanupRequirePublishedRaster = (path: string | undefined, pageNumber: number, role: string) => Promise<string>;

export type TScanCleanupExtractMrcLayers = (input: {
    pdfPath: string;
    pageNumber: number;
    backgroundOutputPath: string;
    foregroundOutputPath: string;
    selectionMaskOutputPath: string;
    pdfPageOpsBinary?: string | null;
    runPageOps: TScanCleanupRunPageOps;
    log: TScanCleanupLog;
    signal?: AbortSignal;
}) => Promise<IPdfMrcLayers | null>;

export type TScanCleanupCombineImagesToPdf = (input: {
    inputPaths: readonly string[];
    outputPath: string;
    dpi: number;
    signal?: AbortSignal;
    timeoutMs?: number;
    commandLabel: string;
}) => Promise<void>;

export type TScanCleanupCombineCompactManifest = (input: {
    wasmPath: string;
    manifestPath: string;
    outputPath: string;
    outputPageCount: number;
    maxOutputBytes: number;
    signal: AbortSignal;
    timeoutMs: number;
    onProgress: (processed: number, total: number) => void;
    log: TScanCleanupLog;
}) => Promise<void>;

export type TScanCleanupExtractMrcLayersBatch = (input: {
    pdfPath: string;
    targets: Array<{
        backgroundOutputPath: string;
        foregroundOutputPath: string;
        pageNumber: number;
        selectionMaskOutputPath: string;
    }>;
    pdfPageOpsBinary?: string | null;
    pdfImageCombineBinary: string;
    combineImagesToPdf?: TScanCleanupCombineImagesToPdf;
    runPageOps: TScanCleanupRunPageOps;
    /** Runs a native `pdfImageCombineBinary` when no `combineImagesToPdf` is supplied. */
    runCommand: TScanCleanupRunCommand;
    log: TScanCleanupLog;
    rasterConcurrency: number;
    signal?: AbortSignal;
    onProgress?: (completedPages: number, totalPages: number) => void;
}) => Promise<Map<number, IPdfMrcLayers>>;

export interface IScanCleanupWorkerPaths {
    qpdfBinary: string;
    pdftoppmBinary: string;
    scanCleanupBinary: string;
    /** Optional threaded Wasm module path selectable alongside `scanCleanupBinary` for single-page Rayon execution. */
    scanCleanupThreadsBinary?: string;
    pdfImageCombineBinary: string;
    pdfPageOpsBinary?: string;
    /** Active raster producer mode; desktop uses `'host'`, CLI callers may inject `'poppler'`. */
    rasterBackend?: 'host' | 'poppler';
    /**
     * Whether the selected assembler accepts provenance stamps in its manifest
     * envelope. When `false`, the pipeline falls back to the legacy manifest
     * format without provenance stamps.
     */
    provenanceStampSupport?: boolean;
    assemblyBackend?: TScanCleanupAssemblerBackend;
    transportMode?: TScanCleanupTransportMode;
    tempDir: string;
    /** Main-owned scratch for one conversion run. */
    scratchDir?: string;
    /**
     * When true, final validated PDF publication may use same-volume hard-link
     * or rename handoff from scratch instead of destination-local copy+rename.
     * Only opt in for app-owned generated output directories; user-selected
     * output paths must remain false so destination permission/setgid/ACL
     * inheritance is preserved.
     */
    allowSameVolumeOutputHandoff?: boolean;
    /** Optional root directory for witness-bound resumable conversion checkpoints. */
    checkpointDir?: string;
    /** Unique per-run owner identifier stored in checkpoint locks and leases for post-exit reclamation. */
    checkpointOwnerId?: string;
    /**
     * When true, conversion retains the completed checkpoint directory until
     * the owning host service crosses its commit boundary and calls
     * `reclaimScanCleanupCheckpoint`.
     */
    deferCheckpointCleanup?: boolean;
}

export interface IScanCleanupStreamingHandoffLimits {
    /** Maximum pages simultaneously staged or being rasterized in flight. */
    maxInFlightPages?: number;
    /** Maximum estimated/actual disk bytes of staged input rasters in flight. */
    maxInFlightBytes?: number;
    /** Maximum pages dispatched to one native render sidecar invocation. */
    maxChunkPages?: number;
}

/** Provenance inputs computed by an xlarge coordinator and reused by its children. */
export interface IScanCleanupProvenanceInputs {
    sourceSha256: string;
    nativeBinarySha256s: Readonly<Record<string, string>>;
}

export interface IRunScanCleanupPipelineRequest {
    sourcePdfPath: string;
    /** Optional pinned source revision identifier bound into raster requests and checkpoints. */
    sourceRevision?: string;
    /** Optional pre-captured source file witness bound into raster requests. */
    sourceWitness?: IScanCleanupSourceWitness;
    outputPdfPath: string;
    options: IScanCleanupOptions;
    /**
     * Internal file-backed detection handoff. The conversion reads only the
     * current bounded batch from this store. IPC callers keep using the
     * compatibility page-keyed fields below until they adopt the handoff.
     */
    detectionResultStore?: IScanCleanupDetectionResultStore;
    sourcePageNumbers?: number[];
    sourcePageRange?: {
        startPageNumber: number;
        endPageNumber: number;
    };
    outputModeRecommendations?: Partial<Record<string, TScanCleanupOutputMode>>;
    softAlphaForegroundRecommendations?: Partial<Record<string, boolean>>;
    layoutByPage?: TScanCleanupLayoutByPage;
    sourcePageMetadataByPage?: Partial<Record<string, IScanCleanupSourcePageMetadata>>;
    /** Document-level calibration priors produced by the completed analysis pass. */
    documentPriorByPage?: Partial<Record<string, IScanCleanupDocumentPrior>>;
    pagePlanEvidenceByPage?: Partial<Record<string, IScanCleanupPagePlanEvidence>>;
    /** Resolved `ink` placement positions for the outputs of each page. */
    placementAnchorsByPage?: Partial<Record<string, Partial<Record<TScanCleanupOutputHalf, IScanCleanupPlacementAnchor>>>>;
    /** Bounded document-wide calibration for xlarge `ink` placement. */
    placementAnchorSummary?: IScanCleanupPlacementAnchorSummary;
    assemblyBackend?: TScanCleanupAssemblerBackend;
    transportMode?: TScanCleanupTransportMode;
    provenance?: IScanCleanupProvenanceInputs;
}

export interface IRunScanCleanupPipelineDependencies {
    evidenceDirectory?: string | undefined;
    /** Which top-level scratch JSON files the evidence directory keeps; all when omitted. */
    evidenceFileFilter?: ((fileName: string) => boolean) | undefined;
    getPageCount: TScanCleanupGetPageCount;
    getPageSizeStore: TScanCleanupGetPageSizeStore;
    detectSourceDpi: TScanCleanupDetectSourceDpi;
    renderPage: TScanCleanupRenderPage;
    renderPagePpm: TScanCleanupRenderPage;
    /** Structured host raster entry point (Op 47 exact kernel -> pdfRasterHost). */
    renderScanPage?: TScanCleanupRenderPageStructured;
    /** Bounded page geometry probe for incomplete metadata pages. */
    probeScanPageGeometry?: TScanCleanupProbePageGeometry;
    /** Optional per-plane expected raster backend route resolver for checkpoint resume checks. */
    resolveExpectedRasterBackend?: TScanCleanupResolveExpectedRasterBackend;
    /** Resolves real content digests for the active raster producer (protocol, policy and rendering modules). */
    resolveRasterProducerIdentity?: () => Promise<IScanCleanupRasterProducerIdentity | null> | IScanCleanupRasterProducerIdentity | null;
    runSidecar: TScanCleanupRunSidecar;
    runCommand: TScanCleanupRunCommand;
    runPageOps: TScanCleanupRunPageOps;
    runQpdf: TScanCleanupRunQpdf;
    getAvailableScratchBytes: (directory: string) => Promise<number | null>;
    extractMrcLayers?: TScanCleanupExtractMrcLayers;
    extractMrcLayersBatch?: TScanCleanupExtractMrcLayersBatch;
    combineImagesToPdf?: TScanCleanupCombineImagesToPdf;
    combineCompactManifest?: TScanCleanupCombineCompactManifest;
    requirePublishedRaster?: TScanCleanupRequirePublishedRaster;
    hashNativeBinary?: (path: string) => Promise<string>;
    streamingHandoff?: IScanCleanupStreamingHandoffLimits;
    /** Notifies a host using `deferCheckpointCleanup` which checkpoint entry is ready to delete after commit. */
    onCheckpointReadyForCleanup?: (entryDir: string) => void;
    /**
     * Transitions the owning conversion broker lease at the phase boundary
     * before acquiring a combine-sized lease for multi-page `evb-pdf-image-combine`.
     * Single-page combine stays on the existing conversion lease.
     */
    runWithCombineLease?: <T>(
        outputPageCount: number,
        signal: AbortSignal,
        work: (runCommand: TScanCleanupRunCommand) => Promise<T>,
    ) => Promise<T>;
}

export interface IScanCleanupCorePolicy {
    totalRamBytes: IScanCleanupRuntimePolicy['totalRamBytes'];
    rasterConcurrency: IScanCleanupRuntimePolicy['rasterConcurrency'];
    logicalCpus: IScanCleanupRuntimePolicy['logicalCpus'];
}

export interface IScanCleanupOutputPageForSummary {
    outputPageNumber: number;
    sourcePageNumber: number;
    semanticMode: TScanCleanupOutputMode;
    representation: string;
    preservationReason: string | null;
    sourceDpi: number | null;
    sourceBackgroundDpi: number | null;
    renderDpi: number;
    illuminationNormalized: boolean;
    textToneApplied: boolean;
    binarizationMode: string | null;
    half: TScanCleanupOutputHalf;
    outputOrdinal: number;
    rotationDegrees: TScanCleanupPageRotation;
    excluded: boolean;
    blank: boolean;
    streamBytes?: {
        composite?: number;
        bilevel?: number;
        background?: number;
        foregroundMask?: number;
        foregroundAlpha?: number;
    };
    /** Canonical affine geometry used by diagnostics to compare source and output grids. */
    renderGeometry?: Pick<
        INativeScanCleanupOutputMetadataV3,
        | 'canvasHeightPx'
        | 'canvasWidthPx'
        | 'cropRect'
        | 'dewarpMapping'
        | 'foldClipLeftPx'
        | 'foldClipRightPx'
        | 'forwardTransform'
        | 'inputHeightPx'
        | 'inputWidthPx'
        | 'intrinsicRasterHeightPx'
        | 'intrinsicRasterWidthPx'
        | 'matchedCanvasContentHeightPx'
        | 'matchedCanvasContentWidthPx'
        | 'matchedCanvasIntrinsicOverflowLeftPx'
        | 'matchedCanvasIntrinsicOverflowRightPx'
        | 'matchedCanvasIntrinsicOverflowTopPx'
        | 'outputHeightPx'
        | 'outputWidthPx'
        | 'pdfImagePlacement'
        | 'placementOffsetXPx'
        | 'placementOffsetYPx'
        | 'sourceRegion'
    > & { dewarped: boolean };
}

export interface IScanCleanupOutputMapping {
    sourcePage: number;
    half: TScanCleanupOutputHalf;
    outputOrdinal: number | null;
    rotationDegrees: TScanCleanupPageRotation;
    excluded: boolean;
    blank: boolean;
}

export interface IScanCleanupRepresentationReport {
    schemaVersion: 1;
    sourceBytes: number;
    outputBytes: number;
    outputToSourceByteRatio: number;
    compactSourceBudget: unknown;
    outputMappings: IScanCleanupOutputMapping[];
    pages: IScanCleanupOutputPageForSummary[];
    /** Xlarge runs keep the detailed records in bounded JSONL sidecars. */
    outputMappingsSidecarPath?: string;
    pagesSidecarPath?: string;
}
