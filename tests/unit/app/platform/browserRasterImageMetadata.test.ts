import { describe, expect, it } from 'vitest';
import { readBrowserRasterImageMetadata } from '@app/platform/browser-api/browserRasterImageMetadata';
import { probeBrowserImageFile, PDF_IMAGE_PLACEMENT_RESOURCE_LIMITS } from '@app/platform/browser-api/browserImageResourcePolicy';

function jpegWithExifOrientation(orientation: 1 | 2 | 3 | 4 | 5 | 6 | 7 | 8) {
    return new Uint8Array([
        0xff,
        0xd8,
        0xff,
        0xe1,
        0x00,
        0x22,
        0x45,
        0x78,
        0x69,
        0x66,
        0x00,
        0x00,
        0x49,
        0x49,
        0x2a,
        0x00,
        0x08,
        0x00,
        0x00,
        0x00,
        0x01,
        0x00,
        0x12,
        0x01,
        0x03,
        0x00,
        0x01,
        0x00,
        0x00,
        0x00,
        orientation,
        0x00,
        0x00,
        0x00,
        0x00,
        0x00,
        0x00,
        0x00,
        0xff,
        0xc0,
        0x00,
        0x11,
        0x08,
        0x04,
        0xb0,
        0x03,
        0x20,
        0x03,
        0x01,
        0x11,
        0x00,
        0x02,
        0x11,
        0x00,
        0x03,
        0x11,
        0x00,
        0xff,
        0xda,
    ]);
}

