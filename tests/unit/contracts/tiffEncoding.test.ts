import {describe, expect, it} from 'vitest';
import UTIF from 'utif';
import {buildTiffImageIfd, writeClassicUncompressedIfds} from '@pdf-core';
import {
    encodeClassicDeflateTiffIfdBlock,
    encodeMultiPageTiffHeader,
    estimateMultiPageTiffByteLength,
    measureClassicIfdBytes,
    splitTiffPageDescriptorsForClassicLimit,
} from '@pdf-core/tiffEncoding';
import {encode as encodePng, decode as decodePng} from 'fast-png';
import {addPngPhysicalResolution} from '@pdf-core/addPngPhysicalResolution';
import {addJpegJfifDensity} from '@pdf-core/addJpegJfifDensity';

describe('tiff encoding helpers', () => {
    it('partitions a 600-page book at the real Classic TIFF limit without allocating rasters', () => {
        const pages = Array.from({length: 600}, (_, index) => ({
            index,
            width: 1224,
            height: 1584,
            dataLength: 1224 * 1584 * 4,
            dpiX: 144,
            dpiY: 144,
        }));
        const groups = splitTiffPageDescriptorsForClassicLimit(pages);
        expect(groups.map((group) => group.length)).toEqual([553, 47]);
        expect(groups.flat()).toEqual(pages);
        expect(groups.flat().every((page, index) => page === pages[index])).toBe(true);
        for (const group of groups) {
            expect(estimateMultiPageTiffByteLength(group)).toBeLessThanOrEqual(0xffffffff);
        }
        expect(estimateMultiPageTiffByteLength([...groups[0]!, groups[1]![0]!])).toBeGreaterThan(0xffffffff);
        const oversizedPage = {
            width: 32768,
            height: 32768,
            dataLength: 2 ** 32,
        };
        expect(() => encodeMultiPageTiffHeader([oversizedPage])).toThrow('Classic TIFF');
        expect(() => splitTiffPageDescriptorsForClassicLimit([oversizedPage])).toThrow('A single TIFF page');
    });

    it('packs an exact two-page boundary and decodes all ordered pixels, densities and strip offsets', () => {
        const pages = Array.from({length: 5}, (_, index) => ({
            width: 1,
            height: 1,
            dataLength: 4,
            dpiX: 72 + index,
            dpiY: 144 + index,
            marker: index + 1,
        }));
        const limit = estimateMultiPageTiffByteLength(pages.slice(0, 2));
        const groups = splitTiffPageDescriptorsForClassicLimit(pages, limit);
        expect(groups.map((group) => group.length)).toEqual([2, 2, 1]);
        expect(splitTiffPageDescriptorsForClassicLimit([])).toEqual([]);
        expect(splitTiffPageDescriptorsForClassicLimit([pages[0]!])).toEqual([[pages[0]]]);
        const decodedMarkers: number[] = [];
        for (const group of groups) {
            const {header, firstDataOffset, totalByteLength} = encodeMultiPageTiffHeader(group);
            expect(firstDataOffset % 8).toBe(0);
            expect(totalByteLength).toBeLessThanOrEqual(limit);
            const bytes = new Uint8Array(totalByteLength);
            bytes.set(header);
            group.forEach((page, index) => bytes.set([page.marker, 20, 30, 255], firstDataOffset + index * 4));
            const frames = UTIF.decode(bytes);
            expect(frames).toHaveLength(group.length);
            for (const [index, frame] of frames.entries()) {
                const page = group[index]!;
                expect(frame.t256).toEqual([1]);
                expect(frame.t257).toEqual([1]);
                expect(frame.t282).toEqual([page.dpiX]);
                expect(frame.t283).toEqual([page.dpiY]);
                const offset = (frame.t273 as number[])[0]!;
                expect(offset).toBeGreaterThanOrEqual(firstDataOffset);
                expect(offset + 4).toBeLessThanOrEqual(bytes.byteLength);
                UTIF.decodeImage(bytes, frame);
                const rgba = UTIF.toRGBA8(frame);
                expect(Array.from(rgba)).toEqual([page.marker, 20, 30, 255]);
                decodedMarkers.push(rgba[0]!);
            }
            const view = new DataView(bytes.buffer);
            let offset = view.getUint32(4);
            for (let index = 0; index < group.length; index += 1) {
                offset = view.getUint32(offset + 2 + view.getUint16(offset) * 12);
            }
            expect(offset).toBe(0);
        }
        expect(decodedMarkers).toEqual([1, 2, 3, 4, 5]);
    });

    it('labels uncompressed RGBA pages as unassociated alpha and keeps straight samples', () => {
        // A saturated straight-alpha ramp: a reader that took these samples as
        // premultiplied would brighten the partially transparent pixels.
        const rgba = Uint8Array.of(255, 0, 128, 0, 255, 0, 128, 85, 255, 0, 128, 170, 255, 0, 128, 255);
        const {header, firstDataOffset, totalByteLength} = encodeMultiPageTiffHeader([{width: 4, height: 1, dataLength: rgba.byteLength}]);
        const bytes = new Uint8Array(totalByteLength);
        bytes.set(header);
        bytes.set(rgba, firstDataOffset);

        const [frame] = UTIF.decode(bytes);
        expect(frame?.t277).toEqual([4]);
        expect(frame?.t338).toEqual([2]);
        UTIF.decodeImage(bytes, frame!);
        expect(Array.from(UTIF.toRGBA8(frame!))).toEqual(Array.from(rgba));
    });

    it('labels staged Deflate RGBA pages as unassociated alpha', () => {
        const block = encodeClassicDeflateTiffIfdBlock({
            width: 4,
            height: 1,
            rowsPerStrip: 64,
            stripOffsets: [8n],
            stripByteLengths: [12],
            ifdOffset: 20n,
        });
        const view = new DataView(block.buffer, block.byteOffset, block.byteLength);
        const entries = Array.from({length: view.getUint16(0, false)}, (_, index) => ({
            tag: view.getUint16(2 + index * 12, false),
            count: view.getUint32(2 + index * 12 + 4, false),
            value: view.getUint16(2 + index * 12 + 8, false),
        }));
        expect(entries.find((entry) => entry.tag === 338)).toEqual({tag: 338, count: 1, value: 2});
    });

    it('writes IFD entries in ascending tag order and measures their exact size', () => {
        const {t305, t256, ...rest} = buildTiffImageIfd({width: 70_000, height: 1, dataLength: 280_000}, 8);
        const reordered = {t305, ...rest, t256};
        const bytes = writeClassicUncompressedIfds([reordered]);
        expect(bytes.byteLength).toBe(8 + measureClassicIfdBytes(reordered));

        const view = new DataView(bytes.buffer, bytes.byteOffset, bytes.byteLength);
        const tags = Array.from({length: view.getUint16(8, false)}, (_, index) => view.getUint16(10 + index * 12, false));
        expect(tags).toEqual([...tags].sort((left, right) => left - right));
        // Widths above 65535 need a LONG ImageWidth.
        expect(UTIF.decode(bytes)[0]?.t256).toEqual([70_000]);
        expect(() => writeClassicUncompressedIfds([{t999: [1]}])).toThrow('Unsupported TIFF tag type for tag 999');
    });

    it('encodes a multi-page TIFF header', () => {
        const ifds = [
            buildTiffImageIfd(
                {
                    width: 1,
                    height: 1,
                    dataLength: 4,
                },
                8,
            ),
            buildTiffImageIfd(
                {
                    width: 2,
                    height: 1,
                    dataLength: 8,
                },
                12,
            ),
        ];

        const bytes = writeClassicUncompressedIfds(ifds);
        const view = new DataView(bytes.buffer, bytes.byteOffset, bytes.byteLength);
        const firstIfdOffset = view.getUint32(4, false);
        const firstIfdEntryCount = view.getUint16(firstIfdOffset, false);
        const firstNextIfdOffset = view.getUint32(firstIfdOffset + 2 + firstIfdEntryCount * 12, false);
        const secondIfdEntryCount = view.getUint16(firstNextIfdOffset, false);
        const secondNextIfdOffset = view.getUint32(firstNextIfdOffset + 2 + secondIfdEntryCount * 12, false);

        expect(bytes[0]).toBe(77);
        expect(bytes[1]).toBe(77);
        expect(firstIfdOffset).toBeGreaterThan(0);
        expect(firstIfdEntryCount).toBeGreaterThan(0);
        expect(firstNextIfdOffset).toBeGreaterThan(firstIfdOffset);
        expect(secondIfdEntryCount).toBeGreaterThan(0);
        expect(secondNextIfdOffset).toBe(0);
    });

    it('writes each page density into its resolution tags', () => {
        const ifds = [
            buildTiffImageIfd(
                {
                    width: 1,
                    height: 1,
                    dataLength: 4,
                    dpiX: 300,
                    dpiY: 150,
                },
                8,
            ),
            buildTiffImageIfd(
                {
                    width: 2,
                    height: 1,
                    dataLength: 8,
                },
                12,
            ),
        ];

        const frames = UTIF.decode(writeClassicUncompressedIfds(ifds));

        // ResolutionUnit 2 is inches; a page without a density keeps the 72 DPI default.
        expect(frames.map((frame) => [frame.t282, frame.t283, frame.t296])).toEqual([
            [[300], [150], [2]],
            [[72], [72], [2]],
        ]);
    });
});

