import {readFile} from 'node:fs/promises';
import {resolve} from 'node:path';
import {pathToFileURL} from 'node:url';
import {afterEach, describe, expect, it, vi} from 'vitest';
import {DJVU_ENGINE_WASM_PATH} from '@contracts/djvuEngine';

describe('DjVu compiled module handoff', () => {
    afterEach(() => {
        vi.unstubAllGlobals();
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
