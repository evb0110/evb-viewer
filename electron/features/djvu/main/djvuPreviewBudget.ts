import { estimateDjvuRenderResidentBytes } from '@contracts/djvuEngine';

/** The largest page a DjVu preview renders; larger pages are subsampled to it. */
export const DJVU_PREVIEW_MAX_PIXELS = 45_000_000;

// The PNG encoder and the read-back of its output, beyond the page's pixels.
const DJVU_PREVIEW_WORKING_BYTES = 64 * 1024 * 1024;

/**
 * Memory one preview holds at its peak: the larger of DjVu Wasm page rendering
 * and PNG encoding (decoded RGB page plus PNG output and working overhead) for
 * the largest page a preview renders, within the broker's memory.
 */
export function resolveDjvuPreviewResidentBytes(capacity: { estimatedResidentBytes: number }) {
    const encodePeakBytes = 2 * DJVU_PREVIEW_MAX_PIXELS * 3 + DJVU_PREVIEW_WORKING_BYTES;
    const renderPeakBytes = estimateDjvuRenderResidentBytes(DJVU_PREVIEW_MAX_PIXELS);
    return Math.min(capacity.estimatedResidentBytes, Math.max(encodePeakBytes, renderPeakBytes));
}
