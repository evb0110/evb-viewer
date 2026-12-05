import {REQUIRED_WEB_WASM_ASSETS, TESSERACT_ENGINE_REVISION} from './wasm-artifacts.mjs';

export {REQUIRED_WEB_WASM_ASSETS};

export const REQUIRED_WEB_FILE_ASSETS = [
    {relativePath: 'pdf/pdf.worker.min.mjs'},
    {relativePath: 'pdf/wasm/openjpeg.wasm'},
    {relativePath: 'pdf/wasm/jbig2.wasm'},
    {relativePath: 'pdf/wasm/qcms_bg.wasm'},
    {relativePath: 'pdf/cmaps/Adobe-CNS1-UCS2.bcmap'},
    {relativePath: 'pdf/cmaps/Adobe-GB1-UCS2.bcmap'},
    {relativePath: 'pdf/cmaps/Adobe-Japan1-UCS2.bcmap'},
    {relativePath: 'pdf/cmaps/Adobe-Korea1-UCS2.bcmap'},
];

export const REQUIRED_WEB_OUTPUT_CONTRACTS = ['electron/index.html'];

// Check that the glue files exist before validating them against their WASM partners.
export const REQUIRED_WEB_DEPLOY_ASSETS = [
    ...REQUIRED_WEB_FILE_ASSETS,
    {relativePath: 'wasm/evb-tesseract.mjs'},
    {relativePath: `wasm/evb-tesseract-${TESSERACT_ENGINE_REVISION}.mjs`},
    {relativePath: 'wasm/evb-qpdf.mjs'},
    {relativePath: 'wasm/evb-djvulibre.mjs'},
    ...REQUIRED_WEB_WASM_ASSETS,
];
