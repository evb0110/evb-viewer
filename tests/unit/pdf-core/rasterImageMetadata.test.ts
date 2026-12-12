import { describe, expect, it } from 'vitest';
import {
    exifOrientationRotationDegrees,
    readRasterImageMetadata,
    readRasterImageMetadataByRange,
    readRasterImageMetadataByRangeAsync,
    type TExifOrientation,
} from '@pdf-core/rasterImageMetadata';
import { createTiffBytes } from './createTiffBytes';

const ascii = (text: string) => [...text].map((char) => char.charCodeAt(0));
const u16be = (value: number) => [(value >>> 8) & 0xff, value & 0xff];
const u16le = (value: number) => [value & 0xff, (value >>> 8) & 0xff];
const u32be = (value: number) => [...u16be(value >>> 16), ...u16be(value & 0xffff)];
const u32le = (value: number) => [...u16le(value & 0xffff), ...u16le(value >>> 16)];

function segment(marker: number, payload: number[]) {
    return [0xff, marker, ...u16be(payload.length + 2), ...payload];
}

/** An EXIF APP1 payload whose IFD0 holds one Orientation entry. */
function exifPayload(orientation: number, bigEndian = false) {
    const u16 = bigEndian ? u16be : u16le;
    const u32 = bigEndian ? u32be : u32le;
    return [
        ...ascii('Exif\0\0'),
        ...ascii(bigEndian ? 'MM' : 'II'),
        ...u16(42),
        ...u32(8),
        ...u16(1),
        ...u16(0x0112),
        ...u16(3),
        ...u32(1),
        ...u16(orientation),
        0,
        0,
        ...u32(0),
    ];
}

function jpeg(segments: number[][], scanBytes = 0) {
    const sof = segment(0xc0, [8, ...u16be(1200), ...u16be(800), 3, 1, 0x11, 0, 2, 0x11, 0, 3, 0x11, 0]);
    return new Uint8Array([0xff, 0xd8, ...segments.flat(), ...sof, 0xff, 0xda, ...new Array<number>(scanBytes).fill(0x55), 0xff, 0xd9]);
}

function png(chunks: Array<[string, number[]]>, colorType = 2) {
    const chunk = ([type, data]: [string, number[]]) => [...u32be(data.length), ...ascii(type), ...data, 0, 0, 0, 0];
    const ihdr: [string, number[]] = ['IHDR', [...u32be(640), ...u32be(480), 8, colorType, 0, 0, 0]];
    return new Uint8Array([0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a, ...[ihdr, ...chunks].flatMap(chunk)]);
}

function trackedReader(bytes: Uint8Array) {
    const reads = { bytes: 0 };
    return {
        reads,
        read: (offset: number, length: number) => {
            const chunk = bytes.slice(offset, offset + length);
            reads.bytes += chunk.byteLength;
            return chunk;
        },
    };
}

