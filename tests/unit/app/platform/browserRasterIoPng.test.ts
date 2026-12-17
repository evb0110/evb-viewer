import { createHash } from 'node:crypto';
import { readFileSync } from 'node:fs';
import { resolve } from 'node:path';
import { inflateSync } from 'node:zlib';
import { beforeEach, describe, expect, it } from 'vitest';
import { decodePng, decodeTiff, encodePng, encodeTiff } from '@scripts/lib/raster-io-codec.mjs';
import { encodeRgbPngFallback } from '@app/platform/browser-api/encodeRgbPngFallback';
import { resolveWasmUrl } from '@app/platform/browser/loadWasmWithDeadline';
import { PRECOMPILED_WASM_MODULE_MESSAGE_TYPE } from '@contracts/precompiledWasmModule';
import {
    BROWSER_RASTER_IO_WASM_PATH,
    isBrowserRasterIoWasmReady,
    registerReadyBrowserRasterIoWasmModule,
    resetBrowserRasterIoWasmForTests,
    tryEncodeRgbPngFastWithReadyWasm,
} from '@app/platform/browser-api/browserRasterIoWasm';

const rasterIoWasmBytes = new Uint8Array(readFileSync(resolve(process.cwd(), 'public/wasm/evb-raster-io.wasm')));
const rasterIoWasmModule = new WebAssembly.Module(rasterIoWasmBytes);

function extractIdatBytes(png: Uint8Array): Uint8Array {
    const view = new DataView(png.buffer, png.byteOffset, png.byteLength);
    const chunks: Uint8Array[] = [];
    for (let offset = 8; offset < png.byteLength;) {
        const length = view.getUint32(offset, false);
        const type = String.fromCharCode(png[offset + 4]!, png[offset + 5]!, png[offset + 6]!, png[offset + 7]!);
        if (type === 'IDAT') {
            chunks.push(png.subarray(offset + 8, offset + 8 + length));
        }
        offset += 12 + length;
    }
    const total = chunks.reduce((sum, chunk) => sum + chunk.byteLength, 0);
    const out = new Uint8Array(total);
    let pos = 0;
    for (const chunk of chunks) {
        out.set(chunk, pos);
        pos += chunk.byteLength;
    }
    return out;
}