describe('browserRasterImageMetadata', () => {
    it('reads JPEG EXIF orientation 6 before decode', async () => {
        const jpeg = jpegWithExifOrientation(6);
        expect(readBrowserRasterImageMetadata(jpeg, '.jpg')).toMatchObject({
            width: 800,
            height: 1200,
            orientation: 6,
        });
        const file = new File([jpeg], 'oriented.jpg', { type: 'image/jpeg' });
        const probed = await probeBrowserImageFile(file, PDF_IMAGE_PLACEMENT_RESOURCE_LIMITS);
        expect(probed).toMatchObject({ width: 1200, height: 800, orientation: 6 });
    });

    it('keeps JPEG EXIF orientation 6 when a later APP1 segment contains XMP', () => {
        const jpeg = jpegWithExifOrientation(6);
        const xmp = new TextEncoder().encode('http://ns.adobe.com/xap/1.0/\0<x:xmpmeta/>');
        const app1 = new Uint8Array([0xff, 0xe1, 0x00, xmp.length + 2, ...xmp]);
        const sofOffset = 38;
        const bytes = new Uint8Array([...jpeg.subarray(0, sofOffset), ...app1, ...jpeg.subarray(sofOffset)]);

        expect(readBrowserRasterImageMetadata(bytes, '.jpg')).toMatchObject({ width: 800, height: 1200, orientation: 6 });
    });

    it('reads WebP extended canvas dimensions before decode', () => {
        const bytes = new Uint8Array(30);
        bytes.set(new TextEncoder().encode('RIFF'), 0);
        bytes.set(new TextEncoder().encode('WEBP'), 8);
        bytes.set(new TextEncoder().encode('VP8X'), 12);
        bytes.set([0xff, 0x03, 0x00], 24);
        bytes.set([0xff, 0x01, 0x00], 27);
        expect(readBrowserRasterImageMetadata(bytes, '.webp')).toMatchObject({
            width: 1024,
            height: 512,
        });
    });

    it('reads BMP dimensions by DIB header version and rejects truncated or invalid headers', async () => {
        const writeBmpHeader = (dibSize: number, totalLength: number) => {
            const bytes = new Uint8Array(totalLength);
            bytes[0] = 0x42;
            bytes[1] = 0x4d;
            const view = new DataView(bytes.buffer);
            view.setUint32(2, totalLength, true);
            view.setUint32(14, dibSize, true);
            return { bytes, view };
        };

        // 12-byte BITMAPCOREHEADER (16 x 10, 1 plane, 24 bpp)
        const core = writeBmpHeader(12, 26);
        core.view.setUint16(18, 16, true);
        core.view.setUint16(20, 10, true);
        core.view.setUint16(22, 1, true);
        core.view.setUint16(24, 24, true);
        expect(readBrowserRasterImageMetadata(core.bytes, '.bmp')).toMatchObject({
            width: 16,
            height: 10,
            dpi: 72,
            orientation: 1,
        });
        const coreFile = new File([core.bytes], 'core.bmp', { type: 'image/bmp' });
        await expect(probeBrowserImageFile(coreFile, PDF_IMAGE_PLACEMENT_RESOURCE_LIMITS)).resolves.toMatchObject({
            width: 16,
            height: 10,
        });

        // 16-byte OS/2 2.x short header and 64-byte OS/2 2.x full header (unsigned 32-bit dims)
        for (const dibSize of [16, 64]) {
            const os2 = writeBmpHeader(dibSize, 14 + dibSize);
            os2.view.setUint32(18, 32, true);
            os2.view.setUint32(22, 24, true);
            expect(readBrowserRasterImageMetadata(os2.bytes, '.bmp')).toMatchObject({ width: 32, height: 24 });
        }

        // 40-byte BITMAPINFOHEADER (bottom-up +10, top-down -10) and 124-byte BITMAPV5HEADER
        for (const [dibSize, height] of [
            [40, 10],
            [40, -10],
            [108, 10],
            [124, -10],
        ] as const) {
            const info = writeBmpHeader(dibSize, 14 + dibSize);
            info.view.setInt32(18, 16, true);
            info.view.setInt32(22, height, true);
            expect(readBrowserRasterImageMetadata(info.bytes, '.bmp')).toMatchObject({ width: 16, height: 10 });
        }

        // Oversized BMP still trips the placement pixel cap
        const huge = writeBmpHeader(40, 54);
        huge.view.setInt32(18, 40_000, true);
        huge.view.setInt32(22, 40_000, true);
        expect(readBrowserRasterImageMetadata(huge.bytes, '.bmp')).toMatchObject({ width: 40_000, height: 40_000 });
        const hugeFile = new File([huge.bytes], 'huge.bmp', { type: 'image/bmp' });
        await expect(probeBrowserImageFile(hugeFile, PDF_IMAGE_PLACEMENT_RESOURCE_LIMITS)).rejects.toThrow();

        // Invalid dimensions, unknown pre-INFO DIB sizes, and truncated declared headers return null
        const zeroCore = writeBmpHeader(12, 26);
        zeroCore.view.setUint16(18, 0, true);
        zeroCore.view.setUint16(20, 10, true);
        expect(readBrowserRasterImageMetadata(zeroCore.bytes, '.bmp')).toBeNull();

        const negWidthInfo = writeBmpHeader(40, 54);
        negWidthInfo.view.setInt32(18, -16, true);
        negWidthInfo.view.setInt32(22, 10, true);
        expect(readBrowserRasterImageMetadata(negWidthInfo.bytes, '.bmp')).toBeNull();

        const minIntHeightInfo = writeBmpHeader(40, 54);
        minIntHeightInfo.view.setInt32(18, 16, true);
        minIntHeightInfo.view.setInt32(22, -2_147_483_648, true);
        expect(readBrowserRasterImageMetadata(minIntHeightInfo.bytes, '.bmp')).toBeNull();

        const unknownDib = writeBmpHeader(24, 38);
        unknownDib.view.setUint32(18, 16, true);
        unknownDib.view.setUint32(22, 10, true);
        expect(readBrowserRasterImageMetadata(unknownDib.bytes, '.bmp')).toBeNull();

        expect(readBrowserRasterImageMetadata(core.bytes.subarray(0, 21), '.bmp')).toBeNull();
        expect(readBrowserRasterImageMetadata(core.bytes.subarray(0, 22), '.bmp')).toBeNull();
        expect(readBrowserRasterImageMetadata(core.bytes.subarray(0, 25), '.bmp')).toBeNull();

        const truncatedInfo = writeBmpHeader(40, 53);
        truncatedInfo.view.setInt32(18, 16, true);
        truncatedInfo.view.setInt32(22, 10, true);
        expect(readBrowserRasterImageMetadata(truncatedInfo.bytes, '.bmp')).toBeNull();
    });
});
