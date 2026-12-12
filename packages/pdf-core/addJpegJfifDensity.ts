function hasJfifApp0Header(jpegBytes: Uint8Array) {
    if (jpegBytes.length < 18) {
        return false;
    }
    const view = new DataView(jpegBytes.buffer, jpegBytes.byteOffset, jpegBytes.byteLength);
    // An SOI, then an APP0 segment whose length covers bytes 4 to 17 and whose identifier is "JFIF\0".
    return (
        view.getUint16(0) === 0xffd8 &&
        view.getUint16(2) === 0xffe0 &&
        view.getUint16(4) >= 14 &&
        String.fromCharCode(...jpegBytes.subarray(6, 11)) === 'JFIF\0'
    );
}

/** Reads the DPI density recorded in a JPEG's JFIF APP0 header, or null if absent. */
export function readJpegJfifDensity(jpegBytes: Uint8Array): { xDpi: number; yDpi: number } | null {
    if (!hasJfifApp0Header(jpegBytes)) {
        return null;
    }
    const view = new DataView(jpegBytes.buffer, jpegBytes.byteOffset, jpegBytes.byteLength);
    const units = view.getUint8(13);
    const xDensity = view.getUint16(14);
    const yDensity = view.getUint16(16);
    if (xDensity <= 0 || yDensity <= 0) {
        return null;
    }
    if (units === 1) {
        return { xDpi: xDensity, yDpi: yDensity };
    }
    if (units === 2) {
        return { xDpi: xDensity * 2.54, yDpi: yDensity * 2.54 };
    }
    return null;
}

/**
 * Records a density in a JPEG's JFIF APP0 header, the only place a JPEG keeps
 * its physical size. Canvas encoders write that header with no units, so the
 * density is stored as dots per inch. Bytes without a JFIF header with room
 * for the density fields are returned unchanged.
 */
export function addJpegJfifDensity(jpegBytes: Uint8Array, dpi: number) {
    if (!Number.isFinite(dpi) || dpi <= 0 || !hasJfifApp0Header(jpegBytes)) {
        return jpegBytes;
    }

    const density = Math.min(0xffff, Math.max(1, Math.round(dpi)));
    const output = jpegBytes.slice();
    const outputView = new DataView(output.buffer);
    outputView.setUint8(13, 1);
    outputView.setUint16(14, density);
    outputView.setUint16(16, density);
    return output;
}