describe('browserRasterIoWasm preview RGB PNG (W06-1)', () => {
    beforeEach(() => {
        resetBrowserRasterIoWasmForTests();
    });

    it('encodes exact RGB pixels via Rust Up-filtered fast PNG when ready and matches pure-JS fallback decoded pixels', () => {
        const width = 47;
        const height = 31;
        const rgb = new Uint8Array(width * height * 3);
        for (let i = 0; i < rgb.byteLength; i += 1) {
            rgb[i] = (i * 41 + 17) & 0xff;
        }

        expect(registerReadyBrowserRasterIoWasmModule(resolveWasmUrl(BROWSER_RASTER_IO_WASM_PATH), rasterIoWasmModule)).toBe(true);
        expect(isBrowserRasterIoWasmReady()).toBe(true);

        const wasmPng = tryEncodeRgbPngFastWithReadyWasm(width, height, rgb);
        expect(wasmPng).not.toBeNull();

        // Rust encode_png_fast uses PNG Up filter (type 2) on every scanline.
        const inflated = inflateSync(extractIdatBytes(wasmPng!));
        const rowStride = 1 + width * 3;
        expect(inflated.byteLength).toBe(height * rowStride);
        for (let y = 0; y < height; y += 1) {
            expect(inflated[y * rowStride]).toBe(2);
        }

        const jsPng = encodeRgbPngFallback(width, height, rgb);
        const decodedWasm = decodePng(wasmPng!);
        const decodedJs = decodePng(jsPng);
        expect(decodedWasm.width).toBe(width);
        expect(decodedWasm.height).toBe(height);
        expect(decodedWasm.channels).toBe(3);
        expect(decodedWasm.depth).toBe(8);
        expect(new Uint8Array(decodedWasm.data)).toEqual(rgb);
        expect(new Uint8Array(decodedWasm.data)).toEqual(new Uint8Array(decodedJs.data));
        // Also verify general Rust PNG encoder produces bit-identical pixels.
        const rustGeneralPng = encodePng({ width, height, data: rgb, channels: 3, depth: 8 }, { zlib: { level: 1 } });
        expect(new Uint8Array(decodePng(rustGeneralPng).data)).toEqual(rgb);
    });

    it('falls back cleanly (returns null) on invalid dimensions, mismatched payload length, or incompatible module', () => {
        // Minimal valid WASM module missing evb_raster_io exports.
        const incompatibleModule = new WebAssembly.Module(Uint8Array.from([0x00, 0x61, 0x73, 0x6d, 0x01, 0x00, 0x00, 0x00]));
        registerReadyBrowserRasterIoWasmModule(BROWSER_RASTER_IO_WASM_PATH, incompatibleModule);
        expect(tryEncodeRgbPngFastWithReadyWasm(2, 2, new Uint8Array(12))).toBeNull();
        expect(isBrowserRasterIoWasmReady()).toBe(false);

        registerReadyBrowserRasterIoWasmModule(BROWSER_RASTER_IO_WASM_PATH, rasterIoWasmModule);
        expect(tryEncodeRgbPngFastWithReadyWasm(0, 2, new Uint8Array(0))).toBeNull();
        expect(tryEncodeRgbPngFastWithReadyWasm(2, 2, new Uint8Array(11))).toBeNull();
        // Subsequent valid call still works after an invalid call.
        const valid = tryEncodeRgbPngFastWithReadyWasm(2, 2, new Uint8Array(12));
        expect(valid).not.toBeNull();
        expect(decodePng(valid!).width).toBe(2);
    });

    it('routes browserScanCleanup.worker.ts encode-png to instant JS fallback when unready and to Wasm once precompiled module arrives', async () => {
        const posted: Array<{ message: unknown; transfer: Transferable[] | undefined }> = [];
        let messageListener: ((event: MessageEvent<unknown>) => void) | null = null;
        let nextPostResolve: ((entry: { message: unknown; transfer: Transferable[] | undefined }) => void) | null = null;
        const fakeSelf = {
            location: { href: 'https://viewer.test/' },
            addEventListener(type: string, listener: (event: MessageEvent<unknown>) => void) {
                if (type === 'message') {
                    messageListener = listener;
                }
            },
            postMessage(message: unknown, transfer?: Transferable[]) {
                const entry = { message, transfer };
                posted.push(entry);
                const resolve = nextPostResolve;
                nextPostResolve = null;
                resolve?.(entry);
            },
        };
        const previousSelf = Reflect.get(globalThis, 'self');
        Reflect.set(globalThis, 'self', fakeSelf);
        try {
            await import('@app/platform/browser-api/browserScanCleanup.worker');
            expect(messageListener).not.toBeNull();

            const width = 23;
            const height = 19;
            const rgb = new Uint8Array(width * height * 3);
            for (let i = 0; i < rgb.byteLength; i += 1) {
                rgb[i] = (i * 29 + 5) & 0xff;
            }
            const header = new TextEncoder().encode(`P6\n${width} ${height}\n255\n`);
            const makePpm = () => {
                const ppm = new Uint8Array(header.byteLength + rgb.byteLength);
                ppm.set(header, 0);
                ppm.set(rgb, header.byteLength);
                return ppm;
            };

            const dispatchEncode = (id: number) =>
                new Promise<{ message: unknown; transfer: Transferable[] | undefined }>((resolve) => {
                    nextPostResolve = resolve;
                    messageListener!({ data: { id, type: 'encode-png', payload: { ppm: makePpm() } } } as MessageEvent<unknown>);
                });

            // 1. Before precompiled Wasm module arrives: uses pure-JS fallback immediately (filter type 0).
            const jsReply = await dispatchEncode(1);
            const jsPayload = jsReply.message as { ok: boolean; data: { png: Uint8Array } };
            expect(jsPayload.ok).toBe(true);
            const jsInflated = inflateSync(extractIdatBytes(jsPayload.data.png));
            expect(jsInflated[0]).toBe(0);
            expect(new Uint8Array(decodePng(jsPayload.data.png).data)).toEqual(rgb);
            expect(jsReply.transfer).toEqual([jsPayload.data.png.buffer]);

            // 2. Deliver precompiled evb-raster-io.wasm module message.
            messageListener!({
                data: {
                    type: PRECOMPILED_WASM_MODULE_MESSAGE_TYPE,
                    path: resolveWasmUrl(BROWSER_RASTER_IO_WASM_PATH),
                    module: rasterIoWasmModule,
                    digest: createHash('sha256').update(rasterIoWasmBytes).digest('hex'),
                },
            } as MessageEvent<unknown>);

            // 3. Subsequent encode-png uses Rust Wasm Up-filtered fast PNG (filter type 2) with exact pixel match.
            const wasmReply = await dispatchEncode(2);
            const wasmPayload = wasmReply.message as { ok: boolean; data: { png: Uint8Array } };
            expect(wasmPayload.ok).toBe(true);
            const wasmInflated = inflateSync(extractIdatBytes(wasmPayload.data.png));
            expect(wasmInflated[0]).toBe(2);
            expect(new Uint8Array(decodePng(wasmPayload.data.png).data)).toEqual(rgb);
            expect(wasmReply.transfer).toEqual([wasmPayload.data.png.buffer]);
        } finally {
            if (previousSelf === undefined) {
                Reflect.deleteProperty(globalThis, 'self');
            } else {
                Reflect.set(globalThis, 'self', previousSelf);
            }
        }
    });

    it('round-trips pure-JS RGB8 PNG fallback across multi-block (>65535 byte) images without WASM or OffscreenCanvas', () => {
        const width = 200;
        const height = 130;
        const rgb = new Uint8Array(width * height * 3);
        for (let i = 0; i < rgb.byteLength; i += 1) {
            rgb[i] = (i * 131 + 7) & 0xff;
        }
        const png = encodeRgbPngFallback(width, height, rgb);
        const decoded = decodePng(png, { checkCrc: true });
        expect(decoded.width).toBe(width);
        expect(decoded.height).toBe(height);
        expect(decoded.channels).toBe(3);
        expect(decoded.depth).toBe(8);
        expect(new Uint8Array(decoded.data)).toEqual(rgb);
    });

    it('preserves bit-identical PNG samples across bit depths, alpha, palette+tRNS, 16-bit, pHYs, tEXt, and CRC checks', () => {
        // 1-bit packed gray
        const gray1 = Uint8Array.of(0b10110000, 0b01001000);
        const dGray1 = decodePng(encodePng({ width: 5, height: 2, depth: 1, channels: 1, data: gray1 }));
        expect({ width: dGray1.width, height: dGray1.height, depth: dGray1.depth, channels: dGray1.channels }).toEqual({
            width: 5,
            height: 2,
            depth: 1,
            channels: 1,
        });
        expect(new Uint8Array(dGray1.data)).toEqual(gray1);

        // 2-bit and 4-bit packed gray
        const gray2 = Uint8Array.of(0b11100100);
        expect(new Uint8Array(decodePng(encodePng({ width: 4, height: 1, depth: 2, channels: 1, data: gray2 })).data)).toEqual(gray2);
        const gray4 = Uint8Array.of(0xf0, 0x3a);
        expect(new Uint8Array(decodePng(encodePng({ width: 4, height: 1, depth: 4, channels: 1, data: gray4 })).data)).toEqual(gray4);

        // 8-bit GrayAlpha and RGBA
        const ga8 = Uint8Array.of(12, 64, 240, 200);
        const dGa8 = decodePng(encodePng({ width: 2, height: 1, depth: 8, channels: 2, data: ga8 }));
        expect(dGa8.channels).toBe(2);
        expect(new Uint8Array(dGa8.data)).toEqual(ga8);
        const rgba8 = Uint8Array.of(255, 0, 128, 85, 10, 20, 30, 255);
        const dRgba8 = decodePng(encodePng({ width: 2, height: 1, depth: 8, channels: 4, data: rgba8 }));
        expect(dRgba8.channels).toBe(4);
        expect(new Uint8Array(dRgba8.data)).toEqual(rgba8);

        // 16-bit RGB and RGBA
        const rgb16 = Uint16Array.of(0x1234, 0x5678, 0x9abc, 0x00ff, 0xff00, 0xffff);
        const dRgb16 = decodePng(encodePng({ width: 2, height: 1, depth: 16, channels: 3, data: rgb16 }));
        expect(dRgb16.depth).toBe(16);
        expect(dRgb16.data).toBeInstanceOf(Uint16Array);
        expect(dRgb16.data).toEqual(rgb16);

        // Indexed palette with and without tRNS alpha
        const paletteRgb = [
            [255, 0, 0],
            [0, 255, 0],
            [0, 0, 255],
        ];
        const idx = Uint8Array.of(0, 1, 2, 1);
        const dPal = decodePng(encodePng({ width: 2, height: 2, depth: 8, channels: 1, data: idx, palette: paletteRgb }));
        expect(dPal.palette).toEqual(paletteRgb);
        expect(new Uint8Array(dPal.data)).toEqual(idx);

        const paletteRgba = [
            [255, 0, 0, 0],
            [0, 255, 0, 128],
            [0, 0, 255, 255],
        ];
        const dPalAlpha = decodePng(encodePng({ width: 2, height: 2, depth: 8, channels: 1, data: idx, palette: paletteRgba }));
        expect(dPalAlpha.palette).toEqual(paletteRgba);
        expect(new Uint8Array(dPalAlpha.data)).toEqual(idx);

        // pHYs + tEXt + CRC validation
        const withMeta = encodePng({
            width: 1,
            height: 1,
            channels: 3,
            data: Uint8Array.of(9, 8, 7),
            resolution: { x: 11811, y: 11811, unit: 1 },
            text: { Title: 'Demo' },
        });
        const dMeta = decodePng(withMeta, { checkCrc: true });
        expect(dMeta.resolution).toEqual({ x: 11811, y: 11811, unit: 1 });
        expect(dMeta.text).toEqual({ Title: 'Demo' });
        const corrupted = withMeta.slice();
        corrupted[corrupted.byteLength - 13]! ^= 0xff;
        expect(() => decodePng(corrupted, { checkCrc: true })).toThrow();
    });

    it('round-trips straight-alpha RGBA8 TIFF with DPI tags through Rust tiff codec', () => {
        const rgba = Uint8Array.of(255, 0, 128, 0, 255, 0, 128, 85, 255, 0, 128, 170, 255, 0, 128, 255);
        const tiffBytes = encodeTiff(rgba, 4, 1, { dpiX: 288, dpiY: 144, resolutionUnit: 2 });
        expect(Array.from(tiffBytes.subarray(0, 4))).toEqual([0x49, 0x49, 42, 0]);
        const [frame] = decodeTiff(tiffBytes);
        expect(frame?.width).toBe(4);
        expect(frame?.height).toBe(1);
        expect(frame?.samplesPerPixel).toBe(4);
        expect(frame?.extraSamples).toEqual([2]);
        expect(frame?.resolutionUnit).toBe(2);
        expect(frame?.xResolution).toBe(288);
        expect(frame?.yResolution).toBe(144);
        expect(Array.from(frame!.rgba)).toEqual(Array.from(rgba));
    });
});
