import {createHash} from 'node:crypto';
import {browserWasmPath} from '@app/platform/browser/browserWasmAssets';
import {readFile} from 'node:fs/promises';
import {resolve} from 'node:path';
import {pathToFileURL} from 'node:url';
import {afterEach, describe, expect, it, vi} from 'vitest';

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

    it('opens a real DjVu through the browser worker with its preloaded module and no engine fetch', async () => {
        vi.resetModules();
        const [wasm, document, hugeDocument] = await Promise.all([
            readFile(resolve('public/wasm/evb-djvulibre.wasm')),
            readFile(resolve('tests/fixtures/djvu/sources/photo-art.djvu')),
            readFile(resolve('tests/fixtures/djvu/sources/huge-page.djvu')),
        ]);
        const module = await WebAssembly.compile(wasm);
        const workerLocation = {href: 'https://djvu-preload.test/browserDjvuEngine.worker.js'};
        const worker = new EventTarget();
        let reply = Promise.withResolvers<unknown>();
        Object.assign(worker, {
            location: workerLocation,
            postMessage: (message: unknown) => reply.resolve(message),
        });
        // The browser normally serves this ES module at the worker origin.
        // Resolve just that import to the staged glue for this Node harness.
        const glueUrl = pathToFileURL(resolve('public/wasm/evb-djvulibre.mjs'));
        const NativeURL = URL;
        vi.stubGlobal(
            'URL',
            class extends NativeURL {
                constructor(input: string | URL, base?: string | URL) {
                    super(input === browserWasmPath('evb-djvulibre.mjs') && base === workerLocation.href ? glueUrl.href : input, base);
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
                    path: new URL(browserWasmPath('evb-djvulibre.wasm'), workerLocation.href).href,
                    module,
                    digest: createHash('sha256').update(wasm).digest('hex'),
                },
            }),
        );
        const request = (id: number, payload: Record<string, unknown>) => {
            reply = Promise.withResolvers<unknown>();
            worker.dispatchEvent(new MessageEvent('message', {data: {id, ...payload}}));
            return reply.promise;
        };
        const first = await request(1, {type: 'open', initBytes: Uint8Array.from(document).buffer, hasComponents: false});
        expect(first).toEqual({
            id: 1,
            ok: true,
            data: null,
            memory: expect.objectContaining({scope: 'djvu', generation: 1, retainedLinearBytes: expect.any(Number)}),
        });
        const small = first as {memory: {retainedLinearBytes: number}};
        expect(small.memory.retainedLinearBytes).toBeGreaterThan(0);
        await expect(request(2, {type: 'clearCache'})).resolves.toMatchObject({
            id: 2,
            ok: true,
            memory: {scope: 'djvu', generation: 1, retainedLinearBytes: small.memory.retainedLinearBytes},
        });

        await expect(
            request(3, {type: 'open', initBytes: Uint8Array.from(hugeDocument).buffer, hasComponents: false}),
        ).resolves.toMatchObject({
            id: 3,
            ok: true,
            memory: {scope: 'djvu', generation: 1},
        });
        const render = await request(4, {type: 'renderPage', pageNumber: 1, options: {pixelFormat: 'rgb'}});
        expect(render, JSON.stringify((render as {error?: string}).error)).toMatchObject({
            id: 4,
            ok: true,
            memory: {scope: 'djvu', generation: 1, retainedLinearBytes: 0},
        });
        expect((render as {memory: {peakLinearBytes: number}}).memory.peakLinearBytes).toBeGreaterThan(256 * 1024 ** 2);
        await expect(request(5, {type: 'getDocInfo'})).resolves.toMatchObject({
            id: 5,
            ok: true,
            memory: {scope: 'djvu', generation: 2},
        });
        expect(fetch).not.toHaveBeenCalled();
    });
});
