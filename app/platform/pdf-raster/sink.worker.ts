import {
    parsePdfRasterRendererToSinkMessage,
    type TPdfRasterChannels,
    type TPdfRasterFailureCode,
    type TPdfRasterFailureStage,
    type TPdfRasterRendererToSinkMessage,
    type TPdfRasterSinkToRendererMessage,
} from '@contracts/pdfRasterJob';
import {computePnmByteLength, packRgbaRowToPnm} from '@ocr-core/ppmRaster';

export interface IOpfsSyncAccessHandle {
    write(buffer: ArrayBufferView | ArrayBuffer, options?: {at?: number}): number;
    flush(): void;
    close(): void;
    truncate(newSize: number): void;
    getSize(): number;
}

export interface IOpfsFileHandleLike {
    createSyncAccessHandle(): Promise<IOpfsSyncAccessHandle>;
    getFile(): Promise<File>;
}

export interface IOpfsDirectoryHandleLike {
    getDirectoryHandle(name: string, options?: {create?: boolean}): Promise<IOpfsDirectoryHandleLike>;
    getFileHandle(name: string, options?: {create?: boolean}): Promise<IOpfsFileHandleLike>;
    removeEntry(name: string, options?: {recursive?: boolean}): Promise<void>;
}

interface IActivePageSpool {
    job: string;
    seq: number;
    dirName: string;
    fileName: string;
    dirHandle: IOpfsDirectoryHandleLike;
    fileHandle: IOpfsFileHandleLike;
    syncHandle: IOpfsSyncAccessHandle | null;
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
    rowBuffer: Uint8Array;
    state: 'writing' | 'awaiting-release';
}

function sanitizeOpfsSegment(value: string) {
    const cleaned = value.replace(/[^A-Za-z0-9_-]/gu, '_').slice(0, 64);
    return cleaned.length > 0 ? cleaned : 'job';
}

