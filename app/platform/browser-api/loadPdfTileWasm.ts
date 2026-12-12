import { browserWasmPath } from '@app/platform/browser/browserWasmAssets';
import { compileWasmModuleOnce } from '@app/platform/browser/loadWasmWithDeadline';

/**
 * Lazily fetches and compiles `evb-pdf-tile.wasm` once per thread through the
 * content-addressed browser asset manifest and verified WASM loader.
 */
export async function loadPdfTileWasm(): Promise<WebAssembly.Module> {
    if (typeof WebAssembly === 'undefined' || typeof fetch !== 'function') {
        throw new Error('This browser cannot run WebAssembly');
    }
    const { module } = await compileWasmModuleOnce(browserWasmPath('evb-pdf-tile.wasm'));
    return module;
}
