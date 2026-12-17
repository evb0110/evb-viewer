import '@app/platform/legacyBrowserBuiltins';
import { assertNever } from '@contracts/assertNever';
import { getErrorMessage } from '@contracts/getErrorMessage';
import {
    parsePdfRasterRendererToSinkMessage,
    type TPdfRasterChannels,
    type TPdfRasterFailureCode,
    type TPdfRasterFailureStage,
    type TPdfRasterRendererToSinkMessage,
    type TPdfRasterSinkToRendererMessage,
} from '@contracts/pdfRasterJob';
import { computePnmByteLength, packRgbaRowToPnm } from '@ocr-core/ppmRaster';

interface IActivePageStream {
    job: string;
    seq: number;
    width: number;
    height: number;
    channels: TPdfRasterChannels;
    tileCapPx: number;
    columns: number;
    expectedTiles: number;
    headerBytes: number;
    expectedTotalBytes: number;
    nextTileIndex: number;
    pixelsWritten: number;
    bytesWritten: number;
    maxPackedTileBytes: number;
    packedBuffer: ArrayBuffer | null;
    state: 'packing';
}

class PdfRasterSinkError extends Error {
    readonly stage: TPdfRasterFailureStage;
    readonly code: TPdfRasterFailureCode;

    constructor(stage: TPdfRasterFailureStage, code: TPdfRasterFailureCode, message: string) {
        super(message);
        this.name = 'PdfRasterSinkError';
        this.stage = stage;
        this.code = code;
    }
}

/**
 * Off-UI-thread bounded PNM tile packer for the isolated desktop PDF raster
 * renderer. Packs one RGBA tile at a time into a single reusable bounded tile
 * buffer (`<= tileCapPx * tileCapPx * channels`, max 3 MiB) without writing
 * OPFS spool files or allocating any full-page buffer.
 */
