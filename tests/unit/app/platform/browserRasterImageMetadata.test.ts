import {describe, expect, it, vi} from 'vitest';
import {readBrowserRasterImageMetadata, readBrowserTiffFrameDpi} from '@app/platform/browser-api/browserRasterImageMetadata';
import {assertBrowserCombinedPdfOutputBytes} from '@app/platform/browser-api/createCombinedPdfFromPaths';
import {probeBrowserImageFile, PDF_IMAGE_PLACEMENT_RESOURCE_LIMITS} from '@app/platform/browser-api/browserImageResourcePolicy';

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
    it.each([1, 2, 3, 4, 5, 6, 7, 8] as const)('reads JPEG EXIF orientation %i before decode', async (orientation) => {
        expect(readBrowserRasterImageMetadata(jpegWithExifOrientation(orientation), '.jpg')).toMatchObject({
            width: 800,
            height: 1200,
            orientation,
        });
        const file = new File([jpegWithExifOrientation(orientation)], 'oriented.jpg', {type: 'image/jpeg'});
        const probed = await probeBrowserImageFile(file, PDF_IMAGE_PLACEMENT_RESOURCE_LIMITS);
        expect(probed.width).toBe(orientation >= 5 ? 1200 : 800);
        expect(probed.height).toBe(orientation >= 5 ? 800 : 1200);
        expect(probed.orientation ?? 1).toBe(orientation);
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
            return {bytes, view};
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
        const coreFile = new File([core.bytes], 'core.bmp', {type: 'image/bmp'});
        await expect(probeBrowserImageFile(coreFile, PDF_IMAGE_PLACEMENT_RESOURCE_LIMITS)).resolves.toMatchObject({
            width: 16,
            height: 10,
        });

        // 16-byte OS/2 2.x short header and 64-byte OS/2 2.x full header (unsigned 32-bit dims)
        for (const dibSize of [16, 64]) {
            const os2 = writeBmpHeader(dibSize, 14 + dibSize);
            os2.view.setUint32(18, 32, true);
            os2.view.setUint32(22, 24, true);
            expect(readBrowserRasterImageMetadata(os2.bytes, '.bmp')).toMatchObject({width: 32, height: 24});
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
            expect(readBrowserRasterImageMetadata(info.bytes, '.bmp')).toMatchObject({width: 16, height: 10});
        }

        // Oversized BMP still trips the placement pixel cap
        const huge = writeBmpHeader(40, 54);
        huge.view.setInt32(18, 40_000, true);
        huge.view.setInt32(22, 40_000, true);
        expect(readBrowserRasterImageMetadata(huge.bytes, '.bmp')).toMatchObject({width: 40_000, height: 40_000});
        const hugeFile = new File([huge.bytes], 'huge.bmp', {type: 'image/bmp'});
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

    it('reads rational TIFF resolution values and centimeter units', () => {
        expect(
            readBrowserTiffFrameDpi({
                t282: [300, 2],
                t283: [[600, 4]],
                t296: 3,
            }),
        ).toBe(381);
    });

    it('checks nonempty output', () => {
        expect(() => assertBrowserCombinedPdfOutputBytes(new Uint8Array())).toThrow('ERR_BROWSER_PDF_COMBINE_INVALID_OUTPUT');
        expect(() => assertBrowserCombinedPdfOutputBytes(new Uint8Array(16 * 1024 * 1024 + 1))).not.toThrow();
    });
});

describe('browser image export DPI planning', () => {
    it('samples source DPI within the selected pages and guards even unprobed page dimensions', async () => {
        const {createCanvas, DOMMatrix, ImageData, Path2D} = await import('@napi-rs/canvas');
        vi.stubGlobal('DOMMatrix', DOMMatrix);
        vi.stubGlobal('ImageData', ImageData);
        vi.stubGlobal('Path2D', Path2D);
        const {PDFDocument} = await import('pdf-lib');
        const pdfjs = await import('pdfjs-dist/legacy/build/pdf.mjs');
        const {browserImageExportConfig} = await import('@app/platform/browser-api/browserImageExportConfig');
        const pdf = await PDFDocument.create();
        const scan = createCanvas(96, 144);
        scan.getContext('2d').fillRect(0, 0, scan.width, scan.height);
        const image = await pdf.embedPng(scan.toBuffer('image/png'));
        for (let pageNumber = 1; pageNumber <= 10; pageNumber += 1) {
            const page = pdf.addPage(pageNumber === 8 ? [10000, 72] : [72, 108]);
            if (pageNumber !== 8) {
                // Page 3 is outside the eight evenly spread full-document probes.
                const width = pageNumber === 3 ? 5.76 : 72;
                page.drawImage(image, {
                    x: 0,
                    y: 0,
                    width,
                    height: width * 1.5,
                });
            }
        }
        const task = pdfjs.getDocument({data: await pdf.save()});
        try {
            const document = await task.promise;
            expect(await browserImageExportConfig(document, [1, 2, 3, 4, 5, 6, 7, 8, 9, 10])).toBe(58);
            expect(await browserImageExportConfig(document, [1, 2, 4, 5, 6, 7, 9, 10])).toBe(96);
            expect(await browserImageExportConfig(document, [3])).toBe(1200);
        } finally {
            await task.destroy();
            vi.unstubAllGlobals();
        }
    });
});