describe('JFIF density helper', () => {
    // SOI, then an APP0 "JFIF\0" segment with units 0 and 1x1 densities, then EOI.
    const jfifJpeg = Uint8Array.of(
        0xff,
        0xd8,
        0xff,
        0xe0,
        0x00,
        0x10,
        0x4a,
        0x46,
        0x49,
        0x46,
        0x00,
        0x01,
        0x01,
        0x00,
        0x00,
        0x01,
        0x00,
        0x01,
        0x00,
        0x00,
        0xff,
        0xd9,
    );

    it('records a valid density in units of dots per inch', () => {
        const output = addJpegJfifDensity(jfifJpeg, 300);

        // Units 1 is dots per inch; the X and Y densities follow as big-endian 16-bit values.
        expect(Array.from(output.subarray(13, 18))).toEqual([1, 0x01, 0x2c, 0x01, 0x2c]);
    });

    // An APP1 Exif segment in place of the APP0 JFIF segment, then EOI.
    const exifJpeg = Uint8Array.of(
        0xff,
        0xd8,
        0xff,
        0xe1,
        0x00,
        0x10,
        0x45,
        0x78,
        0x69,
        0x66,
        0x00,
        0x00,
        0x00,
        0x00,
        0x00,
        0x00,
        0x00,
        0x00,
        0xff,
        0xd9,
    );
    const pngBytes = Uint8Array.of(
        0x89,
        0x50,
        0x4e,
        0x47,
        0x0d,
        0x0a,
        0x1a,
        0x0a,
        0x00,
        0x00,
        0x00,
        0x0d,
        0x49,
        0x48,
        0x44,
        0x52,
        0x00,
        0x00,
    );

    it.each([
        ['an APP1 Exif header', exifJpeg],
        ['a PNG signature', pngBytes],
        ['a header shorter than the density fields', jfifJpeg.subarray(0, 17)],
    ])('returns %s unchanged even with a valid density', (_label, input) => {
        expect(addJpegJfifDensity(input, 300)).toEqual(input);
    });

    it.each([0, -300, Number.NaN, Number.POSITIVE_INFINITY])(
        'ignores the invalid density %s and returns the JFIF bytes unchanged',
        (dpi) => {
            expect(addJpegJfifDensity(jfifJpeg, dpi)).toEqual(jfifJpeg);
        },
    );
});

