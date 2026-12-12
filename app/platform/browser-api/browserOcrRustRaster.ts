import {BrowserOcrRasterTooLargeError} from '@app/platform/browser-api/browserOcrRaster';
import {runBrowserPageOpsWorkerRequest} from '@app/platform/browser-api/browserPageOpsWorkerClient';
import {isStaleFileBlobError, type TBrowserPdfRevision} from '@app/platform/browser-api/browserPdfRevision';
import {toTransferableUint8Array} from '@app/platform/browser/toTransferableUint8Array';
import {BROWSER_OCR_MAX_RASTER_DIMENSION_PX, BROWSER_OCR_MAX_RASTER_PIXELS} from '@contracts/browserOcrEngine';
import {isBrowserPageOpsWasmFailure} from '@contracts/browserPageOpsWorker';
import {isAbortError} from '@contracts/isAbortError';

// Use high-range IDs so OCR raster sessions never collide with scan-cleanup session IDs (which start at 1).
let nextBrowserOcrRustRasterSessionId = 1_000_000;

/** Allocates a unique positive session ID for job-scoped Rust OCR raster rendering. */
export function allocateBrowserOcrRustRasterSessionId(): number {
    const id = nextBrowserOcrRustRasterSessionId;
    nextBrowserOcrRustRasterSessionId += 1;
    return id;
}

/** Closes a job-scoped Rust OCR raster session on every page-ops worker holding it. */
export async function closeBrowserOcrRustRasterSession(sessionId: number): Promise<void> {
    try {
        await runBrowserPageOpsWorkerRequest(
            'inspectScanCleanupPdf',
            {
                data: new Uint8Array(0),
                pages: [],
                closeSession: sessionId,
            },
            {admissionPriority: 'batch'},
        );
    } catch {
        // Best-effort cleanup on job end.
    }
}

/**
 * Copy lossless pixels at native resolution only. The scan-cleanup resampler
 * can change OCR results even for rasters that match Poppler exactly.
 * The worker protocol already checks P6 framing and payload length.
 */
export async function tryRenderBrowserOcrRustRaster(
    source: TBrowserPdfRevision,
    pageNumber: number,
    dpi: number,
    viewport: {width: number; height: number},
    signal: AbortSignal,
    sessionId?: number,
) {
    signal.throwIfAborted();
    const width = Math.ceil(viewport.width);
    const height = Math.ceil(viewport.height);
    if (
        width > BROWSER_OCR_MAX_RASTER_DIMENSION_PX ||
        height > BROWSER_OCR_MAX_RASTER_DIMENSION_PX ||
        width * height > BROWSER_OCR_MAX_RASTER_PIXELS
    ) {
        throw new BrowserOcrRasterTooLargeError(width, height);
    }
    for (let refreshed = false; ; refreshed = true) {
        signal.throwIfAborted();
        try {
            const result = await runBrowserPageOpsWorkerRequest(
                'renderScanCleanupRaster',
                {
                    source: source.getBlob(),
                    ...(sessionId === undefined ? {} : {sessionId}),
                    request: {
                        pageNumber,
                        dpi,
                        renderBox: 'viewport',
                        includeAnnotations: true,
                        nativeSamplesOnly: true,
                        maxPixels: BROWSER_OCR_MAX_RASTER_PIXELS,
                    },
                },
                {signal, requireWorker: true, admissionPriority: 'batch'},
            );
            signal.throwIfAborted();
            if (
                isBrowserPageOpsWasmFailure(result) ||
                result.report.status !== 'rendered' ||
                result.report.compatibility !== 'exact' ||
                result.report.width !== width ||
                result.report.height !== height
            ) {
                return null;
            }
            return {width, height, image: toTransferableUint8Array(result.data)};
        } catch (error) {
            signal.throwIfAborted();
            if (isAbortError(error)) {
                throw error;
            }
            if (refreshed || !isStaleFileBlobError(error)) {
                return null;
            }
            await source.refreshBlob();
        }
    }
}
