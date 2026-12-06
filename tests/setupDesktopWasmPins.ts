import {join} from 'node:path';
import {readDesktopWasmPins} from '../scripts/desktopWasmManifest.mjs';

// Test processes call Desktop source helpers without the Electron build's manifest define.
Object.defineProperty(globalThis, '__EVB_DESKTOP_WASM_SHA256__', {
    configurable: true,
    writable: true,
    value: readDesktopWasmPins(join(import.meta.dirname, '..')),
});