export function createPdfRasterSinkController(postReply: (message: TPdfRasterSinkToRendererMessage, transfer?: Transferable[]) => void) {
    let activeStream: IActivePageStream | null = null;
    let messageChain: Promise<void> = Promise.resolve();

    function clearActiveStream() {
        if (activeStream !== null) {
            activeStream.packedBuffer = null;
            activeStream = null;
        }
    }

    function handleBegin(message: Extract<TPdfRasterRendererToSinkMessage, { type: 'begin' }>) {
        if (activeStream !== null) {
            throw new PdfRasterSinkError(
                'sink',
                'INVALID_STATE',
                `Cannot begin page seq ${message.seq} while seq ${activeStream.seq} is still active`,
            );
        }
        const { headerBytes, totalBytes } = computePnmByteLength(message.width, message.height, message.channels);
        const columns = Math.ceil(message.width / message.tileCapPx);
        const rows = Math.ceil(message.height / message.tileCapPx);
        const expectedTiles = columns * rows;
        const maxTileWidth = Math.min(message.tileCapPx, message.width);
        const maxTileHeight = Math.min(message.tileCapPx, message.height);
        const maxPackedTileBytes = maxTileWidth * maxTileHeight * message.channels;

        activeStream = {
            job: message.job,
            seq: message.seq,
            width: message.width,
            height: message.height,
            channels: message.channels,
            tileCapPx: message.tileCapPx,
            columns,
            expectedTiles,
            headerBytes,
            expectedTotalBytes: totalBytes,
            nextTileIndex: 0,
            pixelsWritten: 0,
            bytesWritten: headerBytes,
            maxPackedTileBytes,
            packedBuffer: new ArrayBuffer(maxPackedTileBytes),
            state: 'packing',
        };

        postReply({
            type: 'ready',
            job: message.job,
            seq: message.seq,
            headerBytes,
            expectedTotalBytes: totalBytes,
        });
    }

    function handleTile(message: Extract<TPdfRasterRendererToSinkMessage, { type: 'tile' }>) {
        const stream = activeStream;
        if (!stream || stream.state !== 'packing') {
            throw new PdfRasterSinkError('sink', 'INVALID_STATE', 'Received tile with no active page stream');
        }
        if (stream.job !== message.job || stream.seq !== message.seq) {
            throw new PdfRasterSinkError('sink', 'STALE_JOB', `Tile job/seq mismatch: got ${message.job}#${message.seq}`);
        }
        if (message.tileIndex !== stream.nextTileIndex || message.tileIndex >= stream.expectedTiles) {
            throw new PdfRasterSinkError(
                'sink',
                'INVALID_MESSAGE',
                `Unexpected tile index ${message.tileIndex}; expected ${stream.nextTileIndex} of ${stream.expectedTiles}`,
            );
        }
        const expectedLeft = (message.tileIndex % stream.columns) * stream.tileCapPx;
        const expectedTop = Math.floor(message.tileIndex / stream.columns) * stream.tileCapPx;
        const expectedTileWidth = Math.min(stream.tileCapPx, stream.width - expectedLeft);
        const expectedTileHeight = Math.min(stream.tileCapPx, stream.height - expectedTop);
        if (
            message.left !== expectedLeft ||
            message.top !== expectedTop ||
            message.tileWidth !== expectedTileWidth ||
            message.tileHeight !== expectedTileHeight
        ) {
            throw new PdfRasterSinkError(
                'sink',
                'INVALID_MESSAGE',
                `Tile ${message.tileIndex} geometry (${message.left},${message.top} ${message.tileWidth}x${message.tileHeight}) does not match expected (${expectedLeft},${expectedTop} ${expectedTileWidth}x${expectedTileHeight})`,
            );
        }
        const expectedRgbaBytes = message.tileWidth * message.tileHeight * 4;
        if (message.rgbaBuffer.byteLength !== expectedRgbaBytes) {
            throw new PdfRasterSinkError(
                'sink',
                'INVALID_MESSAGE',
                `Tile ${message.tileIndex} payload length ${message.rgbaBuffer.byteLength} does not match expected ${expectedRgbaBytes}`,
            );
        }

        const rowLengthBytes = message.tileWidth * stream.channels;
        const packedByteLength = rowLengthBytes * message.tileHeight;
        let outBuffer: ArrayBuffer;
        if (message.returnBuffer !== undefined && message.returnBuffer.byteLength >= packedByteLength) {
            outBuffer = message.returnBuffer;
        } else if (stream.packedBuffer !== null && stream.packedBuffer.byteLength >= packedByteLength) {
            outBuffer = stream.packedBuffer;
            stream.packedBuffer = null;
        } else {
            outBuffer = new ArrayBuffer(stream.maxPackedTileBytes);
        }

        const rgba = new Uint8ClampedArray(message.rgbaBuffer);
        const packedView = new Uint8Array(outBuffer, 0, packedByteLength);
        for (let row = 0; row < message.tileHeight; row += 1) {
            packRgbaRowToPnm(rgba, row * message.tileWidth * 4, message.tileWidth, stream.channels, packedView, row * rowLengthBytes);
        }

        stream.nextTileIndex += 1;
        stream.pixelsWritten += message.tileWidth * message.tileHeight;
        stream.bytesWritten += packedByteLength;

        postReply(
            {
                type: 'packedTile',
                job: stream.job,
                seq: stream.seq,
                tileIndex: message.tileIndex,
                left: message.left,
                top: message.top,
                tileWidth: message.tileWidth,
                tileHeight: message.tileHeight,
                packedBuffer: outBuffer,
                packedByteLength,
                bytesWritten: stream.bytesWritten,
            },
            [outBuffer],
        );
    }

    function handleFinish(message: Extract<TPdfRasterRendererToSinkMessage, { type: 'finish' }>) {
        const stream = activeStream;
        if (!stream || stream.state !== 'packing') {
            throw new PdfRasterSinkError('sink', 'INVALID_STATE', 'Received finish with no active page stream');
        }
        if (stream.job !== message.job || stream.seq !== message.seq) {
            throw new PdfRasterSinkError('sink', 'STALE_JOB', `Finish job/seq mismatch: got ${message.job}#${message.seq}`);
        }
        const expectedPixels = stream.width * stream.height;
        if (
            stream.nextTileIndex !== stream.expectedTiles ||
            stream.pixelsWritten !== expectedPixels ||
            stream.bytesWritten !== stream.expectedTotalBytes
        ) {
            clearActiveStream();
            throw new PdfRasterSinkError(
                'sink',
                'VERIFICATION_FAILED',
                `Incomplete tile coverage: tiles ${stream.nextTileIndex}/${stream.expectedTiles}, pixels ${stream.pixelsWritten}/${expectedPixels}, bytes ${stream.bytesWritten}/${stream.expectedTotalBytes}`,
            );
        }
        const completedBytes = stream.expectedTotalBytes;
        const job = stream.job;
        const seq = stream.seq;
        clearActiveStream();

        postReply({
            type: 'completed',
            job,
            seq,
            bytes: completedBytes,
        });
    }

    function handleRelease(message: Extract<TPdfRasterRendererToSinkMessage, { type: 'release' }>) {
        if (activeStream !== null && (activeStream.job !== message.job || activeStream.seq !== message.seq)) {
            throw new PdfRasterSinkError('release', 'STALE_JOB', `Release mismatch: got ${message.job}#${message.seq}`);
        }
        clearActiveStream();
        postReply({
            type: 'released',
            job: message.job,
            seq: message.seq,
        });
    }

    function handleAbort(message: Extract<TPdfRasterRendererToSinkMessage, { type: 'abort' }>) {
        clearActiveStream();
        postReply({
            type: 'aborted',
            job: message.job,
            ...(message.seq === undefined ? {} : { seq: message.seq }),
        });
    }

    function processMessage(raw: unknown) {
        const parsed = parsePdfRasterRendererToSinkMessage(raw);
        if (!parsed) {
            const jobId = activeStream?.job ?? 'unknown';
            postReply({
                type: 'error',
                job: jobId,
                stage: 'sink',
                code: 'INVALID_MESSAGE',
                reason: 'Sink worker received an invalid message frame',
            });
            return;
        }
        try {
            switch (parsed.type) {
                case 'begin':
                    handleBegin(parsed);
                    break;
                case 'tile':
                    handleTile(parsed);
                    break;
                case 'finish':
                    handleFinish(parsed);
                    break;
                case 'release':
                    handleRelease(parsed);
                    break;
                case 'abort':
                    handleAbort(parsed);
                    break;
                default:
                    return assertNever(parsed);
            }
        } catch (error) {
            if (
                (parsed.type === 'tile' || parsed.type === 'finish') &&
                activeStream !== null &&
                activeStream.job === parsed.job &&
                activeStream.seq === parsed.seq
            ) {
                clearActiveStream();
            }
            const sinkError =
                error instanceof PdfRasterSinkError ? error : new PdfRasterSinkError('sink', 'SINK_FAILED', getErrorMessage(error));
            postReply({
                type: 'error',
                job: parsed.job,
                ...('seq' in parsed && parsed.seq !== undefined ? { seq: parsed.seq } : {}),
                stage: sinkError.stage,
                code: sinkError.code,
                reason: sinkError.message,
            });
        }
    }

    return {
        handleMessage(raw: unknown) {
            messageChain = messageChain.then(() => processMessage(raw));
            return messageChain;
        },
        getActiveStreamState() {
            return activeStream
                ? {
                      job: activeStream.job,
                      seq: activeStream.seq,
                      state: activeStream.state,
                      nextTileIndex: activeStream.nextTileIndex,
                      bytesWritten: activeStream.bytesWritten,
                  }
                : null;
        },
    };
}

const isDedicatedWorkerGlobal =
    typeof self !== 'undefined' && typeof Reflect.get(self, 'window') === 'undefined' && typeof self.postMessage === 'function';

if (isDedicatedWorkerGlobal) {
    const controller = createPdfRasterSinkController((message, transfer) => {
        if (transfer && transfer.length > 0) {
            self.postMessage(message, { transfer });
        } else {
            self.postMessage(message);
        }
    });
    self.addEventListener('message', (event: MessageEvent) => {
        void controller.handleMessage(event.data);
    });
}
