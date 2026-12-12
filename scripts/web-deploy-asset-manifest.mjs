import { REQUIRED_WEB_WASM_ASSETS, TESSERACT_ENGINE_REVISION } from './wasm-artifacts.mjs';

export { REQUIRED_WEB_WASM_ASSETS };

export const REQUIRED_WEB_OUTPUT_CONTRACTS = ['electron/index.html', 'licenses/THIRD-PARTY-NOTICES.txt'];

// Check that the glue files exist before validating them against their WASM partners.
export const REQUIRED_WEB_DEPLOY_ASSETS = [
    { relativePath: 'wasm/evb-tesseract.mjs' },
    { relativePath: `wasm/evb-tesseract-${TESSERACT_ENGINE_REVISION}.mjs` },
    { relativePath: 'wasm/evb-qpdf.mjs' },
    { relativePath: 'wasm/evb-djvulibre.mjs' },
    ...REQUIRED_WEB_WASM_ASSETS,
];
