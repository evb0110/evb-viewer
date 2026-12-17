interface IBrowserWasmAssetEntry {
    path: string;
    sha256: string;
}

declare const assets: {
    'evb-djvu.wasm': IBrowserWasmAssetEntry;
    'evb-engine.wasm': IBrowserWasmAssetEntry;
    'evb-engine-threads.wasm': IBrowserWasmAssetEntry;
    'evb-pdf-reader.wasm': IBrowserWasmAssetEntry;
    'evb-pdf-search.wasm': IBrowserWasmAssetEntry;
    'evb-pdf-tile.wasm': IBrowserWasmAssetEntry;
};

export default assets;
