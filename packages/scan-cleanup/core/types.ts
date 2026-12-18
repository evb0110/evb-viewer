import type { TScanCleanupOutputHalf, TScanCleanupPageRotation } from '@contracts/scan-cleanup/domain';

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
     * from the CropBox view.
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

export interface IScanCleanupStreamingHandoffLimits {
    /** Maximum pages simultaneously staged or being rasterized in flight. */
    maxInFlightPages?: number;
    /** Maximum estimated/actual disk bytes of staged input rasters in flight. */
    maxInFlightBytes?: number;
    /** Maximum pages dispatched to one native render sidecar invocation. */
    maxChunkPages?: number;
}

export interface IScanCleanupOutputMapping {
    sourcePage: number;
    half: TScanCleanupOutputHalf;
    outputOrdinal: number | null;
    rotationDegrees: TScanCleanupPageRotation;
    excluded: boolean;
    blank: boolean;
}
