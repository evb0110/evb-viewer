/// <reference lib="webworker" />

import '@app/platform/legacyBrowserBuiltins';
import {
    BROWSER_OCR_ENGINE_WASM_PATH,
    BROWSER_SCAN_CLEANUP_THREADS_WASM_PATH,
    BROWSER_SCAN_CLEANUP_WASM_PATH,
    PDF_IMAGE_COMBINE_HOST_WASM_PATH,
} from '@app/platform/browser/browserToolWasmPaths';
import { PRECOMPILED_WASM_MODULE_MESSAGE_TYPE, type IPrecompiledWasmModuleMessage } from '@contracts/precompiledWasmModule';

declare const self: DedicatedWorkerGlobalScope;

const MAX_BYTES = 4 * 1024 * 1024;
const allowlist = [
    BROWSER_OCR_ENGINE_WASM_PATH,
    BROWSER_SCAN_CLEANUP_THREADS_WASM_PATH,
    BROWSER_SCAN_CLEANUP_WASM_PATH,
    PDF_IMAGE_COMBINE_HOST_WASM_PATH,
].map((path) => new URL(path, self.location.href).href);

async function compile(path: unknown): Promise<IPrecompiledWasmModuleMessage | null> {
    if (typeof path !== 'string' || !allowlist.includes(path)) {
        return null;
    }
    const response = await fetch(path, { priority: 'low', redirect: 'error', mode: 'same-origin' });
    if (!response.ok || !response.body || Number(response.headers.get('content-length')) > MAX_BYTES) {
        void response.body?.cancel();
        return null;
    }
    const reader = response.body.getReader();
    const bytes = new Uint8Array(MAX_BYTES);
    let length = 0;
    for (let chunk = await reader.read(); !chunk.done; chunk = await reader.read()) {
        if (length + chunk.value.byteLength > MAX_BYTES) {
            void reader.cancel();
            return null;
        }
        bytes.set(chunk.value, length);
        length += chunk.value.byteLength;
    }
    const binary = bytes.subarray(0, length);
    const hash = new Uint8Array(await crypto.subtle.digest('SHA-256', binary));
    const digest = Array.from(hash, (byte) => byte.toString(16).padStart(2, '0')).join('');
    const module = await WebAssembly.compile(binary);
    return { type: PRECOMPILED_WASM_MODULE_MESSAGE_TYPE, path, module, digest };
}

self.addEventListener(
    'message',
    async (event: MessageEvent<unknown>) => {
        try {
            self.postMessage(await compile(event.data));
        } catch {
            self.postMessage(null);
        }
    },
    { once: true },
);
