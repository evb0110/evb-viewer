import { existsSync } from 'node:fs';
import { join, sep, resolve } from 'node:path';

// Differential tests read the pinned development dependency directly. These
// fonts and decoders are never resolved by the application.
const PDFJS_NODE_MAX_INTERMEDIATE_CANVAS_BYTES = 128 * 1024 * 1024;

function resolvePdfjsNodeOracleAssetUrls(assetRoot: string) {
    const directory = (name: string) => {
        const assetDir = join(assetRoot, name);
        if (!existsSync(assetDir)) {
            throw new Error(`PDF.js asset directory is missing: ${assetDir}`);
        }
        return assetDir.endsWith(sep) ? `${assetDir.slice(0, -1)}/` : `${assetDir}/`;
    };
    return {
        standardFontDataUrl: directory('standard_fonts'),
        cMapUrl: directory('cmaps'),
        wasmUrl: directory('wasm'),
        iccUrl: directory('iccs'),
    };
}

export function createPdfjsNodeDocumentOptions(assetRoot = resolve('node_modules/pdfjs-dist')) {
    return {
        verbosity: 0,
        ...resolvePdfjsNodeOracleAssetUrls(assetRoot),
        cMapPacked: true,
        useSystemFonts: false,
        useWorkerFetch: false,
        canvasMaxAreaInBytes: PDFJS_NODE_MAX_INTERMEDIATE_CANVAS_BYTES,
    };
}
