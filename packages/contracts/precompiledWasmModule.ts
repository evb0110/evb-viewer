export const PRECOMPILED_WASM_MODULE_MESSAGE_TYPE = 'evb:precompiled-wasm-module';

export interface IPrecompiledWasmModuleMessage {
    type: typeof PRECOMPILED_WASM_MODULE_MESSAGE_TYPE;
    path: string;
    module: WebAssembly.Module;
    digest: string;
}

export function isRealWasmModule(value: unknown): value is WebAssembly.Module {
    return typeof WebAssembly !== 'undefined' && typeof WebAssembly.Module === 'function' && value instanceof WebAssembly.Module;
}

export function isWasmSha256(value: unknown): value is string {
    return typeof value === 'string' && /^[0-9a-f]{64}$/u.test(value);
}

export function isPrecompiledWasmModuleMessage(data: unknown) {
    return typeof data === 'object' && data !== null && Reflect.get(data, 'type') === PRECOMPILED_WASM_MODULE_MESSAGE_TYPE;
}

/**
 * Validates an incoming worker control message carrying a precompiled
 * `WebAssembly.Module`. Returns the typed message when valid, `null` when
 * the message is not a preload message or has invalid fields.
 */
export function parsePrecompiledWasmModuleMessage(data: unknown): IPrecompiledWasmModuleMessage | null {
    if (!isPrecompiledWasmModuleMessage(data)) {
        return null;
    }
    const { path, module, digest } = data as Record<string, unknown>;
    if (typeof path !== 'string' || path.length === 0 || !isRealWasmModule(module) || !isWasmSha256(digest)) {
        return null;
    }
    return { type: PRECOMPILED_WASM_MODULE_MESSAGE_TYPE, path, module, digest };
}
