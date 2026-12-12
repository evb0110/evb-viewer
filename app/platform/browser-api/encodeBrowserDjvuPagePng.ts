import type { IDjvuLibreDocument } from '@djvu-core/djvuLibreEngine';
import type { INativeWasmTool } from '@app/platform/browser/nativeWasmTool';
import { encodeRgbPngFastWithWasm } from '@app/platform/browser-api/browserRasterIoWasm';

export interface IBrowserDjvuPagePng {
    width: number;
    height: number;
    png: Uint8Array<ArrayBuffer>;
}

/**
 * Renders one DjVu page as opaque RGB and encodes it as PNG with the raster
 * I/O WASM, reading the pixels straight from the decoder's memory. Returns
 * `null` when the encoder cannot load or fails, or the page has no image, so
 * the caller encodes it through Canvas instead. Decode errors still throw.
 */
export async function encodeBrowserDjvuPagePng(
    doc: Pick<IDjvuLibreDocument, 'renderPageScoped'>,
    loadTool: () => Promise<INativeWasmTool>,
    pageNumber: number,
): Promise<IBrowserDjvuPagePng | null> {
    let tool: INativeWasmTool;
    try {
        tool = await loadTool();
    } catch {
        return null;
    }
    return doc.renderPageScoped(
        pageNumber,
        {
            mode: 'color',
            pixelFormat: 'rgb',
        },
        ({ present, width, height, bytes }) => {
            if (!present || width <= 0 || height <= 0 || bytes.byteLength !== width * height * 3) {
                return null;
            }
            try {
                return {
                    width,
                    height,
                    png: encodeRgbPngFastWithWasm(tool, width, height, bytes),
                };
            } catch {
                return null;
            }
        },
    );
}
