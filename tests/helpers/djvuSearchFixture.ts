import {readFileSync} from 'node:fs';
import {resolve} from 'node:path';
import type {TOcrIndexRotation} from '@contracts/ocrIndex';
import type {TDjvuRotationDegrees} from '@djvu-core/djvuLibreTypes';

export type TDjvuInfoOrientationFlag = 1 | 6 | 2 | 5;

export interface IMeasuredSearchMarkerOrientation {
    infoFlag: TDjvuInfoOrientationFlag;
    djvuRotation: TDjvuRotationDegrees;
    overlayRotation: TOcrIndexRotation;
    renderWidth: number;
    renderHeight: number;
    inkEdges: {
        left: number;
        top: number;
        right: number;
        bottom: number;
    };
}

export const SEARCH_MARKER_RAW_WIDTH = 300;
export const SEARCH_MARKER_RAW_HEIGHT = 140;

/**
 * Independently measured ink pixel edges (exclusive right/bottom) for the
 * `MARKER` glyph in `tests/fixtures/djvu/sources/search-marker.djvu` across all
 * four DjVu INFO orientation flags.
 */
export const MEASURED_SEARCH_MARKER_ORIENTATIONS: readonly IMeasuredSearchMarkerOrientation[] = [
    {
        infoFlag: 1,
        djvuRotation: 0,
        overlayRotation: 0,
        renderWidth: 300,
        renderHeight: 140,
        inkEdges: {
            left: 45,
            top: 24,
            right: 105,
            bottom: 46,
        },
    },
    {
        infoFlag: 6,
        djvuRotation: 90,
        overlayRotation: 270,
        renderWidth: 140,
        renderHeight: 300,
        inkEdges: {
            left: 24,
            top: 195,
            right: 46,
            bottom: 255,
        },
    },
    {
        infoFlag: 2,
        djvuRotation: 180,
        overlayRotation: 180,
        renderWidth: 300,
        renderHeight: 140,
        inkEdges: {
            left: 195,
            top: 94,
            right: 255,
            bottom: 116,
        },
    },
    {
        infoFlag: 5,
        djvuRotation: 270,
        overlayRotation: 90,
        renderWidth: 140,
        renderHeight: 300,
        inkEdges: {
            left: 94,
            top: 45,
            right: 116,
            bottom: 105,
        },
    },
];

const ASCII_DECODER = new TextDecoder('ascii');
const UTF8_ENCODER = new TextEncoder();

function buildUncompressedTxtaChunk(
    text: string,
    pageRect: {
        xmin: number;
        ymin: number;
        xmax: number;
        ymax: number;
    },
    wordRect: {
        xmin: number;
        ymin: number;
        xmax: number;
        ymax: number;
    },
): Uint8Array {
    const textBytes = UTF8_ENCODER.encode(text);
    const dataLength = 3 + textBytes.byteLength + 1 + 17 * 2;
    const chunk = new Uint8Array(8 + dataLength + (dataLength & 1));
    const view = new DataView(chunk.buffer);
    chunk.set(UTF8_ENCODER.encode('TXTa'), 0);
    view.setUint32(4, dataLength);
    let offset = 8;
    chunk[offset++] = (textBytes.byteLength >> 16) & 0xff;
    chunk[offset++] = (textBytes.byteLength >> 8) & 0xff;
    chunk[offset++] = textBytes.byteLength & 0xff;
    chunk.set(textBytes, offset);
    offset += textBytes.byteLength;
    chunk[offset++] = 1;

    const writeZone = (
        type: number,
        x: number,
        y: number,
        w: number,
        h: number,
        textStartDelta: number,
        length: number,
        children: number,
    ) => {
        chunk[offset++] = type;
        view.setUint16(offset, x + 0x8000);
        offset += 2;
        view.setUint16(offset, y + 0x8000);
        offset += 2;
        view.setUint16(offset, w + 0x8000);
        offset += 2;
        view.setUint16(offset, h + 0x8000);
        offset += 2;
        view.setUint16(offset, textStartDelta + 0x8000);
        offset += 2;
        chunk[offset++] = (length >> 16) & 0xff;
        chunk[offset++] = (length >> 8) & 0xff;
        chunk[offset++] = length & 0xff;
        chunk[offset++] = (children >> 16) & 0xff;
        chunk[offset++] = (children >> 8) & 0xff;
        chunk[offset++] = children & 0xff;
    };

    writeZone(1, pageRect.xmin, pageRect.ymin, pageRect.xmax - pageRect.xmin, pageRect.ymax - pageRect.ymin, 0, textBytes.byteLength, 1);
    writeZone(
        6,
        wordRect.xmin - pageRect.xmin,
        pageRect.ymax - wordRect.ymax,
        wordRect.xmax - wordRect.xmin,
        wordRect.ymax - wordRect.ymin,
        0,
        textBytes.byteLength,
        0,
    );

    return chunk;
}

