import { readFileSync } from 'node:fs';
import { readFile } from 'node:fs/promises';
import { join } from 'node:path';
import { describe, expect, it, vi } from 'vitest';
import type { TPdfViewerQuery } from '@contracts/pdfViewerData';
import { classifyBrowserDirectWasmImage, readBrowserRasterImageMetadata } from '@app/platform/browser-api/browserRasterImageMetadata';
import { assertBrowserCombinedPdfOutputBytes } from '@app/platform/browser-api/createCombinedPdfFromPaths';
import { probeBrowserImageFile, PDF_IMAGE_PLACEMENT_RESOURCE_LIMITS } from '@app/platform/browser-api/browserImageResourcePolicy';

const NativeWebAssembly = WebAssembly;

const pageOpsWorkerMock = vi.hoisted(() => ({
    run: vi.fn(),
}));

vi.mock('@app/platform/browser-api/browserPageOpsWorkerClient', () => ({
    runBrowserPageOpsWorkerRequest: pageOpsWorkerMock.run,
}));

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
    it.each([6] as const)('reads JPEG EXIF orientation %i before decode', async (orientation) => {
        expect(readBrowserRasterImageMetadata(jpegWithExifOrientation(orientation), '.jpg')).toMatchObject({
            width: 800,
            height: 1200,
            orientation,
        });
        const file = new File([jpegWithExifOrientation(orientation)], 'oriented.jpg', { type: 'image/jpeg' });
        const probed = await probeBrowserImageFile(file, PDF_IMAGE_PLACEMENT_RESOURCE_LIMITS);
        expect(probed.width).toBe(orientation >= 5 ? 1200 : 800);
        expect(probed.height).toBe(orientation >= 5 ? 800 : 1200);
        expect(probed.orientation ?? 1).toBe(orientation);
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

    it('checks nonempty output', () => {
        expect(() => assertBrowserCombinedPdfOutputBytes(new Uint8Array())).toThrow('ERR_BROWSER_PDF_COMBINE_INVALID_OUTPUT');
    });

    it('classifies proven ordinary BMP, GIF, and WebP variants for direct WASM decode and retains exceptions on Canvas', () => {
        const fixture = (name: string) =>
            new Uint8Array(readFileSync(join(process.cwd(), 'tests/fixtures/browser/image-combine-w01', name)));

        // Direct BMP variants
        expect(classifyBrowserDirectWasmImage(fixture('bmp-24-no-density.bmp'), '.bmp')).toEqual({
            canDirectDecode: true,
            needsExplicit72DpiPageSize: false,
        });
        expect(classifyBrowserDirectWasmImage(fixture('bmp-24-300dpi.bmp'), '.bmp')).toEqual({
            canDirectDecode: true,
            needsExplicit72DpiPageSize: true,
        });
        expect(classifyBrowserDirectWasmImage(fixture('bmp-24-unequal-dpi.bmp'), '.bmp')).toEqual({
            canDirectDecode: true,
            needsExplicit72DpiPageSize: true,
        });
        expect(classifyBrowserDirectWasmImage(fixture('bmp-bitfields-16.bmp'), '.bmp')).toEqual({
            canDirectDecode: true,
            needsExplicit72DpiPageSize: false,
        });
        expect(classifyBrowserDirectWasmImage(fixture('bmp-32-no-alpha-mask.bmp'), '.bmp')).toEqual({
            canDirectDecode: true,
            needsExplicit72DpiPageSize: false,
        });
        expect(classifyBrowserDirectWasmImage(fixture('bmp-32-with-alpha-mask.bmp'), '.bmp')).toEqual({
            canDirectDecode: true,
            needsExplicit72DpiPageSize: false,
        });

        // Retained BMP variants: V5 embedded ICC, V4 calibrated RGB, OS/2 12-byte DIB, unsupported BI_JPEG
        expect(classifyBrowserDirectWasmImage(fixture('bmp-24-v5-adobe-rgb.bmp'), '.bmp').canDirectDecode).toBe(false);
        const v4Calibrated = fixture('bmp-32-with-alpha-mask.bmp').slice();
        new DataView(v4Calibrated.buffer).setUint32(70, 0, true); // LCS_CALIBRATED_RGB
        expect(classifyBrowserDirectWasmImage(v4Calibrated, '.bmp').canDirectDecode).toBe(false);
        const os2Bmp = new Uint8Array(26);
        os2Bmp[0] = 0x42;
        os2Bmp[1] = 0x4d;
        new DataView(os2Bmp.buffer).setUint32(14, 12, true);
        new DataView(os2Bmp.buffer).setUint16(18, 16, true);
        new DataView(os2Bmp.buffer).setUint16(20, 8, true);
        expect(readBrowserRasterImageMetadata(os2Bmp, '.bmp')).toMatchObject({ width: 16, height: 8 });
        expect(classifyBrowserDirectWasmImage(os2Bmp, '.bmp').canDirectDecode).toBe(false);
        const os2Short16Bmp = new Uint8Array(30);
        os2Short16Bmp[0] = 0x42;
        os2Short16Bmp[1] = 0x4d;
        new DataView(os2Short16Bmp.buffer).setUint32(14, 16, true);
        new DataView(os2Short16Bmp.buffer).setUint32(18, 24, true);
        new DataView(os2Short16Bmp.buffer).setUint32(22, 16, true);
        expect(readBrowserRasterImageMetadata(os2Short16Bmp, '.bmp')).toMatchObject({ width: 24, height: 16 });
        expect(classifyBrowserDirectWasmImage(os2Short16Bmp, '.bmp').canDirectDecode).toBe(false);
        const biJpegBmp = fixture('bmp-24-no-density.bmp').slice();
        new DataView(biJpegBmp.buffer).setUint32(30, 4, true); // BI_JPEG
        expect(classifyBrowserDirectWasmImage(biJpegBmp, '.bmp').canDirectDecode).toBe(false);

        // Direct GIF variants
        for (const name of ['gif-static.gif', 'gif-transparent.gif', 'gif-animated-subframe.gif']) {
            expect(classifyBrowserDirectWasmImage(fixture(name), '.gif')).toEqual({
                canDirectDecode: true,
                needsExplicit72DpiPageSize: false,
            });
        }
        // Retained GIF variant: ICC profile application extension (ICCRGBG1012)
        const baseGif = fixture('gif-static.gif');
        const iccExt = new Uint8Array([0x21, 0xff, 0x0b, 0x49, 0x43, 0x43, 0x52, 0x47, 0x42, 0x47, 0x31, 0x30, 0x31, 0x32, 0x00]);
        const iccGif = new Uint8Array(baseGif.length + iccExt.length);
        iccGif.set(baseGif.subarray(0, 13), 0);
        iccGif.set(iccExt, 13);
        iccGif.set(baseGif.subarray(13), 13 + iccExt.length);
        expect(classifyBrowserDirectWasmImage(iccGif, '.gif').canDirectDecode).toBe(false);

        // Direct WebP variants
        for (const name of ['webp-lossy.webp', 'webp-lossless.webp', 'webp-alpha.webp', 'webp-animated.webp', 'webp-odd-dims.webp']) {
            expect(classifyBrowserDirectWasmImage(fixture(name), '.webp')).toEqual({
                canDirectDecode: true,
                needsExplicit72DpiPageSize: false,
            });
        }

        // Retained WebP variants: embedded ICC, EXIF orientation != 1, animated partial first frame
        expect(classifyBrowserDirectWasmImage(fixture('webp-icc-adobe-rgb.webp'), '.webp').canDirectDecode).toBe(false);
        expect(classifyBrowserDirectWasmImage(fixture('webp-exif-orient6.webp'), '.webp').canDirectDecode).toBe(false);

        // EXIF orientation === 1 WebP is allowed direct
        const webpExifOrient1 = fixture('webp-exif-orient6.webp').slice();
        const exifOffset = Buffer.from(webpExifOrient1).indexOf('EXIF');
        // Orientation tag value byte in our 26-byte TIFF EXIF payload is at payload+18
        webpExifOrient1[exifOffset + 8 + 18] = 1;
        expect(classifyBrowserDirectWasmImage(webpExifOrient1, '.webp').canDirectDecode).toBe(true);

        // Animated WebP with non-zero frame 0 offset stays on Canvas
        const webpAnimSubframe = fixture('webp-animated.webp').slice();
        const anmfOffset = Buffer.from(webpAnimSubframe).indexOf('ANMF');
        webpAnimSubframe[anmfOffset + 8] = 3; // frameX = 6 != 0
        expect(classifyBrowserDirectWasmImage(webpAnimSubframe, '.webp').canDirectDecode).toBe(false);
    });
});

