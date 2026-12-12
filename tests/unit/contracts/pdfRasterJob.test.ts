import { describe, expect, it } from 'vitest';
import {
    PDF_RASTER_MAX_OUTSTANDING_RANGE_REQUESTS,
    PDF_RASTER_MAX_RANGE_READ_BYTES,
    PDF_RASTER_MAX_TILE_PACKED_BYTES,
    PDF_RASTER_PILOT_TILE_CAP_PX,
    PDF_RASTER_PROTOCOL_VERSION,
    parsePdfRasterMainToRendererMessage,
    parsePdfRasterRendererToMainMessage,
} from '@contracts/pdfRasterJob';

const validLimits = {
    maxRangeReadBytes: PDF_RASTER_MAX_RANGE_READ_BYTES,
    maxOutstandingRangeRequests: PDF_RASTER_MAX_OUTSTANDING_RANGE_REQUESTS,
    maxAggregateReadBytes: 64 * 1024 * 1024,
    maxUniqueRangeBytes: 32 * 1024 * 1024,
    maxSingleRangeSpanBytes: 8 * 1024 * 1024,
    maxTilePx: PDF_RASTER_PILOT_TILE_CAP_PX,
    maxDimensionPx: 40_000,
    maxPixels: 45_000_000,
} as const;

describe('pdfRasterJob protocol contracts', () => {
    it('rejects oversized range payloads, oversized tile caps, oversized tiles, and unexpected fields on main IPC', () => {
        expect(
            parsePdfRasterMainToRendererMessage({
                type: 'range',
                job: 'job-1',
                requestId: 1,
                offset: 0,
                bytes: new Uint8Array(PDF_RASTER_MAX_RANGE_READ_BYTES + 1),
            }),
        ).toBeNull();

        expect(
            parsePdfRasterMainToRendererMessage({
                type: 'open',
                v: PDF_RASTER_PROTOCOL_VERSION,
                job: 'job-1',
                revision: 'rev-1',
                length: 1024,
                engineIdentity: 'pdfjs-6.3.317',
                limits: { ...validLimits, maxTilePx: 2048 },
            }),
        ).toBeNull();

        expect(
            parsePdfRasterRendererToMainMessage({
                type: 'pageComplete',
                job: 'job-1',
                seq: 1,
                bytes: 100,
                rawPixels: new Uint8Array(100),
            }),
        ).toBeNull();

        expect(
            parsePdfRasterRendererToMainMessage({
                type: 'tile',
                job: 'job-1',
                seq: 1,
                tileIndex: 0,
                left: 0,
                top: 0,
                tileWidth: 16,
                tileHeight: 16,
                bytes: new Uint8Array(16 * 16 * 3),
                fileOffset: 0,
            }),
        ).toBeNull();

        expect(
            parsePdfRasterRendererToMainMessage({
                type: 'tile',
                job: 'job-1',
                seq: 1,
                tileIndex: 0,
                left: 0,
                top: 0,
                tileWidth: 16,
                tileHeight: 16,
                bytes: new Uint8Array(PDF_RASTER_MAX_TILE_PACKED_BYTES + 1),
            }),
        ).toBeNull();

        expect(
            parsePdfRasterRendererToMainMessage({
                type: 'tile',
                job: 'job-1',
                seq: 1,
                tileIndex: 0,
                left: 0,
                top: 0,
                tileWidth: 16,
                tileHeight: 16,
                bytes: new Uint8Array(16 * 16 * 3),
            }),
        ).not.toBeNull();

        expect(
            parsePdfRasterMainToRendererMessage({
                type: 'tileAck',
                job: 'job-1',
                seq: 1,
                tileIndex: 0,
            }),
        ).not.toBeNull();
    });

    it('enforces bounded <=1 MiB reads and strict non-negative offsets in renderer-to-main read frames', () => {
        expect(
            parsePdfRasterRendererToMainMessage({
                type: 'read',
                job: 'job-1',
                revision: 'rev-1',
                requestId: 1,
                offset: 4_294_967_296 + 512,
                length: PDF_RASTER_MAX_RANGE_READ_BYTES,
            }),
        ).not.toBeNull();

        expect(
            parsePdfRasterRendererToMainMessage({
                type: 'read',
                job: 'job-1',
                revision: 'rev-1',
                requestId: 1,
                offset: -1,
                length: 1024,
            }),
        ).toBeNull();

        expect(
            parsePdfRasterRendererToMainMessage({
                type: 'read',
                job: 'job-1',
                revision: 'rev-1',
                requestId: 1,
                offset: 0,
                length: PDF_RASTER_MAX_RANGE_READ_BYTES + 1,
            }),
        ).toBeNull();
    });
});
