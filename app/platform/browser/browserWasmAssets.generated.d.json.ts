interface IBrowserWasmAssetEntry {
    path: string;
    sha256: string;
}

declare const assets: {
    'evb-djvulibre.mjs': IBrowserWasmAssetEntry;
    'evb-djvulibre.wasm': IBrowserWasmAssetEntry;
    'evb-engine.wasm': IBrowserWasmAssetEntry;
    'evb-engine-threads.wasm': IBrowserWasmAssetEntry;
    'evb-pdf-image-combine-host.wasm': IBrowserWasmAssetEntry;
    'evb-pdf-page-ops.wasm': IBrowserWasmAssetEntry;
    'evb-pdf-reader.wasm': IBrowserWasmAssetEntry;
    'evb-pdf-search.wasm': IBrowserWasmAssetEntry;
    'evb-pdf-tile.wasm': IBrowserWasmAssetEntry;
    'evb-qpdf.mjs': IBrowserWasmAssetEntry;
    'evb-qpdf.wasm': IBrowserWasmAssetEntry;
    'evb-raster-io.wasm': IBrowserWasmAssetEntry;
    'evb-scan-cleanup-threads.wasm': IBrowserWasmAssetEntry;
    'evb-scan-cleanup.wasm': IBrowserWasmAssetEntry;
    'evb-tesseract.mjs': IBrowserWasmAssetEntry;
    'evb-tesseract.wasm': IBrowserWasmAssetEntry;
};

export default assets;