describe('browser image export DPI planning', () => {
    it('samples source DPI within the selected pages and guards even unprobed page dimensions', async () => {
        const { createCanvas } = await import('@napi-rs/canvas');
        const { PDFDocument } = await import('pdf-lib');
        const { browserImageExportConfig } = await import('@app/platform/browser-api/browserImageExportConfig');
        const { tryRunBrowserPageOpsWithWasm } = await import('@app/platform/browser-api/tryRunBrowserPageOpsWithWasm');
        const { loadBrowserPdfDocument } = await import('@app/platform/browser-api/loadBrowserPdfDocument');
        const wasmBytes = await readFile(join(process.cwd(), 'public/wasm/evb-pdf-page-ops.wasm'));

        class RangeBlob extends Blob {
            public readonly log: { wholeReads: number };
            private readonly payload: Uint8Array;

            public constructor(payload: Uint8Array, log: { wholeReads: number } = { wholeReads: 0 }) {
                super([]);
                this.payload = payload;
                this.log = log;
            }

            public override get size() {
                return this.payload.byteLength;
            }

            public override slice(start = 0, end = this.payload.byteLength) {
                return new RangeBlob(this.payload.subarray(start, end), this.log);
            }

            public read(): ArrayBuffer {
                return this.payload.slice().buffer;
            }

            public override arrayBuffer(): Promise<ArrayBuffer> {
                this.log.wholeReads += 1;
                return Promise.reject(new Error('DPI planning must read the PDF by range, never whole'));
            }
        }

        vi.stubGlobal('location', { href: 'https://viewer.test/workspace' });
        vi.stubGlobal('WebAssembly', NativeWebAssembly);
        vi.stubGlobal(
            'fetch',
            vi.fn(async () => new Response(Uint8Array.from(wasmBytes).buffer)),
        );
        vi.stubGlobal(
            'FileReaderSync',
            class {
                public readAsArrayBuffer(blob: Blob) {
                    if (!(blob instanceof RangeBlob)) {
                        throw new TypeError('Expected a RangeBlob slice');
                    }
                    return blob.read();
                }
            },
        );
        pageOpsWorkerMock.run.mockImplementation(async (type: 'readViewerData', payload: { source: Blob; query: TPdfViewerQuery }) =>
            tryRunBrowserPageOpsWithWasm(type, payload),
        );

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
        const source = new RangeBlob(new Uint8Array(await pdf.save()));
        const document = await loadBrowserPdfDocument(source);
        try {
            expect(await browserImageExportConfig(document, [1, 2, 3, 4, 5, 6, 7, 8, 9, 10])).toBe(58);
            expect(await browserImageExportConfig(document, [1, 2, 4, 5, 6, 7, 9, 10])).toBe(96);
            expect(await browserImageExportConfig(document, [3])).toBe(1200);
            expect(source.log.wholeReads).toBe(0);
        } finally {
            await document.loadingTask.destroy();
            vi.unstubAllGlobals();
        }
    });
});
