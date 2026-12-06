import {browserWasmPath} from './browserWasmAssets';

export type TBrowserToolPanel = 'scan-cleanup' | 'optimize' | 'ocr';

export const BROWSER_SCAN_CLEANUP_WASM_PATH = browserWasmPath('evb-scan-cleanup.wasm');
export const BROWSER_SCAN_CLEANUP_THREADS_WASM_PATH = browserWasmPath('evb-scan-cleanup-threads.wasm');
export const PDF_IMAGE_COMBINE_WASM_PATH = browserWasmPath('evb-pdf-image-combine.wasm');
export const BROWSER_OCR_ENGINE_WASM_PATH = browserWasmPath('evb-tesseract.wasm');
export const BROWSER_OCR_ENGINE_GLUE_PATH = browserWasmPath('evb-tesseract.mjs');
