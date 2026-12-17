const PNG_SIGNATURE = Uint8Array.of(0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a);
const MAX_STORED_BLOCK_BYTES = 65_535;
const ADLER32_MOD = 65_521;
const ADLER32_NMAX = 5_552;

const CRC32_TABLE = (() => {
    const table = new Uint32Array(256);
    for (let index = 0; index < 256; index += 1) {
        let value = index;
        for (let bit = 0; bit < 8; bit += 1) {
            value = (value & 1) !== 0 ? 0xedb88320 ^ (value >>> 1) : value >>> 1;
        }
        table[index] = value >>> 0;
    }
    return table;
})();

function crc32(bytes: Uint8Array, start: number, end: number): number {
    let crc = 0xffffffff;
    for (let index = start; index < end; index += 1) {
        crc = CRC32_TABLE[(crc ^ bytes[index]!) & 0xff]! ^ (crc >>> 8);
    }
    return (crc ^ 0xffffffff) >>> 0;
}

function adler32(bytes: Uint8Array): number {
    let s1 = 1;
    let s2 = 0;
    let offset = 0;
    while (offset < bytes.byteLength) {
        const end = Math.min(offset + ADLER32_NMAX, bytes.byteLength);
        for (; offset < end; offset += 1) {
            s1 += bytes[offset]!;
            s2 += s1;
        }
        s1 %= ADLER32_MOD;
        s2 %= ADLER32_MOD;
    }
    return ((s2 << 16) | s1) >>> 0;
}

function encodeZlibStored(raw: Uint8Array): Uint8Array {
    const blockCount = Math.max(1, Math.ceil(raw.byteLength / MAX_STORED_BLOCK_BYTES));
    const out = new Uint8Array(2 + blockCount * 5 + raw.byteLength + 4);
    out[0] = 0x78;
    out[1] = 0x01;
    let srcOffset = 0;
    let dstOffset = 2;
    for (let block = 0; block < blockCount; block += 1) {
        const len = Math.min(MAX_STORED_BLOCK_BYTES, raw.byteLength - srcOffset);
        const isFinal = block === blockCount - 1 ? 1 : 0;
        const nlen = ~len & 0xffff;
        out[dstOffset] = isFinal;
        out[dstOffset + 1] = len & 0xff;
        out[dstOffset + 2] = (len >>> 8) & 0xff;
        out[dstOffset + 3] = nlen & 0xff;
        out[dstOffset + 4] = (nlen >>> 8) & 0xff;
        dstOffset += 5;
        if (len > 0) {
            out.set(raw.subarray(srcOffset, srcOffset + len), dstOffset);
            srcOffset += len;
            dstOffset += len;
        }
    }
    const checksum = adler32(raw);
    const view = new DataView(out.buffer, out.byteOffset, out.byteLength);
    view.setUint32(dstOffset, checksum, false);
    return out;
}

function writeChunk(target: Uint8Array, view: DataView, offset: number, type: string, data: Uint8Array): number {
    view.setUint32(offset, data.byteLength, false);
    target[offset + 4] = type.charCodeAt(0);
    target[offset + 5] = type.charCodeAt(1);
    target[offset + 6] = type.charCodeAt(2);
    target[offset + 7] = type.charCodeAt(3);
    target.set(data, offset + 8);
    const crcOffset = offset + 8 + data.byteLength;
    view.setUint32(crcOffset, crc32(target, offset + 4, crcOffset), false);
    return crcOffset + 4;
}

/**
 * Pure-JS 8-bit RGB PNG encoder (filter type 0, zlib stored blocks) used only
 * when neither `evb-raster-io.wasm` nor `OffscreenCanvas` is available.
 * Works synchronously without WASM, WASM SIMD, or canvas APIs.
 */
export function encodeRgbPngFallback(width: number, height: number, rgb: Uint8Array): Uint8Array<ArrayBuffer> {
    if (!Number.isSafeInteger(width) || !Number.isSafeInteger(height) || width <= 0 || height <= 0) {
        throw new RangeError('PNG dimensions must be positive integers');
    }
    const rowBytes = width * 3;
    const expectedBytes = rowBytes * height;
    if (rgb.byteLength !== expectedBytes) {
        throw new RangeError(`RGB payload length ${String(rgb.byteLength)} does not match ${String(width)}x${String(height)}`);
    }

    const scanlineStride = rowBytes + 1;
    const raw = new Uint8Array(scanlineStride * height);
    for (let row = 0; row < height; row += 1) {
        const dstStart = row * scanlineStride;
        raw[dstStart] = 0;
        raw.set(rgb.subarray(row * rowBytes, (row + 1) * rowBytes), dstStart + 1);
    }

    const idat = encodeZlibStored(raw);
    const ihdr = new Uint8Array(13);
    const ihdrView = new DataView(ihdr.buffer);
    ihdrView.setUint32(0, width, false);
    ihdrView.setUint32(4, height, false);
    ihdr[8] = 8;
    ihdr[9] = 2;

    const totalLength = PNG_SIGNATURE.byteLength + (12 + ihdr.byteLength) + (12 + idat.byteLength) + 12;
    const output = new Uint8Array(new ArrayBuffer(totalLength));
    const view = new DataView(output.buffer);
    output.set(PNG_SIGNATURE, 0);
    let offset = PNG_SIGNATURE.byteLength;
    offset = writeChunk(output, view, offset, 'IHDR', ihdr);
    offset = writeChunk(output, view, offset, 'IDAT', idat);
    writeChunk(output, view, offset, 'IEND', new Uint8Array(0));
    return output;
}