describe('PNG density', () => {
    function chunkTypes(bytes: Uint8Array) {
        const view = new DataView(bytes.buffer, bytes.byteOffset, bytes.byteLength);
        const types: string[] = [];
        for (let offset = 8; offset < bytes.byteLength; offset += view.getUint32(offset) + 12) {
            types.push(String.fromCharCode(...bytes.subarray(offset + 4, offset + 8)));
        }
        return types;
    }

    it.each([0, 1, 2])('replaces %s existing density chunks with one before image data', (existingChunks) => {
        const encoded = encodePng({
            width: 1,
            height: 1,
            channels: 3,
            data: Uint8Array.of(17, 33, 55),
        });
        // fast-png encodes no pHYs; insert a valid 96 DPI chunk after IHDR.
        const density = Uint8Array.of(
            0x00,
            0x00,
            0x00,
            0x09,
            0x70,
            0x48,
            0x59,
            0x73,
            0x00,
            0x00,
            0x0e,
            0xc4,
            0x00,
            0x00,
            0x0e,
            0xc4,
            0x01,
            0x95,
            0x2b,
            0x0e,
            0x1b,
        );
        const png = Uint8Array.from([
            ...encoded.subarray(0, 33),
            ...(existingChunks ? density : []),
            ...encoded.subarray(33, -12),
            ...(existingChunks === 2 ? density : []),
            ...encoded.subarray(-12),
        ]);
        expect(chunkTypes(png).filter((type) => type === 'pHYs')).toHaveLength(existingChunks);
        expect(decodePng(png).resolution?.x).toBe(existingChunks ? 3780 : undefined);
        const bytes = addPngPhysicalResolution(png, 300);
        const chunks = chunkTypes(bytes);
        expect(chunks.filter((type) => type === 'pHYs')).toHaveLength(1);
        expect(chunks.indexOf('pHYs')).toBeLessThan(chunks.indexOf('IDAT'));
        const decoded = decodePng(bytes);
        expect(decoded.resolution).toEqual({
            x: 11811,
            y: 11811,
            unit: 1,
        });
        expect(Array.from(decoded.data)).toEqual([17, 33, 55]);
    });
});
