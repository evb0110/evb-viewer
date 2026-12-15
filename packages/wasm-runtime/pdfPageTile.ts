import type { IPdfPageTileSession } from 'evb-pdf-rs';
import { BYTES_HEADER, RESPONSE_VIEWER_SLICE } from '@contracts/browserPageOpsWasm.generated';
import { PDF_VIEWER_SLICE_MAX_BYTES, type TPdfPageTileRequest } from '@contracts/pdfPageImage';

// The engine owns the tile ABI, tile budget, overlap and session lifetime.
// Viewer only frames the page-ops request and validates its slice response.
export {
    createPdfPageTileRunner,
    openPdfPageTileSession,
    renderPdfPageTile,
    type IPdfPageTileRunner,
    type IPdfPageTileSession,
    type TPdfPageTileRenderRequest,
} from 'evb-pdf-rs';

export const MAX_RETAINED_TILE_BYTES = 64 * 1024 * 1024;
export const MAX_RETAINED_TILE_OPTIONS = 64 * 1024;

/** Check immediately after open, before transient raster scratch can inflate the heap. */
export function hasLargeTilePreparation(session: IPdfPageTileSession, sliceBytes: number) {
    return (session.memory?.buffer.byteLength ?? 0) - sliceBytes > MAX_RETAINED_TILE_BYTES;
}

export function encodePdfViewerSliceOptions({
    intent,
    box,
    layerPolicy,
    layerIntent,
    hiddenAnnotationIds,
    annotationId,
    stamp,
    edits,
}: TPdfPageTileRequest) {
    return new TextEncoder().encode(
        JSON.stringify({ intent, box, layerPolicy, layerIntent, hiddenAnnotationIds, annotationId, stamp, edits }),
    );
}

export function decodePdfViewerSliceResponse(bytes: Uint8Array) {
    if (bytes.length <= BYTES_HEADER.bytes || bytes.length > PDF_VIEWER_SLICE_MAX_BYTES + BYTES_HEADER.bytes) {
        throw new Error('PDF page slice exceeds its bounds or is empty');
    }
    const header = new DataView(bytes.buffer, bytes.byteOffset, BYTES_HEADER.bytes);
    const length = header.getUint32(BYTES_HEADER.dataLength, true);
    if (header.getUint32(BYTES_HEADER.kind, true) !== RESPONSE_VIEWER_SLICE || length !== bytes.length - BYTES_HEADER.bytes) {
        throw new Error('Unexpected PDF page slice response');
    }
    return bytes.subarray(BYTES_HEADER.bytes);
}
