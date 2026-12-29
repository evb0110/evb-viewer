import { createHash } from 'node:crypto';
import { browserWasmPath } from '@app/platform/browser/browserWasmAssets';
import { readFile } from 'node:fs/promises';
import { resolve } from 'node:path';
import { afterEach, describe, expect, it, vi } from 'vitest';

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
            const data = message.type === 'getOutline' ? [] : null;
            this.listeners.get('message')?.({ data: { id: message.id, ok: true, data } } as MessageEvent);
        }
    }
    terminate() {}
    report(message: unknown) {
        this.listeners.get('message')?.({ data: message } as MessageEvent);
    }
}

describe('DjVu compiled module handoff', () => {
    afterEach(() => {
        vi.unstubAllGlobals();
        RecordingWorker.instances = [];
        RecordingWorker.rejectPreload = false;
    });

    it('releases a parked browser decoder under pressure and resumes from its original snapshot', async () => {
        vi.resetModules();
        vi.stubGlobal('Worker', RecordingWorker);
        const { BrowserHeavyWorkerAdmission } = await import('@app/platform/browser-api/browserWorkerAdmission');
        const { createBrowserDjvuWorker } = await import('@app/platform/browser-api/browserDjvuWorkerClient');
        const admission = new BrowserHeavyWorkerAdmission(() => 2);
        const source = Uint8Array.of(11, 23, 42);
        const reopen = () => ({ initBytes: source.slice().buffer, hasComponents: false });
        const client = createBrowserDjvuWorker(undefined, { admission, reopen });
        try {
            await client.open(reopen().initBytes, false);
            const first = RecordingWorker.instances[0]!;
            const terminate = vi.spyOn(first, 'terminate');
            const pressureLane = await admission.acquireLane({
                category: 'djvu',
                estimateBytes: 480 * 1024 ** 2,
                priority: 'interactive',
            });
            expect(terminate).toHaveBeenCalledOnce();
            expect(admission.snapshot().parkedResidentBytes).toBe(0);
            pressureLane.release();
            await expect(client.getOutline()).resolves.toEqual([]);
            const second = RecordingWorker.instances[1]!;
            expect(second.messages.filter((message) => typeof message.id === 'number')).toMatchObject([
                { type: 'open', initBytes: source.buffer, hasComponents: false },
                { type: 'getOutline' },
            ]);
        } finally {
            client.terminate();
        }
        expect(admission.snapshot().parkedResidentBytes).toBe(0);
    });

    it('opens a real DjVu through the browser worker with its preloaded module and no engine fetch', async () => {
        vi.resetModules();
        const [wasm, document, hugeDocument] = await Promise.all([
            readFile(resolve('public/wasm/evb-djvu.wasm')),
            readFile(resolve('tests/fixtures/djvu/sources/photo-art.djvu')),
            readFile(resolve('tests/fixtures/djvu/sources/huge-page.djvu')),
        ]);
        const module = await WebAssembly.compile(wasm);
        const workerLocation = { href: 'https://djvu-preload.test/browserDjvuEngine.worker.js' };
        const worker = new EventTarget();
        let reply = Promise.withResolvers<unknown>();
        Object.assign(worker, {
            location: workerLocation,
            postMessage: (message: unknown) => reply.resolve(message),
        });
        const fetch = vi.fn().mockRejectedValue(new Error('The preloaded DjVu worker must not download WASM'));
        vi.stubGlobal('fetch', fetch);
        vi.stubGlobal('self', worker);
        await import('@app/platform/browser-api/browserDjvuEngine.worker');

        worker.dispatchEvent(
            new MessageEvent('message', {
                data: {
                    type: 'evb:precompiled-wasm-module',
                    path: new URL(browserWasmPath('evb-djvu.wasm'), workerLocation.href).href,
                    module,
                    digest: createHash('sha256').update(wasm).digest('hex'),
                },
            }),
        );
        const request = (id: number, payload: Record<string, unknown>) => {
            reply = Promise.withResolvers<unknown>();
            worker.dispatchEvent(new MessageEvent('message', { data: { id, ...payload } }));
            return reply.promise;
        };
        const first = await request(1, { type: 'open', initBytes: Uint8Array.from(document).buffer, hasComponents: false });
        expect(first).toEqual({
            id: 1,
            ok: true,
            data: null,
            memory: expect.objectContaining({ scope: 'djvu', generation: 1, retainedLinearBytes: expect.any(Number) }),
        });
        const small = first as { memory: { retainedLinearBytes: number } };
        expect(small.memory.retainedLinearBytes).toBeGreaterThan(0);
        await expect(request(2, { type: 'clearCache' })).resolves.toMatchObject({
            id: 2,
            ok: true,
            memory: { scope: 'djvu', generation: 1, retainedLinearBytes: small.memory.retainedLinearBytes },
        });

        await expect(
            request(3, { type: 'open', initBytes: Uint8Array.from(hugeDocument).buffer, hasComponents: false }),
        ).resolves.toMatchObject({
            id: 3,
            ok: true,
            memory: { scope: 'djvu', generation: 1 },
        });
        const render = await request(4, { type: 'renderPage', pageNumber: 1, options: { pixelFormat: 'rgb' } });
        expect(render, JSON.stringify((render as { error?: string }).error)).toMatchObject({
            id: 4,
            ok: true,
            memory: { scope: 'djvu', generation: 1, retainedLinearBytes: 0 },
        });
        expect((render as { memory: { peakLinearBytes: number } }).memory.peakLinearBytes).toBeGreaterThan(256 * 1024 ** 2);
        await expect(request(5, { type: 'getDocInfo' })).resolves.toMatchObject({
            id: 5,
            ok: true,
            memory: { scope: 'djvu', generation: 2 },
        });
        expect(fetch).not.toHaveBeenCalled();
    });
});

