import {readFileSync} from 'node:fs';
import {resolve} from 'node:path';
import {beforeEach, describe, expect, it, vi} from 'vitest';
import {decode as decodePng} from 'fast-png';
import type {IDjvuRenderPageOptions, IDjvuScopedRenderedPage} from '@djvu-core/djvuLibreTypes';
import type {INativeWasmTool} from '@app/platform/browser/nativeWasmTool';
import {
    BROWSER_RASTER_IO_WASM_PATH,
    loadBrowserRasterIoWasmTool,
    registerReadyBrowserRasterIoWasmModule,
    resetBrowserRasterIoWasmForTests,
} from '@app/platform/browser-api/browserRasterIoWasm';
import {encodeBrowserDjvuPagePng} from '@app/platform/browser-api/encodeBrowserDjvuPagePng';
import {addPngPhysicalResolution} from '@pdf-core/addPngPhysicalResolution';

const rasterIoWasmModule = new WebAssembly.Module(readFileSync(resolve(process.cwd(), 'public/wasm/evb-raster-io.wasm')));

function createRgbPage(width: number, height: number) {
    const rgb = new Uint8Array(width * height * 3);
    for (let index = 0; index < rgb.byteLength; index += 1) {
        rgb[index] = (index * 37 + (index >>> 5) * 11 + 3) & 0xff;
    }
    return rgb;
}

function createScopedDoc(page: Partial<IDjvuScopedRenderedPage> & Pick<IDjvuScopedRenderedPage, 'width' | 'height' | 'bytes'>) {
    const doc = {
        async renderPageScoped<T>(
            _pageNumber: number,
            _options: IDjvuRenderPageOptions | undefined,
            consume: (rendered: IDjvuScopedRenderedPage) => T,
        ) {
            return consume({
                present: true,
                format: 'rgb',
                ...page,
            });
        },
    };
    vi.spyOn(doc, 'renderPageScoped');
    return doc;
}

function readChunks(png: Uint8Array) {
    const view = new DataView(png.buffer, png.byteOffset, png.byteLength);
    const chunks: Array<{type: string; data: Uint8Array}> = [];
    for (let offset = 8; offset < png.byteLength;) {
        const length = view.getUint32(offset);
        chunks.push({
            type: String.fromCharCode(...png.subarray(offset + 4, offset + 8)),
            data: png.subarray(offset + 8, offset + 8 + length),
        });
        offset += 12 + length;
    }
    return chunks;
}

describe('encodeBrowserDjvuPagePng', () => {
    beforeEach(() => {
        resetBrowserRasterIoWasmForTests();
        registerReadyBrowserRasterIoWasmModule(`https://viewer.test${BROWSER_RASTER_IO_WASM_PATH}`, rasterIoWasmModule);
    });

    it('encodes the decoder RGB render as an RGB PNG with exact pixels', async () => {
        const width = 61;
        const height = 23;
        const rgb = createRgbPage(width, height);
        const doc = createScopedDoc({width, height, bytes: rgb});

        const encoded = await encodeBrowserDjvuPagePng(doc, loadBrowserRasterIoWasmTool, 4);

        expect(doc.renderPageScoped).toHaveBeenCalledWith(4, {mode: 'color', pixelFormat: 'rgb'}, expect.any(Function));
        expect(encoded).toMatchObject({width, height});
        const decoded = decodePng(encoded!.png);
        expect(decoded).toMatchObject({width, height, channels: 3, depth: 8});
        expect(Buffer.from(decoded.data as Uint8Array).equals(Buffer.from(rgb))).toBe(true);
    });

    it('keeps exact export density in one pHYs chunk ahead of the image data', async () => {
        const width = 9;
        const height = 5;
        const doc = createScopedDoc({width, height, bytes: createRgbPage(width, height)});
        const encoded = await encodeBrowserDjvuPagePng(doc, loadBrowserRasterIoWasmTool, 1);

        const chunks = readChunks(addPngPhysicalResolution(encoded!.png, 300));
        const types = chunks.map((chunk) => chunk.type);
        expect(types.filter((type) => type === 'pHYs')).toHaveLength(1);
        expect(types.indexOf('pHYs')).toBeLessThan(types.indexOf('IDAT'));
        const physical = new DataView(chunks[types.indexOf('pHYs')]!.data.slice().buffer);
        // 300 dpi is 11,811 pixels per metre on both axes, in metres.
        expect([physical.getUint32(0), physical.getUint32(4), physical.getUint8(8)]).toEqual([11811, 11811, 1]);
    });

    it('returns null without rendering when the raster I/O WASM cannot load', async () => {
        const doc = createScopedDoc({width: 2, height: 2, bytes: createRgbPage(2, 2)});
        const encoded = await encodeBrowserDjvuPagePng(doc, () => Promise.reject(new Error('404')), 1);
        expect(encoded).toBeNull();
        expect(doc.renderPageScoped).not.toHaveBeenCalled();
    });

    it('returns null when the encoder fails', async () => {
        const failingTool = {
            alloc: () => 0,
        } as unknown as INativeWasmTool;
        const doc = createScopedDoc({width: 2, height: 2, bytes: createRgbPage(2, 2)});
        await expect(encodeBrowserDjvuPagePng(doc, async () => failingTool, 1)).resolves.toBeNull();
    });

    it.each([
        ['an absent image', {present: false, width: 2, height: 2, bytes: new Uint8Array(12)}],
        ['a non-RGB raster', {width: 2, height: 2, bytes: new Uint8Array(16)}],
        ['an empty raster', {width: 0, height: 0, bytes: new Uint8Array(0)}],
    ])('returns null for %s', async (_label, page) => {
        const encoded = await encodeBrowserDjvuPagePng(createScopedDoc(page), loadBrowserRasterIoWasmTool, 1);
        expect(encoded).toBeNull();
    });

    it('propagates decode errors instead of hiding them behind the fallback', async () => {
        const doc = {
            renderPageScoped: vi.fn(() => Promise.reject(new RangeError('DjVu page 9 is outside the document'))),
        };
        await expect(encodeBrowserDjvuPagePng(doc, loadBrowserRasterIoWasmTool, 9)).rejects.toThrow(RangeError);
    });
});