function getErrorMessage(error: unknown) {
    return error instanceof Error ? error.message : String(error);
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

export function createPdfRasterSinkController(
    postReply: (message: TPdfRasterSinkToRendererMessage) => void,
    getOpfsRoot: () => Promise<IOpfsDirectoryHandleLike>,
) {
    let activeSpool: IActivePageSpool | null = null;
    let messageChain: Promise<void> = Promise.resolve();

    async function cleanupActiveSpool(removeDirectory: boolean, options: {propagateFileRemovalError?: boolean} = {}) {
        const spool = activeSpool;
        if (!spool) {
            return;
        }
        if (spool.syncHandle !== null) {
            try {
                spool.syncHandle.close();
            } catch {
                // Best-effort close before removing spool entry.
            }
            spool.syncHandle = null;
        }
        // Prove exclusive access is released before removing the OPFS spool file.
        try {
            const probeHandle = await spool.fileHandle.createSyncAccessHandle();
            probeHandle.close();
        } catch {
            // File may already be gone or not yet created.
        }
        if (options.propagateFileRemovalError) {
            try {
                await spool.dirHandle.removeEntry(spool.fileName);
            } catch (error) {
                throw new PdfRasterSinkError(
                    'release',
                    'SINK_FAILED',
                    `Failed to remove OPFS spool ${spool.fileName}: ${getErrorMessage(error)}`,
                );
            }
        } else {
            try {
                await spool.dirHandle.removeEntry(spool.fileName);
            } catch {
                // Best-effort file deletion on error/abort unwind.
            }
        }
        activeSpool = null;
        if (removeDirectory) {
            try {
                const root = await getOpfsRoot();
                await root.removeEntry(spool.dirName, {recursive: true});
            } catch {
                // Best-effort job directory deletion.
            }
        }
    }

    async function handleBegin(message: Extract<TPdfRasterRendererToSinkMessage, {type: 'begin'}>) {
        if (activeSpool !== null) {
            throw new PdfRasterSinkError(
                'sink',
                'INVALID_STATE',
                `Cannot begin page seq ${message.seq} while seq ${activeSpool.seq} is still active`,
            );
        }
        const {header, headerBytes, totalBytes} = computePnmByteLength(message.width, message.height, message.channels);
        const columns = Math.ceil(message.width / message.tileCapPx);
        const rows = Math.ceil(message.height / message.tileCapPx);
        const expectedTiles = columns * rows;
        const dirName = `evb-pdf-raster-${sanitizeOpfsSegment(message.job)}`;
        const fileName = `page-${message.seq}.${message.channels === 1 ? 'pgm' : 'ppm'}`;
        const root = await getOpfsRoot();
        const dirHandle = await root.getDirectoryHandle(dirName, {create: true});
        const fileHandle = await dirHandle.getFileHandle(fileName, {create: true});
        const syncHandle = await fileHandle.createSyncAccessHandle();
        try {
            syncHandle.truncate(0);
            const written = syncHandle.write(header, {at: 0});
            if (written !== headerBytes) {
                throw new PdfRasterSinkError('sink', 'SHORT_WRITE', `Short OPFS header write: wrote ${written} of ${headerBytes} bytes`);
            }
        } catch (error) {
            try {
                syncHandle.close();
            } catch {
                // Ignore close failure on unwind.
            }
            await dirHandle.removeEntry(fileName).catch(() => undefined);
            throw error;
        }

        activeSpool = {
            job: message.job,
            seq: message.seq,
            dirName,
            fileName,
            dirHandle,
            fileHandle,
            syncHandle,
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
            rowBuffer: new Uint8Array(message.tileCapPx * message.channels),
            state: 'writing',
        };

        postReply({
            type: 'ready',
            job: message.job,
            seq: message.seq,
            headerBytes,
            expectedTotalBytes: totalBytes,
        });
    }

    async function handleTile(message: Extract<TPdfRasterRendererToSinkMessage, {type: 'tile'}>) {
        const spool = activeSpool;
        if (!spool || spool.state !== 'writing' || spool.syncHandle === null) {
            throw new PdfRasterSinkError('sink', 'INVALID_STATE', 'Received tile with no active writable OPFS spool');
        }
        if (spool.job !== message.job || spool.seq !== message.seq) {
            throw new PdfRasterSinkError('sink', 'STALE_JOB', `Tile job/seq mismatch: got ${message.job}#${message.seq}`);
        }
        if (message.tileIndex !== spool.nextTileIndex || message.tileIndex >= spool.expectedTiles) {
            throw new PdfRasterSinkError(
                'sink',
                'INVALID_MESSAGE',
                `Unexpected tile index ${message.tileIndex}; expected ${spool.nextTileIndex} of ${spool.expectedTiles}`,
            );
        }
        const expectedLeft = (message.tileIndex % spool.columns) * spool.tileCapPx;
        const expectedTop = Math.floor(message.tileIndex / spool.columns) * spool.tileCapPx;
        const expectedTileWidth = Math.min(spool.tileCapPx, spool.width - expectedLeft);
        const expectedTileHeight = Math.min(spool.tileCapPx, spool.height - expectedTop);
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

        const rgba = new Uint8ClampedArray(message.rgbaBuffer);
        const rowLengthBytes = message.tileWidth * spool.channels;
        const rowView = spool.rowBuffer.subarray(0, rowLengthBytes);
        for (let row = 0; row < message.tileHeight; row += 1) {
            packRgbaRowToPnm(rgba, row * message.tileWidth * 4, message.tileWidth, spool.channels, spool.rowBuffer, 0);
            const fileOffset = spool.headerBytes + ((message.top + row) * spool.width + message.left) * spool.channels;
            const written = spool.syncHandle.write(rowView, {at: fileOffset});
            if (written !== rowLengthBytes) {
                await cleanupActiveSpool(false);
                throw new PdfRasterSinkError(
                    'sink',
                    'SHORT_WRITE',
                    `Short OPFS row write at tile ${message.tileIndex} row ${row}: wrote ${written} of ${rowLengthBytes} bytes`,
                );
            }
            spool.bytesWritten += written;
        }
        spool.nextTileIndex += 1;
        spool.pixelsWritten += message.tileWidth * message.tileHeight;

        postReply({
            type: 'ack',
            job: spool.job,
            seq: spool.seq,
            tileIndex: message.tileIndex,
            bytesWritten: spool.bytesWritten,
        });
    }

    async function handleFinish(message: Extract<TPdfRasterRendererToSinkMessage, {type: 'finish'}>) {
        const spool = activeSpool;
        if (!spool || spool.state !== 'writing' || spool.syncHandle === null) {
            throw new PdfRasterSinkError('sink', 'INVALID_STATE', 'Received finish with no active writable OPFS spool');
        }
        if (spool.job !== message.job || spool.seq !== message.seq) {
            throw new PdfRasterSinkError('sink', 'STALE_JOB', `Finish job/seq mismatch: got ${message.job}#${message.seq}`);
        }
        const expectedPixels = spool.width * spool.height;
        if (
            spool.nextTileIndex !== spool.expectedTiles ||
            spool.pixelsWritten !== expectedPixels ||
            spool.bytesWritten !== spool.expectedTotalBytes
        ) {
            await cleanupActiveSpool(false);
            throw new PdfRasterSinkError(
                'sink',
                'VERIFICATION_FAILED',
                `Incomplete tile coverage: tiles ${spool.nextTileIndex}/${spool.expectedTiles}, pixels ${spool.pixelsWritten}/${expectedPixels}, bytes ${spool.bytesWritten}/${spool.expectedTotalBytes}`,
            );
        }
        const actualSize = spool.syncHandle.getSize();
        if (actualSize !== spool.expectedTotalBytes) {
            await cleanupActiveSpool(false);
            throw new PdfRasterSinkError(
                'sink',
                'VERIFICATION_FAILED',
                `OPFS spool size mismatch before close: actual ${actualSize}, expected ${spool.expectedTotalBytes}`,
            );
        }
        spool.syncHandle.flush();
        spool.syncHandle.close();
        spool.syncHandle = null;

        const file = await spool.fileHandle.getFile();
        if (file.size !== spool.expectedTotalBytes) {
            await cleanupActiveSpool(false);
            throw new PdfRasterSinkError(
                'sink',
                'VERIFICATION_FAILED',
                `OPFS File size mismatch after close: actual ${file.size}, expected ${spool.expectedTotalBytes}`,
            );
        }
        spool.state = 'awaiting-release';

        postReply({
            type: 'completed',
            job: spool.job,
            seq: spool.seq,
            bytes: file.size,
            file,
        });
    }

    async function handleRelease(message: Extract<TPdfRasterRendererToSinkMessage, {type: 'release'}>) {
        if (activeSpool !== null && (activeSpool.job !== message.job || activeSpool.seq !== message.seq)) {
            throw new PdfRasterSinkError('release', 'STALE_JOB', `Release mismatch: got ${message.job}#${message.seq}`);
        }
        await cleanupActiveSpool(false, {propagateFileRemovalError: true});
        postReply({
            type: 'released',
            job: message.job,
            seq: message.seq,
        });
    }

    async function handleAbort(message: Extract<TPdfRasterRendererToSinkMessage, {type: 'abort'}>) {
        const dirName = activeSpool?.dirName ?? `evb-pdf-raster-${sanitizeOpfsSegment(message.job)}`;
        await cleanupActiveSpool(true);
        try {
            const root = await getOpfsRoot();
            await root.removeEntry(dirName, {recursive: true});
        } catch {
            // Directory may not exist or already be deleted.
        }
        postReply({
            type: 'aborted',
            job: message.job,
            ...(message.seq === undefined ? {} : {seq: message.seq}),
        });
    }

    async function processMessage(raw: unknown) {
        const parsed = parsePdfRasterRendererToSinkMessage(raw);
        if (!parsed) {
            const jobId = activeSpool?.job ?? 'unknown';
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
                    await handleBegin(parsed);
                    break;
                case 'tile':
                    await handleTile(parsed);
                    break;
                case 'finish':
                    await handleFinish(parsed);
                    break;
                case 'release':
                    await handleRelease(parsed);
                    break;
                case 'abort':
                    await handleAbort(parsed);
                    break;
            }
        } catch (error) {
            if (
                (parsed.type === 'tile' || parsed.type === 'finish') &&
                activeSpool !== null &&
                activeSpool.job === parsed.job &&
                activeSpool.seq === parsed.seq
            ) {
                await cleanupActiveSpool(false);
            }
            const sinkError =
                error instanceof PdfRasterSinkError ? error : new PdfRasterSinkError('sink', 'SINK_FAILED', getErrorMessage(error));
            postReply({
                type: 'error',
                job: parsed.job,
                ...('seq' in parsed && parsed.seq !== undefined ? {seq: parsed.seq} : {}),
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
        getActiveSpoolState() {
            return activeSpool
                ? {
                      job: activeSpool.job,
                      seq: activeSpool.seq,
                      state: activeSpool.state,
                      nextTileIndex: activeSpool.nextTileIndex,
                      bytesWritten: activeSpool.bytesWritten,
                  }
                : null;
        },
    };
}

const isDedicatedWorkerGlobal =
    typeof self !== 'undefined' &&
    typeof (self as unknown as {window?: unknown}).window === 'undefined' &&
    typeof self.postMessage === 'function' &&
    typeof navigator !== 'undefined' &&
    typeof navigator.storage?.getDirectory === 'function';

if (isDedicatedWorkerGlobal) {
    const controller = createPdfRasterSinkController(
        (message) => {
            self.postMessage(message);
        },
        () => navigator.storage.getDirectory() as unknown as Promise<IOpfsDirectoryHandleLike>,
    );
    self.addEventListener('message', (event: MessageEvent) => {
        void controller.handleMessage(event.data);
    });
}
