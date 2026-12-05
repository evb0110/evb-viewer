import {describe, expect, it} from 'vitest';
import UTIF from 'utif';
import {encodeMultiPageTiffHeader, estimateMultiPageTiffByteLength, splitTiffPageDescriptorsForClassicLimit} from '@pdf-core/tiffEncoding';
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
    it.each([
        ['an APP1 Exif header', exifJpeg],
        ['a header shorter than the density fields', jfifJpeg.subarray(0, 17)],
    ])('returns %s unchanged even with a valid density', (_label, input) => {
        expect(addJpegJfifDensity(input, 300)).toEqual(input);
    });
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

    it.each([0, 2])('replaces %s existing density chunks with one before image data', (existingChunks) => {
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
