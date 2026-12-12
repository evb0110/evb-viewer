// @vitest-environment happy-dom
import { createHash } from 'node:crypto';
import { browserWasmPath } from '@app/platform/browser/browserWasmAssets';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { PRECOMPILED_WASM_MODULE_MESSAGE_TYPE } from '@contracts/precompiledWasmModule';

const wasm = Uint8Array.of(0, 97, 115, 109, 1, 0, 0, 0);
const digest = createHash('sha256').update(wasm).digest('hex');
const instances: Compiler[] = [];

class Compiler extends EventTarget {
    postMessage = vi.fn<(path: string) => void>();
    terminate = vi.fn();

    constructor() {
        super();
        instances.push(this);
    }

    reply(path: string, module: WebAssembly.Module, deliveredDigest: string | null = digest) {
        this.dispatchEvent(
            new MessageEvent('message', {
                data: { type: PRECOMPILED_WASM_MODULE_MESSAGE_TYPE, path, module, digest: deliveredDigest },
            }),
        );
    }

    get path() {
        return this.postMessage.mock.calls[0]![0];
    }
}

const paintAndIdle = () => vi.advanceTimersByTimeAsync(50);

describe('panel compile prewarm', () => {
    beforeEach(() => {
        vi.resetModules();
        vi.useFakeTimers();
        instances.length = 0;
        vi.stubGlobal('Worker', Compiler);
        vi.stubGlobal('crossOriginIsolated', false);
        vi.spyOn(window, 'requestAnimationFrame').mockImplementation((callback) =>
            window.setTimeout(() => callback(performance.now()), 16),
        );
        vi.spyOn(window, 'cancelAnimationFrame').mockImplementation((id) => window.clearTimeout(id));
        vi.stubGlobal('requestIdleCallback', undefined);
        vi.spyOn(document, 'hidden', 'get').mockReturnValue(false);
    });

    afterEach(() => {
        window.dispatchEvent(new Event('pagehide'));
        vi.useRealTimers();
        vi.restoreAllMocks();
        vi.unstubAllGlobals();
    });

    it('skips hidden panels, the desktop composition boundary and saturated admission', async () => {
        const { browserHeavyWorkerAdmission: admission } = await import('@app/platform/browser-api/browserWorkerAdmission');
        const { warmBrowserToolPanelEngines: warm } = await import('@app/platform/browser-api/warmBrowserToolPanelEngines');
        const { requestBrowserToolPanelPrewarm } = await import('@app/utils/platform');
        vi.stubGlobal('electronAPI', {});
        requestBrowserToolPanelPrewarm('ocr', new AbortController().signal);
        await paintAndIdle();
        expect(instances).toHaveLength(0);
        vi.stubGlobal('electronAPI', undefined);

        vi.spyOn(document, 'hidden', 'get').mockReturnValue(true);
        const signal = new AbortController().signal;
        warm('ocr', signal);
        await paintAndIdle();
        expect(instances).toHaveLength(0);
        vi.spyOn(document, 'hidden', 'get').mockReturnValue(false);

        const releases = Array.from({ length: admission.snapshot().limit - 1 }, () => admission.tryAcquire('ocr', 'batch')!);
        warm('ocr', signal);
        await paintAndIdle();
        expect(instances).toHaveLength(0);
        releases.forEach((release) => release());
        expect(admission.snapshot().queuedBatch).toBe(0);

        // Even when spare admission capacity remains (8-core desktop limit), skip starting a
        // speculative compiler if foreground work for the same engine is already active.
        vi.stubGlobal('navigator', {
            userAgent: 'Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7)',
            hardwareConcurrency: 8,
            deviceMemory: 8,
        });
        const releaseActiveOcr = admission.tryAcquire('ocr', 'interactive')!;
        expect(admission.snapshot().limit).toBeGreaterThan(2);
        warm('ocr', signal);
        await paintAndIdle();
        expect(instances).toHaveLength(0);
        releaseActiveOcr();
    });

    it.each([false, true])('selects one exact Scan Cleanup URL (isolated=%s) when duplicate opens race', async (isolated) => {
        vi.stubGlobal('crossOriginIsolated', isolated);
        vi.stubGlobal('navigator', { userAgent: 'Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7)', hardwareConcurrency: 8 });
        const { warmBrowserToolPanelEngines: warm } = await import('@app/platform/browser-api/warmBrowserToolPanelEngines');
        const signal = new AbortController().signal;
        warm('scan-cleanup', signal);
        warm('scan-cleanup', signal);
        expect(instances).toHaveLength(0);
        await paintAndIdle();
        expect(instances).toHaveLength(1);
        expect(instances[0]!.path).toBe(
            new URL(browserWasmPath(isolated ? 'evb-scan-cleanup-threads.wasm' : 'evb-scan-cleanup.wasm'), location.href).href,
        );
    });

    it.each(['close', 'hide', 'deadline', 'foreground'] as const)(
        'terminates before releasing on %s and fences late replies',
        async (reason) => {
            const { browserHeavyWorkerAdmission: admission } = await import('@app/platform/browser-api/browserWorkerAdmission');
            const { PANEL_PREWARM_WORKER_LIFETIME_MS, warmBrowserToolPanelEngines: warm } =
                await import('@app/platform/browser-api/warmBrowserToolPanelEngines');
            const { hasPrecompiledWasmModule } = await import('@app/platform/browser/loadWasmWithDeadline');
            const module = await WebAssembly.compile(wasm);
            const controller = new AbortController();
            warm('ocr', controller.signal);
            await paintAndIdle();
            const worker = instances[0]!;
            worker.terminate.mockImplementation(() => {
                expect(admission.snapshot().activeResidentBytes).toBe(64 * 1024 * 1024);
            });
            if (reason === 'close') {
                controller.abort();
            } else if (reason === 'hide') {
                vi.spyOn(document, 'hidden', 'get').mockReturnValue(true);
                document.dispatchEvent(new Event('visibilitychange'));
            } else if (reason === 'deadline') {
                await vi.advanceTimersByTimeAsync(PANEL_PREWARM_WORKER_LIFETIME_MS);
            } else {
                admission.tryAcquire('search')!();
            }
            expect(worker.terminate).toHaveBeenCalledTimes(1);
            expect(admission.snapshot()).toMatchObject({ active: 0, activeResidentBytes: 0, parkedResidentBytes: 0 });
            worker.reply(worker.path, module);
            controller.abort();
            expect(worker.terminate).toHaveBeenCalledTimes(1);
            expect(hasPrecompiledWasmModule(worker.path)).toBe(false);
            expect(admission.snapshot()).toMatchObject({ active: 0, activeResidentBytes: 0, parkedResidentBytes: 0 });
            vi.spyOn(document, 'hidden', 'get').mockReturnValue(false);
            warm('ocr', new AbortController().signal);
            await paintAndIdle();
            expect(instances).toHaveLength(1);
        },
    );

    it.each(['claim', 'expiry', 'close', 'bad-digest', 'wrong-revision'] as const)(
        'releases a speculative module on %s',
        async (reason) => {
            const { browserHeavyWorkerAdmission: admission } = await import('@app/platform/browser-api/browserWorkerAdmission');
            const { warmBrowserToolPanelEngines: warm } = await import('@app/platform/browser-api/warmBrowserToolPanelEngines');
            const { postPrecompiledWasmModules } = await import('@app/platform/browser/loadWasmWithDeadline');
            const module = await WebAssembly.compile(wasm);
            const controller = new AbortController();
            warm('ocr', controller.signal);
            await paintAndIdle();
            const worker = instances[0]!;
            const path =
                reason === 'wrong-revision'
                    ? worker.path.replace(/by-content\/[a-f0-9]{64}/u, `by-content/${'0'.repeat(64)}`)
                    : worker.path;
            worker.reply(path, module, reason === 'bad-digest' ? null : digest);
            const foreground = new Compiler();
            if (reason === 'claim') {
                expect(admission.snapshot().parkedResidentBytes).toBe(64 * 1024 * 1024);
            } else if (reason === 'expiry') {
                await vi.advanceTimersByTimeAsync(10_000);
            } else if (reason === 'close') {
                controller.abort();
            }
            postPrecompiledWasmModules(foreground as unknown as Worker, [worker.path]);
            postPrecompiledWasmModules(foreground as unknown as Worker, [worker.path]);
            expect(foreground.postMessage).toHaveBeenCalledTimes(reason === 'claim' ? 1 : 0);
            expect(worker.terminate).toHaveBeenCalledTimes(1);
            expect(admission.snapshot()).toMatchObject({ active: 0, activeResidentBytes: 0, parkedResidentBytes: 0, parkedLanes: 0 });
        },
    );

    it('runs exactly one allowed fetch and compile and cancels oversized streaming bodies', async () => {
        const compile = vi.spyOn(WebAssembly, 'compile');
        const instantiate = vi.spyOn(WebAssembly, 'instantiate');
        const memory = vi.spyOn(WebAssembly, 'Memory');
        const origin = 'https://viewer.test';
        const path = `${origin}${browserWasmPath('evb-tesseract.wasm')}`;
        const postMessage = vi.fn();
        const addEventListener = vi.fn<(type: string, callback: (event: MessageEvent<unknown>) => Promise<void>) => void>();
        vi.stubGlobal('self', { location: { href: `${origin}/assets/compiler.js` }, addEventListener, postMessage });
        const fetch = vi.fn(async () => new Response(wasm, { headers: { 'content-type': 'application/octet-stream' } }));
        vi.stubGlobal('fetch', fetch);
        await import('@app/platform/browser-api/browserToolPanelCompile.worker');
        const reply = addEventListener.mock.calls[0]![1];
        for (const rejected of [
            path.replace('viewer.test', 'other.test'),
            path.replace(/by-content\/[a-f0-9]{64}/u, `by-content/${'0'.repeat(64)}`),
            path.replace('.wasm', '.mjs'),
        ]) {
            await reply(new MessageEvent('message', { data: rejected }));
        }
        expect(fetch).not.toHaveBeenCalled();
        await reply(new MessageEvent('message', { data: path }));
        expect(fetch).toHaveBeenCalledExactlyOnceWith(path, { priority: 'low', redirect: 'error', mode: 'same-origin' });
        expect(postMessage).toHaveBeenLastCalledWith({
            type: PRECOMPILED_WASM_MODULE_MESSAGE_TYPE,
            path,
            module: expect.any(WebAssembly.Module),
            digest,
        });
        const cancel = vi.fn();
        fetch.mockResolvedValueOnce(
            new Response(
                new ReadableStream({
                    start(controller) {
                        controller.enqueue(new Uint8Array(4 * 1024 * 1024));
                        controller.enqueue(Uint8Array.of(1));
                    },
                    cancel,
                }),
            ),
        );
        await reply(new MessageEvent('message', { data: path }));
        expect(cancel).toHaveBeenCalledTimes(1);
        expect(postMessage).toHaveBeenLastCalledWith(null);
        expect(fetch).toHaveBeenCalledTimes(2);
        expect(compile).toHaveBeenCalledTimes(1);
        expect(instantiate).not.toHaveBeenCalled();
        expect(memory).not.toHaveBeenCalled();
    });
});
