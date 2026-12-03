import {describe, expect, it} from 'vitest';
import {
    PDF_RASTER_MAX_OUTSTANDING_RANGE_REQUESTS,
    PDF_RASTER_MAX_RANGE_READ_BYTES,
    PDF_RASTER_PILOT_TILE_CAP_PX,
    PDF_RASTER_PORT_CHANNEL,
    PDF_RASTER_PROTOCOL_VERSION,
    parsePdfRasterMainToRendererMessage,
    parsePdfRasterPortHandshake,
    parsePdfRasterRendererToMainMessage,
    parsePdfRasterRendererToSinkMessage,
    parsePdfRasterSinkToRendererMessage,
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
    it('accepts valid main-to-renderer open, range, render, pageAck, cancel, and close frames', () => {
        expect(
            parsePdfRasterMainToRendererMessage({
                type: 'open',
                v: PDF_RASTER_PROTOCOL_VERSION,
                job: 'job-1',
                revision: 'rev-1',
                length: 1024,
                engineIdentity: 'pdfjs-6.3.317',
                limits: validLimits,
            }),
        ).not.toBeNull();

        expect(
            parsePdfRasterMainToRendererMessage({
                type: 'range',
                job: 'job-1',
                requestId: 1,
                offset: 0,
                bytes: new Uint8Array([1, 2, 3, 4]),
            }),
        ).not.toBeNull();

        expect(
            parsePdfRasterMainToRendererMessage({
                type: 'render',
                job: 'job-1',
                seq: 1,
                page: 1,
                box: {xPoints: -10, yPoints: -20, widthPoints: 612, heightPoints: 792},
                rotation: 90,
                userUnit: 2,
                dpi: 150.5,
                region: {x: 10, y: 20, width: 200, height: 100},
                width: 200,
                height: 100,
                intent: 'print',
                annotations: 'disable',
                channels: 1,
                deadline: Date.now() + 30_000,
            }),
        ).not.toBeNull();

        expect(parsePdfRasterMainToRendererMessage({type: 'pageAck', job: 'job-1', seq: 1})).not.toBeNull();
        expect(parsePdfRasterMainToRendererMessage({type: 'cancel', job: 'job-1', reason: 'aborted'})).not.toBeNull();
        expect(parsePdfRasterMainToRendererMessage({type: 'close', job: 'job-1'})).not.toBeNull();
    });

    it('rejects oversized range payloads, oversized tile caps, and unexpected raw pixel fields on main IPC', () => {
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
                limits: {...validLimits, maxTilePx: 2048},
            }),
        ).toBeNull();

        expect(
            parsePdfRasterRendererToMainMessage({
                type: 'pageReady',
                job: 'job-1',
                seq: 1,
                bytes: 100,
                blobUrl: 'blob:https://pdf-raster.invalid/abc',
                rawPixels: new Uint8Array(100),
            }),
        ).toBeNull();

        expect(
            parsePdfRasterRendererToMainMessage({
                type: 'pageReady',
                job: 'job-1',
                seq: 1,
                bytes: 100,
                blobUrl: 'file:///tmp/evil.ppm',
            }),
        ).toBeNull();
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

    it('validates renderer-to-sink and sink-to-renderer frames and port handshake', () => {
        expect(
            parsePdfRasterRendererToSinkMessage({
                type: 'tile',
                job: 'job-1',
                seq: 1,
                tileIndex: 0,
                left: 0,
                top: 0,
                tileWidth: 16,
                tileHeight: 16,
                rgbaBuffer: new ArrayBuffer(16 * 16 * 4),
            }),
        ).not.toBeNull();

        expect(
            parsePdfRasterRendererToSinkMessage({
                type: 'tile',
                job: 'job-1',
                seq: 1,
                tileIndex: 0,
                left: 0,
                top: 0,
                tileWidth: 1025,
                tileHeight: 16,
                rgbaBuffer: new ArrayBuffer(16 * 16 * 4),
            }),
        ).toBeNull();

        expect(
            parsePdfRasterSinkToRendererMessage({
                type: 'ack',
                job: 'job-1',
                seq: 1,
                tileIndex: 0,
                bytesWritten: 1024,
            }),
        ).not.toBeNull();

        expect(
            parsePdfRasterPortHandshake({
                type: PDF_RASTER_PORT_CHANNEL,
                job: 'job-1',
                nonce: 'abc123',
            }),
        ).not.toBeNull();
    });
});
