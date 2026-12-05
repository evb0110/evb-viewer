import {createHash} from 'node:crypto';
import {readFileSync} from 'node:fs';
import {resolve} from 'node:path';
import {inflateSync} from 'node:zlib';
import {beforeEach, describe, expect, it} from 'vitest';
import {decode as decodePng, encode as encodePng} from 'fast-png';
import {resolveWasmUrl} from '@app/platform/browser/loadWasmWithDeadline';
import {PRECOMPILED_WASM_MODULE_MESSAGE_TYPE} from '@contracts/precompiledWasmModule';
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

    it('returns null synchronously when the Wasm module is not ready yet (instant JS fallback)', () => {
        expect(isBrowserRasterIoWasmReady()).toBe(false);
        const rgb = Uint8Array.from([10, 20, 30, 40, 50, 60]);
        expect(tryEncodeRgbPngFastWithReadyWasm(2, 1, rgb)).toBeNull();
    });

    it('ignores precompiled modules for other paths', () => {
        expect(registerReadyBrowserRasterIoWasmModule('/wasm/evb-scan-cleanup.wasm', rasterIoWasmModule)).toBe(false);
        expect(registerReadyBrowserRasterIoWasmModule(`https://elsewhere.test${BROWSER_RASTER_IO_WASM_PATH}`, rasterIoWasmModule)).toBe(
            false,
        );
        expect(registerReadyBrowserRasterIoWasmModule(`${BROWSER_RASTER_IO_WASM_PATH}?old=1`, rasterIoWasmModule)).toBe(false);
        expect(isBrowserRasterIoWasmReady()).toBe(false);
    });

    it('encodes exact RGB pixels via Rust Up-filtered fast PNG when ready and matches fast-png decoded pixels', () => {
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

        const jsPng = encodePng({width, height, data: rgb, channels: 3, depth: 8}, {zlib: {level: 1}});
        const decodedWasm = decodePng(wasmPng!);
        const decodedJs = decodePng(jsPng);
        expect(decodedWasm.width).toBe(width);
        expect(decodedWasm.height).toBe(height);
        expect(decodedWasm.channels).toBe(3);
        expect(decodedWasm.depth).toBe(8);
        expect(new Uint8Array(decodedWasm.data)).toEqual(rgb);
        expect(new Uint8Array(decodedWasm.data)).toEqual(new Uint8Array(decodedJs.data));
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
        const posted: Array<{message: unknown; transfer: Transferable[] | undefined}> = [];
        let messageListener: ((event: MessageEvent<unknown>) => void) | null = null;
        let nextPostResolve: ((entry: {message: unknown; transfer: Transferable[] | undefined}) => void) | null = null;
        const fakeSelf = {
            location: {href: 'https://viewer.test/'},
            addEventListener(type: string, listener: (event: MessageEvent<unknown>) => void) {
                if (type === 'message') {
                    messageListener = listener;
                }
            },
            postMessage(message: unknown, transfer?: Transferable[]) {
                const entry = {message, transfer};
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
                new Promise<{message: unknown; transfer: Transferable[] | undefined}>((resolve) => {
                    nextPostResolve = resolve;
                    messageListener!({data: {id, type: 'encode-png', payload: {ppm: makePpm()}}} as MessageEvent<unknown>);
                });

            // 1. Before precompiled Wasm module arrives: uses fast-png JS fallback immediately (filter type 0).
            const jsReply = await dispatchEncode(1);
            const jsPayload = jsReply.message as {ok: boolean; data: {png: Uint8Array}};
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
            const wasmPayload = wasmReply.message as {ok: boolean; data: {png: Uint8Array}};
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
});
