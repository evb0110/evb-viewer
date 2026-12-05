import {readFile} from 'node:fs/promises';
import {resolve} from 'node:path';
import {pathToFileURL} from 'node:url';
import {afterEach, describe, expect, it, vi} from 'vitest';
import {DJVU_ENGINE_WASM_PATH} from '@contracts/djvuEngine';
import {BROWSER_RASTER_IO_WASM_PATH} from '@app/platform/browser-api/browserRasterIoWasm';
import {compileWasmWithDeadline, registerPrecompiledWasmModule, resolveWasmUrl} from '@app/platform/browser/loadWasmWithDeadline';
import {createBrowserDjvuWorker} from '@app/platform/browser-api/browserDjvuWorkerClient';

class RecordingWorker {
    static instances: RecordingWorker[] = [];
    static rejectPreload = false;
    messages: Array<Record<string, unknown>> = [];
    listeners = new Map<string, (event: MessageEvent) => void>();
    constructor() {
        RecordingWorker.instances.push(this);
    }
    addEventListener(type: string, listener: (event: MessageEvent) => void) {
        this.listeners.set(type, listener);
    }
    postMessage(message: Record<string, unknown>) {
        if (RecordingWorker.rejectPreload && message.type === 'evb:precompiled-wasm-module') {
            throw new DOMException('clone', 'DataCloneError');
        }
        this.messages.push(message);
        if (typeof message.id === 'number') {
            this.listeners.get('message')?.({data: {id: message.id, ok: true, data: null}} as MessageEvent);
        }
    }
    terminate() {}
    report(message: unknown) {
        this.listeners.get('message')?.({data: message} as MessageEvent);
    }
}

describe('DjVu compiled module handoff', () => {
    afterEach(() => {
        vi.unstubAllGlobals();
        RecordingWorker.instances = [];
        RecordingWorker.rejectPreload = false;
    });

    it('preloads the revisioned engine before open and retains the PNG preload, including clone failure fallback', async () => {
        vi.stubGlobal('Worker', RecordingWorker);
        const module = await WebAssembly.compile(new Uint8Array([0, 97, 115, 109, 1, 0, 0, 0]));
        createBrowserDjvuWorker();
        RecordingWorker.instances[0]!.report({type: 'evb:precompiled-wasm-module', path: resolveWasmUrl(DJVU_ENGINE_WASM_PATH), module});
        const fetch = vi.fn();
        vi.stubGlobal('fetch', fetch);
        expect(await compileWasmWithDeadline(resolveWasmUrl(DJVU_ENGINE_WASM_PATH))).toBe(module);
        expect(fetch).not.toHaveBeenCalled();
        registerPrecompiledWasmModule(BROWSER_RASTER_IO_WASM_PATH, module);
        const client = createBrowserDjvuWorker();
        const worker = RecordingWorker.instances[1]!;
        await client.open(new ArrayBuffer(0), false);
        expect(worker.messages[0]).toMatchObject({
            type: 'evb:precompiled-wasm-module',
            path: resolveWasmUrl(DJVU_ENGINE_WASM_PATH),
            module,
        });
        expect(worker.messages[1]).toMatchObject({type: 'open'});
        await client.renderPagePng(1);
        expect(worker.messages[2]).toMatchObject({
            type: 'evb:precompiled-wasm-module',
            path: resolveWasmUrl(BROWSER_RASTER_IO_WASM_PATH),
            module,
        });
        RecordingWorker.rejectPreload = true;
        const fallback = createBrowserDjvuWorker();
        await fallback.open(new ArrayBuffer(0), false);
        expect(RecordingWorker.instances[2]!.messages[0]).toMatchObject({type: 'open'});
    });

    it('opens a real DjVu through the browser worker with its preloaded module and no engine fetch', async () => {
        vi.resetModules();
        const [wasm, document] = await Promise.all([
            readFile(resolve('public/wasm/evb-djvulibre.wasm')),
            readFile(resolve('tests/fixtures/djvu/sources/photo-art.djvu')),
        ]);
        const module = await WebAssembly.compile(wasm);
        const workerLocation = {href: 'https://djvu-preload.test/browserDjvuEngine.worker.js'};
        const worker = new EventTarget();
        const opened = Promise.withResolvers<unknown>();
        Object.assign(worker, {
            location: workerLocation,
            postMessage: opened.resolve,
        });
        // The browser normally serves this ES module at the worker origin.
        // Resolve just that import to the staged glue for this Node harness.
        const glueUrl = pathToFileURL(resolve('public/wasm/evb-djvulibre.mjs'));
        const NativeURL = URL;
        vi.stubGlobal(
            'URL',
            class extends NativeURL {
                constructor(input: string | URL, base?: string | URL) {
                    super(input === '/wasm/evb-djvulibre.mjs' && base === workerLocation.href ? glueUrl.href : input, base);
                }
            },
        );
        const fetch = vi.fn().mockRejectedValue(new Error('The preloaded DjVu worker must not download WASM'));
        vi.stubGlobal('fetch', fetch);
        vi.stubGlobal('self', worker);
        await import('@app/platform/browser-api/browserDjvuEngine.worker');

        worker.dispatchEvent(
            new MessageEvent('message', {
                data: {
                    type: 'evb:precompiled-wasm-module',
                    path: new URL(DJVU_ENGINE_WASM_PATH, workerLocation.href).href,
                    module,
                },
            }),
        );
        worker.dispatchEvent(
            new MessageEvent('message', {
                data: {
                    id: 1,
                    type: 'open',
                    initBytes: Uint8Array.from(document).buffer,
                    hasComponents: false,
                },
            }),
        );
        await expect(opened.promise).resolves.toEqual({id: 1, ok: true, data: null});
        expect(fetch).not.toHaveBeenCalled();
    });
});
