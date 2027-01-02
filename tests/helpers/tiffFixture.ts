interface ITiffRgbaFrame {
    width: number;
    height: number;
    rgba: readonly [number, number, number, number];
    dpi?: number;
}

const IFD_ENTRY_COUNT = 14;
const IFD_BYTES = 2 + IFD_ENTRY_COUNT * 12 + 4 + 24;

/** Builds an uncompressed Big-Endian Classic TIFF with one solid RGBA8 strip per frame. */
export function createMultiPageRgbaTiff(frames: readonly ITiffRgbaFrame[]): Buffer {
    const payloads = frames.map(({ width, height, rgba }) => {
        const bytes = Buffer.alloc(width * height * 4);
        for (let offset = 0; offset < bytes.length; offset += 4) {
            bytes.set(rgba, offset);
        }
        return bytes;
    });
    const headerBytes = 8 + frames.length * IFD_BYTES;
    const firstDataOffset = Math.ceil(headerBytes / 8) * 8;
    const totalBytes = firstDataOffset + payloads.reduce((sum, payload) => sum + payload.byteLength, 0);
    const tiff = Buffer.alloc(totalBytes);
    const view = new DataView(tiff.buffer, tiff.byteOffset, tiff.byteLength);

    tiff[0] = 0x4d;
    tiff[1] = 0x4d;
    view.setUint16(2, 42, false);
    if (frames.length > 0) {
        view.setUint32(4, 8, false);
    }

    let dataOffset = firstDataOffset;
    frames.forEach((frame, index) => {
        const payload = payloads[index]!;
        const dpi = frame.dpi ?? 72;
        const ifdOffset = 8 + index * IFD_BYTES;
        const outOffset = ifdOffset + 2 + IFD_ENTRY_COUNT * 12 + 4;
        view.setUint16(ifdOffset, IFD_ENTRY_COUNT, false);
        let entry = ifdOffset + 2;
        const writeInline = (tag: number, type: number, value: number) => {
            view.setUint16(entry, tag, false);
            view.setUint16(entry + 2, type, false);
            view.setUint32(entry + 4, 1, false);
            if (type === 3) {
                view.setUint16(entry + 8, value, false);
            } else {
                view.setUint32(entry + 8, value, false);
            }
            entry += 12;
        };
        const writeOut = (tag: number, type: number, count: number, offset: number) => {
            view.setUint16(entry, tag, false);
            view.setUint16(entry + 2, type, false);
            view.setUint32(entry + 4, count, false);
            view.setUint32(entry + 8, offset, false);
            entry += 12;
        };

        writeInline(256, 4, frame.width);
        writeInline(257, 4, frame.height);
        writeOut(258, 3, 4, outOffset);
        writeInline(259, 3, 1);
        writeInline(262, 3, 2);
        writeInline(273, 4, dataOffset);
        writeInline(277, 3, 4);
        writeInline(278, 4, frame.height);
        writeInline(279, 4, payload.byteLength);
        writeOut(282, 5, 1, outOffset + 8);
        writeOut(283, 5, 1, outOffset + 16);
        writeInline(284, 3, 1);
        writeInline(296, 3, 2);
        writeInline(338, 3, 2);
        view.setUint32(entry, index < frames.length - 1 ? ifdOffset + IFD_BYTES : 0, false);

        for (let channel = 0; channel < 4; channel += 1) {
            view.setUint16(outOffset + channel * 2, 8, false);
        }
        view.setUint32(outOffset + 8, dpi, false);
        view.setUint32(outOffset + 12, 1, false);
        view.setUint32(outOffset + 16, dpi, false);
        view.setUint32(outOffset + 20, 1, false);

        tiff.set(payload, dataOffset);
        dataOffset += payload.byteLength;
    });

    return tiff;
}
