/**
 * The same on-white Netpbm bytes, whether pixels arrive on the UI or a worker:
 * RGB PPM by default, or one-channel PGM.
 */
export function createPpmRaster(width: number, height: number, channels: 1 | 3 = 3) {
    const header = new TextEncoder().encode(`${channels === 1 ? 'P5' : 'P6'}\n${width} ${height}\n255\n`);
    const image = new Uint8Array(header.byteLength + width * height * channels);
    image.set(header);
    return {
        image,
        offset: header.byteLength,
        channels,
    };
}

export function writePpmTile(
    target: ReturnType<typeof createPpmRaster>,
    width: number,
    pixels: Uint8ClampedArray,
    left: number,
    top: number,
    tileWidth: number,
    tileHeight: number,
) {
    const {channels} = target;
    for (let row = 0; row < tileHeight; row += 1) {
        let source = row * tileWidth * 4;
        let destination = target.offset + ((top + row) * width + left) * channels;
        for (let column = 0; column < tileWidth; column += 1) {
            const red = pixels[source++]!;
            const green = pixels[source++]!;
            const blue = pixels[source++]!;
            source += 1;
            if (channels === 1) {
                // Integer BT.601 luma, rounded. Poppler's own gray is not proven equal.
                target.image[destination++] = (77 * red + 150 * green + 29 * blue + 128) >> 8;
            } else {
                target.image[destination++] = red;
                target.image[destination++] = green;
                target.image[destination++] = blue;
            }
        }
    }
}

/** A Netpbm page from its pixels: PGM for one channel, PPM for three. */
export function encodePnm(width: number, height: number, channels: 1 | 3, pixels: Uint8Array) {
    const raster = createPpmRaster(width, height, channels);
    if (pixels.byteLength !== raster.image.byteLength - raster.offset) {
        throw new Error('OCR page pixels do not match the page size');
    }
    raster.image.set(pixels, raster.offset);
    return raster.image;
}

/** The size in the header `createPpmRaster` and Poppler write. */
export function readPnmSize(image: Uint8Array) {
    const match = /^P[56]\n(\d+) (\d+)\n255\n/u.exec(new TextDecoder().decode(image.subarray(0, 32)));
    if (!match) {
        throw new Error('OCR page raster is not a binary PGM or PPM');
    }
    return {
        width: Number(match[1]),
        height: Number(match[2]),
    };
}

/**
 * Whether a page raster is already bilevel: a PBM, or a PGM whose every
 * sample is black or white, as the cleanup engine writes a binarized page.
 * A color PPM, a gray scan or a raw render is not.
 */
export function isBilevelPnm(image: Uint8Array) {
    const header = /^(P[456])\s+(\d+)\s+(\d+)\s(?:(\d+)\s)?/u.exec(new TextDecoder('latin1').decode(image.subarray(0, 64)));
    if (!header) {
        return false;
    }
    if (header[1] === 'P4') {
        return true;
    }
    if (header[1] !== 'P5' || header[4] !== '255') {
        return false;
    }
    for (let index = header[0].length; index < image.byteLength; index += 1) {
        const sample = image[index]!;
        if (sample !== 0 && sample !== 255) {
            return false;
        }
    }
    return true;
}
