import type { TDocumentRef } from '@contracts/documentRef';
import type { TPageNumber } from '@contracts/pageNumbers';
import type { TRequestId } from '@contracts/shared';

export const CAPTURE_MAX_EDGE_PX = 4096;
export const CAPTURE_MAX_PIXELS = CAPTURE_MAX_EDGE_PX * CAPTURE_MAX_EDGE_PX;
export const CAPTURE_MAX_BYTES = 16 * 1024 * 1024;

export function assertCaptureImageBudget(width: number, height: number) {
    if (
        !Number.isSafeInteger(width) ||
        !Number.isSafeInteger(height) ||
        width < 1 ||
        height < 1 ||
        width > CAPTURE_MAX_EDGE_PX ||
        height > CAPTURE_MAX_EDGE_PX ||
        width * height > CAPTURE_MAX_PIXELS
    ) {
        throw new RangeError(`Capture exceeds the ${CAPTURE_MAX_EDGE_PX} edge or 16 Mi-pixel limit`);
    }
}

export function readCapturePngSize(bytes: Uint8Array) {
    if (
        bytes.byteLength < 33 ||
        bytes.byteLength > CAPTURE_MAX_BYTES ||
        ![137, 80, 78, 71, 13, 10, 26, 10].every((byte, index) => bytes[index] === byte) ||
        String.fromCharCode(...bytes.subarray(12, 16)) !== 'IHDR'
    ) {
        throw new Error('Invalid capture PNG');
    }
    const view = new DataView(bytes.buffer, bytes.byteOffset, bytes.byteLength);
    const width = view.getUint32(16);
    const height = view.getUint32(20);
    assertCaptureImageBudget(width, height);
    return {
        width,
        height,
    };
}

export interface ICurrentViewCaptureRegion {
    x: number;
    y: number;
    width: number;
    height: number;
    viewportWidth: number;
    viewportHeight: number;
    pixelRatio: number;
}

/** Local browser consent/paint lifetime. These values never cross IPC. */
export interface ICurrentViewCaptureLocal {
    target: Element;
    signal: AbortSignal;
    prepareFrame: () => Promise<void>;
    assertCurrent: () => void;
    cancel: () => void;
}

/** Renderer-local export options. These values never cross IPC. */
export interface IImageExportLocal {
    /** Ends the export in the page; a desktop export is canceled by its request id instead. */
    signal?: AbortSignal;
    /**
     * Called once the destination is chosen, so the picker still opens inside the click's activation: resolves the
     * immutable copy of the document to read in place of `workingCopyPath`. The caller owns and releases that copy.
     */
    pinSource?: () => Promise<TDocumentRef>;
    /** Known total page count when `pageNumbers` is omitted (All Pages), so the browser picker opens before pinning. */
    totalPages?: number;
    /** Called once the browser export enters its irreversible output commit step, withholding Cancel. */
    onCommitStarted?: () => void;
}

export type TImageExportProgressFormat = 'images' | 'multipage-tiff';
export type TImageExportProgressPhase = 'rendering' | 'combining' | 'committing';
export type TDocumentImageExportSourceKind = 'pdf' | 'djvu';

export interface IImageExportProgress {
    requestId: TRequestId;
    format: TImageExportProgressFormat;
    phase: TImageExportProgressPhase;
    processed: number;
    total: number;
    percent: number;
    status?: 'running' | 'success' | 'canceled' | 'failed';
    error?: string;
}

export interface IImageExportResult {
    success: boolean;
    canceled?: boolean;
    outputPaths?: string[];
}

export interface IMultiPageTiffExportResult extends IImageExportResult {
    outputPath?: string;
}

export interface IImageExportCapability {
    captureCurrentView: (region: ICurrentViewCaptureRegion, local?: ICurrentViewCaptureLocal) => Promise<Uint8Array | null>;
    exportPdfToImages: (
        workingCopyPath: TDocumentRef,
        pageNumbers?: TPageNumber[],
        requestId?: TRequestId,
        sourceKind?: TDocumentImageExportSourceKind,
        local?: IImageExportLocal,
    ) => Promise<IImageExportResult>;
    exportPdfToMultiPageTiff: (
        workingCopyPath: TDocumentRef,
        pageNumbers?: TPageNumber[],
        requestId?: TRequestId,
        sourceKind?: TDocumentImageExportSourceKind,
        local?: IImageExportLocal,
    ) => Promise<IMultiPageTiffExportResult>;
    /** Cancels this window's export `requestId`; a browser export ends through its signal instead. */
    cancelExport?: (requestId: TRequestId) => Promise<{ canceled: boolean }>;
    onProgress: (callback: (payload: IImageExportProgress) => void) => () => void;
}