describe('readRasterImageMetadata', () => {
    it.each([1, 2, 3, 4, 5, 6, 7, 8] as const)(
        'reads EXIF orientation %i in both byte orders and maps it to a page transform',
        (orientation) => {
            for (const bigEndian of [false, true]) {
                expect(readRasterImageMetadata(jpeg([segment(0xe1, exifPayload(orientation, bigEndian))]))).toEqual({
                    format: 'jpeg',
                    width: 800,
                    height: 1200,
                    channels: 3,
                    bitsPerSample: 8,
                    dpi: null,
                    orientation,
                });
            }
            const transforms: Record<TExifOrientation, number> = { 1: 0, 2: 360, 3: 180, 4: 540, 5: 450, 6: 90, 7: 630, 8: 270 };
            expect(exifOrientationRotationDegrees(orientation)).toBe(transforms[orientation]);
        },
    );

    it('keeps EXIF orientation across XMP APP1 segments and treats invalid values as upright', () => {
        const xmp = segment(0xe1, ascii('http://ns.adobe.com/xap/1.0/\0<x:xmpmeta/>'));
        expect(readRasterImageMetadata(jpeg([xmp, segment(0xe1, exifPayload(6)), xmp]))?.orientation).toBe(6);
        expect(readRasterImageMetadata(jpeg([segment(0xe1, exifPayload(9))]))?.orientation).toBe(1);
    });

    it('reads JFIF density, skips fill bytes and standalone markers, and stops at the scan', async () => {
        const jfif = (units: number, density: number) =>
            segment(0xe0, [...ascii('JFIF\0'), 1, 2, units, ...u16be(density), ...u16be(density), 0, 0]);
        expect(readRasterImageMetadata(jpeg([jfif(1, 300)]))?.dpi).toBe(300);
        expect(readRasterImageMetadata(jpeg([jfif(2, 118)]))?.dpi).toBe(300);
        expect(readRasterImageMetadata(jpeg([jfif(0, 1)]))?.dpi).toBeNull();
        expect(readRasterImageMetadata(jpeg([[0xff, 0xff], [0xff, 0xd0], segment(0xe1, exifPayload(8))]))).toMatchObject({
            width: 800,
            orientation: 8,
        });

        // A long scan is never read: only marker headers and metadata payloads are.
        const bytes = jpeg([segment(0xfe, new Array<number>(65_000).fill(0x20)), segment(0xe1, exifPayload(5))], 1 << 20);
        const reader = trackedReader(bytes);
        expect(readRasterImageMetadataByRange(bytes.length, reader.read)?.orientation).toBe(5);
        expect(reader.reads.bytes).toBeLessThan(200);
        await expect(
            readRasterImageMetadataByRangeAsync(bytes.length, async (offset, length) => reader.read(offset, length)),
        ).resolves.toEqual(readRasterImageMetadata(bytes));
    });

    it('reads PNG size, channels and pHYs density recorded before the image data', () => {
        expect(readRasterImageMetadata(png([['pHYs', [...u32be(11_811), ...u32be(11_811), 1]]]))).toEqual({
            format: 'png',
            width: 640,
            height: 480,
            channels: 3,
            bitsPerSample: 8,
            dpi: 300,
            orientation: 1,
        });
        expect(readRasterImageMetadata(png([['pHYs', [...u32be(11_811), ...u32be(11_811), 0]]], 6))).toMatchObject({
            channels: 4,
            dpi: null,
        });
        expect(
            readRasterImageMetadata(
                png([
                    ['IDAT', [0]],
                    ['pHYs', [...u32be(11_811), ...u32be(11_811), 1]],
                ]),
            )?.dpi,
        ).toBeNull();
        expect(readRasterImageMetadata(png([]).subarray(0, 20))).toBeNull();
    });

    it('reads binary Netpbm headers with comments and rejects invalid maxvals', () => {
        const netpbm = (header: string) => new Uint8Array(ascii(header));
        expect(readRasterImageMetadata(netpbm('P6\n# scan\n12 16\n255\n'))).toMatchObject({
            format: 'netpbm',
            width: 12,
            height: 16,
            channels: 3,
            bitsPerSample: 8,
        });
        expect(readRasterImageMetadata(netpbm('P5 4#c\n2 65535\n'))).toMatchObject({ width: 4, height: 2, channels: 1, bitsPerSample: 16 });
        expect(readRasterImageMetadata(netpbm('P4\n9 3\n'))).toMatchObject({ width: 9, height: 3, channels: 1, bitsPerSample: 1 });
        expect(readRasterImageMetadata(netpbm('P6\n12 16\n70000\n'))).toBeNull();
        expect(readRasterImageMetadata(netpbm('P6\n12 16'))).toBeNull();
    });

    it('reads the first frame of a multipage classic or BigTIFF and returns null for a damaged chain', async () => {
        const frames = [
            { width: 2550, height: 3300 },
            { width: 1700, height: 2200 },
        ];
        for (const options of [{}, { bigTiff: true, bigEndian: true }]) {
            const bytes = createTiffBytes(frames, { ...options, pixelBytesPerFrame: 4096 });
            expect(readRasterImageMetadata(bytes)).toMatchObject({ format: 'tiff', width: 2550, height: 3300 });
            await expect(
                readRasterImageMetadataByRangeAsync(bytes.length, async (offset, length) => bytes.slice(offset, offset + length)),
            ).resolves.toMatchObject({ width: 2550, height: 3300 });
        }
        expect(readRasterImageMetadata(createTiffBytes(frames, { loopLastDirectoryToFirst: true }))).toBeNull();
    });

    it('reads GIF, WebP, BMP and JPEG 2000 sizes and rejects unknown or zero-sized headers', () => {
        expect(readRasterImageMetadata(new Uint8Array([...ascii('GIF89a'), ...u16le(32), ...u16le(24), 0, 0, 0]))).toMatchObject({
            format: 'gif',
            width: 32,
            height: 24,
        });
        const webp = new Uint8Array(30);
        webp.set([...ascii('RIFF'), 0, 0, 0, 0, ...ascii('WEBPVP8X')]);
        webp.set([0xff, 0x03, 0x00, 0xff, 0x01, 0x00], 24);
        expect(readRasterImageMetadata(webp)).toMatchObject({ format: 'webp', width: 1024, height: 512 });
        const bmp = new Uint8Array(54);
        bmp.set([...ascii('BM'), ...u32le(54), 0, 0, 0, 0, ...u32le(54), ...u32le(40), ...u32le(16), ...u32le(0xfffffff6)]);
        expect(readRasterImageMetadata(bmp)).toMatchObject({ format: 'bmp', width: 16, height: 10 });
        const jp2 = new Uint8Array([
            ...[0, 0, 0, 12, 0x6a, 0x50, 0x20, 0x20, 13, 10, 0x87, 10],
            ...u32be(30),
            ...ascii('jp2h'),
            ...u32be(22),
            ...ascii('ihdr'),
            ...u32be(480),
            ...u32be(640),
            0,
            3,
            7,
            7,
            0,
            0,
        ]);
        expect(readRasterImageMetadata(jp2)).toMatchObject({ format: 'jp2', width: 640, height: 480 });
        expect(readRasterImageMetadata(new Uint8Array(ascii('%PDF-1.7\n')))).toBeNull();
        expect(readRasterImageMetadata(new Uint8Array([...ascii('GIF89a'), 0, 0, 0, 0]))).toBeNull();
    });
});