describe('desktop DjVu browser-decoder lease lifecycle', () => {
    afterEach(() => {
        vi.unstubAllGlobals();
        RecordingWorker.instances = [];
        RecordingWorker.rejectPreload = false;
    });

    it('delays worker creation until desktop lease grant, parks retained decoder, and reclaims cleanly', async () => {
        vi.stubGlobal('Worker', RecordingWorker);
        const { BrowserHeavyWorkerAdmission } = await import('@app/platform/browser-api/browserWorkerAdmission');
        const { RendererHeavyWorkClient } = await import('@app/platform/browser-api/rendererHeavyWork');
        const { createBrowserDjvuWorker } = await import('@app/platform/browser-api/browserDjvuWorkerClient');

        let generation = 0;
        let pendingGrant: ((result: { cycleId: string; leaseId: string; generation: number }) => void) | null = null;
        let reclaimCallback: ((event: { cycleId: string; leaseId: string; generation: number }) => void) | null = null;
        const acquireCalls: Array<{ cycleId: string; workload: string }> = [];
        const releaseCalls: Array<{ cycleId: string; leaseId?: string | undefined; retainDjvuDecoder: boolean }> = [];

        const desktopLease = new RendererHeavyWorkClient(() => ({
            acquireRendererHeavyWork: vi.fn((request) => {
                acquireCalls.push({ cycleId: request.cycleId, workload: request.workload });
                return new Promise<{ cycleId: string; leaseId: string; generation: number }>((resolve) => {
                    pendingGrant = resolve;
                });
            }),
            releaseRendererHeavyWork: vi.fn(async (request) => {
                releaseCalls.push({ ...request });
                return true;
            }),
            onRendererHeavyWorkReclaim: vi.fn((callback) => {
                reclaimCallback = callback;
                return () => {
                    reclaimCallback = null;
                };
            }),
        }));
        const admission = new BrowserHeavyWorkerAdmission(() => 4, { desktopLease });
        const onReclaimed = vi.fn();

        let djvu: ReturnType<typeof createBrowserDjvuWorker> | null = null;
        try {
            djvu = createBrowserDjvuWorker(undefined, { admission, desktopLease, onReclaimed });
            // Worker must not be created while not yet admitted.
            expect(RecordingWorker.instances).toHaveLength(0);

            const openPromise = djvu.open(new ArrayBuffer(16), false);
            await Promise.resolve();
            expect(acquireCalls).toHaveLength(1);
            expect(acquireCalls[0]!.workload).toBe('djvu-decode');
            expect(RecordingWorker.instances).toHaveLength(0);

            // Grant lease -> worker starts, runs open, and parks with retainDjvuDecoder: true.
            generation += 1;
            const firstLease = { cycleId: acquireCalls[0]!.cycleId, leaseId: `lease-${generation}`, generation };
            pendingGrant!(firstLease);
            pendingGrant = null;
            await openPromise;
            await Promise.resolve();

            expect(RecordingWorker.instances).toHaveLength(1);
            expect(releaseCalls).toEqual([{ cycleId: firstLease.cycleId, leaseId: firstLease.leaseId, retainDjvuDecoder: true }]);

            // Memory pressure reclaim terminates the idle worker, fires onReclaimed, and sends retainDjvuDecoder: false.
            const terminateSpy = vi.spyOn(RecordingWorker.instances[0]!, 'terminate');
            reclaimCallback!(firstLease);
            await Promise.resolve();

            expect(terminateSpy).toHaveBeenCalledOnce();
            expect(onReclaimed).toHaveBeenCalledOnce();
            expect(releaseCalls).toEqual([
                { cycleId: firstLease.cycleId, leaseId: firstLease.leaseId, retainDjvuDecoder: true },
                { cycleId: firstLease.cycleId, leaseId: firstLease.leaseId, retainDjvuDecoder: false },
            ]);
        } finally {
            djvu?.terminate();
            desktopLease.reset();
        }
    });

    it('uses worker-side renderPagePreview for interactive previews (webp) and PNG exports (png)', async () => {
        vi.resetModules();
        const { setDjvuWorkerPageSizes } = await import('@app/platform/browser-api/browserDjvuSource');
        const { renderDjvuPagePreviewBlob, renderDjvuPagePreviewPng } = await import('@app/platform/browser-api/browserDjvuRasterizer');
        const renderPage = vi.fn();
        const renderPagePreview = vi.fn(
            async (
                _pageNumber: number,
                targetWidth: number,
                targetHeight: number,
                mimeType: 'image/webp' | 'image/png',
                _quality?: number,
            ) => ({
                bytes: new Uint8Array([1, 2, 3, 4]),
                mimeType,
                width: targetWidth,
                height: targetHeight,
            }),
        );
        const worker = {
            open: vi.fn(),
            getComponentDirectory: vi.fn(),
            getDocInfo: vi.fn(),
            getPageInfo: vi.fn(),
            renderPage,
            renderPageJpeg: vi.fn(),
            renderPagePreview,
            getOutline: vi.fn(),
            getPageNumberByUrl: vi.fn(),
            getPageText: vi.fn(),
            pageHasText: vi.fn(),
            getMetadata: vi.fn(),
            clearCache: vi.fn(),
            terminate: vi.fn(),
        };
        setDjvuWorkerPageSizes(worker, [{ width: 4406, height: 3146, dpi: 400 }]);

        const webpPreview = await renderDjvuPagePreviewBlob(worker, 1, 1080);
        expect(webpPreview.blob.type).toBe('image/webp');
        expect(webpPreview.width).toBe(1080);
        expect(renderPage).not.toHaveBeenCalled();
        expect(renderPagePreview).toHaveBeenCalledWith(1, 1080, 771, 'image/webp', 0.92);

        const pngPreview = await renderDjvuPagePreviewPng(worker, 1, 1080);
        expect(Array.from(pngPreview.bytes)).toEqual([1, 2, 3, 4]);
        expect(renderPagePreview).toHaveBeenCalledWith(1, 1080, 771, 'image/png', undefined);
    });
});
