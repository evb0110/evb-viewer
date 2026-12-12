import { join } from 'node:path';
import { readDesktopWasmPins } from '../scripts/desktopWasmManifest.mjs';

const DESKTOP_WASM_PINS_SYMBOL = Symbol.for('evb.test.desktopWasmPins');

function getCachedDesktopWasmPins() {
    const cached: unknown = Reflect.get(process, DESKTOP_WASM_PINS_SYMBOL);
    if (cached && typeof cached === 'object') {
        return { ...cached };
    }
    const pins = readDesktopWasmPins(join(import.meta.dirname, '..'));
    Reflect.set(process, DESKTOP_WASM_PINS_SYMBOL, Object.freeze({ ...pins }));
    return pins;
}

// Test processes call Desktop source helpers without the Electron build's manifest define.
Object.defineProperty(globalThis, '__EVB_DESKTOP_WASM_SHA256__', {
    configurable: true,
    writable: true,
    value: getCachedDesktopWasmPins(),
});