/**
 * Reads fresh bytes of `tests/fixtures/djvu/sources/search-marker.djvu`, verifies
 * its INFO chunk header and length, substitutes the requested orientation flag,
 * and optionally replaces the text chunk with an uncompressed TXTa chunk having
 * a non-full text root bounding box.
 */
export function buildSearchMarkerDjvu(
    infoFlag: TDjvuInfoOrientationFlag,
    options?: {
        textRoot?: {
            xmin: number;
            ymin: number;
            xmax: number;
            ymax: number;
        };
    },
): Uint8Array {
    const bytes = new Uint8Array(readFileSync(resolve(process.cwd(), 'tests/fixtures/djvu/sources/search-marker.djvu')));
    const view = new DataView(bytes.buffer, bytes.byteOffset, bytes.byteLength);
    if (
        ASCII_DECODER.decode(bytes.subarray(0, 8)) !== 'AT&TFORM' ||
        ASCII_DECODER.decode(bytes.subarray(12, 20)) !== 'DJVUINFO' ||
        view.getUint32(20) !== 10 ||
        view.getUint16(24) !== SEARCH_MARKER_RAW_WIDTH ||
        view.getUint16(26) !== SEARCH_MARKER_RAW_HEIGHT ||
        bytes[33] !== 1
    ) {
        throw new Error('Unexpected search-marker.djvu INFO header layout');
    }

    bytes[33] = infoFlag;

    if (!options?.textRoot) {
        return bytes;
    }

    let chunkOffset = 16;
    let txtChunkOffset = -1;
    let txtChunkTotalBytes = 0;
    while (chunkOffset + 8 <= bytes.byteLength) {
        const chunkId = ASCII_DECODER.decode(bytes.subarray(chunkOffset, chunkOffset + 4));
        const chunkSize = view.getUint32(chunkOffset + 4);
        const totalBytes = 8 + chunkSize + (chunkSize & 1);
        if (chunkId === 'TXTz' || chunkId === 'TXTa') {
            txtChunkOffset = chunkOffset;
            txtChunkTotalBytes = totalBytes;
            break;
        }
        chunkOffset += totalBytes;
    }
    if (txtChunkOffset < 0) {
        throw new Error('search-marker.djvu is missing its text chunk');
    }

    const txta = buildUncompressedTxtaChunk('MARKER', options.textRoot, {
        xmin: 45,
        ymin: 94,
        xmax: 105,
        ymax: 116,
    });
    const before = bytes.subarray(0, txtChunkOffset);
    const after = bytes.subarray(txtChunkOffset + txtChunkTotalBytes);
    const rebuilt = new Uint8Array(before.byteLength + txta.byteLength + after.byteLength);
    rebuilt.set(before, 0);
    rebuilt.set(txta, before.byteLength);
    rebuilt.set(after, before.byteLength + txta.byteLength);
    new DataView(rebuilt.buffer).setUint32(8, rebuilt.byteLength - 12);
    return rebuilt;
}
