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

    it('enrolls desktop browser-decoder preview source while leaving native renderPagePreview untouched', async () => {
        vi.resetModules();
        vi.stubGlobal('Worker', RecordingWorker);
        const { requireDocumentRef } = await import('@contracts/documentRef');
        const { createElectronPlatformApiFixture } = await import('@tests/helpers/createElectronPlatformApiFixture');
        const { rendererHeavyWorkClient } = await import('@app/platform/browser-api/rendererHeavyWork');

        const { DESKTOP_DJVUJS_PREVIEW_MAX_PAGES } = await import('@contracts/djvuResourceLimits');
        const fixtureBytes = await readFile(resolve('tests/fixtures/djvu/sources/photo-art.djvu'));
        let generation = 0;
        const acquireCalls: Array<{ cycleId: string; workload: string }> = [];
        const releaseCalls: Array<{ cycleId: string; leaseId?: string | undefined; retainDjvuDecoder: boolean }> = [];
        let reclaimCallback: ((event: { cycleId: string; leaseId: string; generation: number }) => void) | null = null;
        let currentPageCount = DESKTOP_DJVUJS_PREVIEW_MAX_PAGES + 1;
        let statCalls = 0;

        const electronApi = createElectronPlatformApiFixture({
            documentFiles: {
                statFile: vi.fn(async () => {
                    statCalls += 1;
                    return { size: fixtureBytes.byteLength };
                }),
                readFileRange: vi.fn(async (_path, offset, length) => Uint8Array.from(fixtureBytes.subarray(offset, offset + length))),
            },
            djvu: {
                getInfo: vi.fn(async () => ({
                    pageCount: currentPageCount,
                    sourceDpi: 300,
                    hasBookmarks: false,
                    hasText: false,
                    metadata: {},
                })),
            },
            system: {
                acquireRendererHeavyWork: vi.fn(async (request) => {
                    acquireCalls.push({ cycleId: request.cycleId, workload: request.workload });
                    generation += 1;
                    return { cycleId: request.cycleId, leaseId: `lease-${generation}`, generation };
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
            },
        });
        vi.stubGlobal('window', { electronAPI: electronApi });

        try {
            const { createDjvuPagePreviewSourceFromPath } = await import('@app/platform/browser-api/createDjvuWorkerFromPath');

            // 1. Native desktop DjVu preview path (>500 pages) never acquires renderer heavy work lease.
            const nativeSource = await createDjvuPagePreviewSourceFromPath(requireDocumentRef('/tmp/large-native.djvu'));
            expect(acquireCalls).toHaveLength(0);
            expect(RecordingWorker.instances).toHaveLength(0);
            nativeSource.terminate();

            // 2. Small bundled desktop DjVu uses the browser-decoder path under the window lease,
            // parks on idle, lazily reopens after reclaim, and releases parked charge on terminate.
            currentPageCount = 1;
            statCalls = 0;
            const browserSource = await createDjvuPagePreviewSourceFromPath(requireDocumentRef('/tmp/small-bundled.djvu'));
            expect(statCalls).toBeGreaterThanOrEqual(2);
            expect(acquireCalls).toHaveLength(1);
            expect(acquireCalls[0]!.workload).toBe('djvu-decode');
            expect(releaseCalls).toHaveLength(1);
            expect(releaseCalls[0]!.retainDjvuDecoder).toBe(true);
            expect(RecordingWorker.instances).toHaveLength(1);

            // Reclaim evicts the idle worker and acknowledges retainDjvuDecoder: false.
            reclaimCallback!({
                cycleId: releaseCalls[0]!.cycleId,
                leaseId: releaseCalls[0]!.leaseId!,
                generation: 1,
            });
            await Promise.resolve();
            expect(releaseCalls).toHaveLength(2);
            expect(releaseCalls[1]!.retainDjvuDecoder).toBe(false);

            // Next command lazily reopens a fresh worker under a new lease cycle and re-parks it.
            await expect(browserSource.getOutline!()).resolves.toEqual([]);
            expect(RecordingWorker.instances).toHaveLength(2);
            expect(acquireCalls).toHaveLength(2);
            expect(releaseCalls.at(-1)!.retainDjvuDecoder).toBe(true);

            // Terminating the preview source releases the parked DjVu decoder charge.
            browserSource.terminate();
            await Promise.resolve();
            expect(releaseCalls.at(-1)!.retainDjvuDecoder).toBe(false);
        } finally {
            rendererHeavyWorkClient.reset();
        }
    });

    it('reclaims oldest idle desktop DjVu lanes under local 512 MiB pressure instead of deadlocking and reopens lazily', async () => {
        vi.resetModules();
        vi.stubGlobal('Worker', RecordingWorker);
        const { requireDocumentRef } = await import('@contracts/documentRef');
        const { createElectronPlatformApiFixture } = await import('@tests/helpers/createElectronPlatformApiFixture');
        const { browserHeavyWorkerAdmission } = await import('@app/platform/browser-api/browserWorkerAdmission');
        const { rendererHeavyWorkClient } = await import('@app/platform/browser-api/rendererHeavyWork');

        const fixtureBytes = await readFile(resolve('tests/fixtures/djvu/sources/photo-art.djvu'));
        let generation = 0;
        const electronApi = createElectronPlatformApiFixture({
            documentFiles: {
                statFile: vi.fn(async () => ({ size: fixtureBytes.byteLength })),
                readFileRange: vi.fn(async (_path, offset, length) => Uint8Array.from(fixtureBytes.subarray(offset, offset + length))),
            },
            djvu: {
                getInfo: vi.fn(async () => ({
                    pageCount: 1,
                    sourceDpi: 300,
                    hasBookmarks: false,
                    hasText: false,
                    metadata: {},
                })),
            },
            system: {
                acquireRendererHeavyWork: vi.fn(async (request) => {
                    generation += 1;
                    return { cycleId: request.cycleId, leaseId: `lease-${generation}`, generation };
                }),
                releaseRendererHeavyWork: vi.fn(async () => true),
                onRendererHeavyWorkReclaim: vi.fn(() => () => undefined),
            },
        });
        vi.stubGlobal('window', { electronAPI: electronApi });

        const sources: Array<
            Awaited<
                ReturnType<(typeof import('@app/platform/browser-api/createDjvuWorkerFromPath'))['createDjvuPagePreviewSourceFromPath']>
            >
        > = [];
        try {
            const { createDjvuPagePreviewSourceFromPath } = await import('@app/platform/browser-api/createDjvuWorkerFromPath');

            // Open 7 desktop DjVu sources (~448+ MiB) so an 8th crosses the 512 MiB local envelope.
            for (let index = 1; index <= 7; index += 1) {
                sources.push(await createDjvuPagePreviewSourceFromPath(requireDocumentRef(`/tmp/doc-${index}.djvu`)));
            }
            expect(browserHeavyWorkerAdmission.snapshot().parkedLanes).toBe(7);
            const oldestTerminateSpy = vi.spyOn(RecordingWorker.instances[0]!, 'terminate');

            // Opening 8th and 9th DjVu sources must locally reclaim the oldest idle DjVu lane(s) instead of deadlocking.
            sources.push(await createDjvuPagePreviewSourceFromPath(requireDocumentRef('/tmp/doc-8.djvu')));
            sources.push(await createDjvuPagePreviewSourceFromPath(requireDocumentRef('/tmp/doc-9.djvu')));
            expect(oldestTerminateSpy).toHaveBeenCalledOnce();
            expect(browserHeavyWorkerAdmission.snapshot().parkedResidentBytes).toBeLessThanOrEqual(512 * 1024 * 1024);

            // Using the evicted 1st source lazily reopens its worker without error.
            const workerCountBeforeReopen = RecordingWorker.instances.length;
            await expect(sources[0]!.getOutline!()).resolves.toEqual([]);
            expect(RecordingWorker.instances.length).toBe(workerCountBeforeReopen + 1);
            expect(browserHeavyWorkerAdmission.snapshot().parkedResidentBytes).toBeLessThanOrEqual(512 * 1024 * 1024);
        } finally {
            for (const source of sources) {
                source.terminate();
            }
            rendererHeavyWorkClient.reset();
        }
    });

    it('rejects and invalidates a reopened desktop DjVu preview source when the file changes on disk, while reusing pageSizes when unchanged', async () => {
        vi.resetModules();
        vi.stubGlobal('Worker', RecordingWorker);
        const { requireDocumentRef } = await import('@contracts/documentRef');
        const { createElectronPlatformApiFixture } = await import('@tests/helpers/createElectronPlatformApiFixture');
        const { rendererHeavyWorkClient } = await import('@app/platform/browser-api/rendererHeavyWork');

        const originalBytes = await readFile(resolve('tests/fixtures/djvu/sources/photo-art.djvu'));
        let activeBytes = Uint8Array.from(originalBytes);
        let activeModifiedAt = 1_700_000_000_000;
        let generation = 0;
        let reclaimCallback: ((event: { cycleId: string; leaseId: string; generation: number }) => void) | null = null;
        const releaseCalls: Array<{ cycleId: string; leaseId?: string | undefined; retainDjvuDecoder: boolean }> = [];

        const electronApi = createElectronPlatformApiFixture({
            documentFiles: {
                statFile: vi.fn(async () => ({ size: activeBytes.byteLength, modifiedAt: activeModifiedAt as never })),
                readFileRange: vi.fn(async (_path, offset, length) => Uint8Array.from(activeBytes.subarray(offset, offset + length))),
            },
            djvu: {
                getInfo: vi.fn(async () => ({
                    pageCount: 1,
                    sourceDpi: 300,
                    hasBookmarks: false,
                    hasText: false,
                    metadata: {},
                })),
            },
            system: {
                acquireRendererHeavyWork: vi.fn(async (request) => {
                    generation += 1;
                    return { cycleId: request.cycleId, leaseId: `lease-${generation}`, generation };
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
            },
        });
        vi.stubGlobal('window', { electronAPI: electronApi });

        let previewSource: Awaited<
            ReturnType<(typeof import('@app/platform/browser-api/createDjvuWorkerFromPath'))['createDjvuPagePreviewSourceFromPath']>
        > | null = null;
        try {
            const { createDjvuPagePreviewSourceFromPath } = await import('@app/platform/browser-api/createDjvuWorkerFromPath');
            previewSource = await createDjvuPagePreviewSourceFromPath(requireDocumentRef('/tmp/revision-checked.djvu'));
            const initialSizesPromise = previewSource.getPageSizes();
            const initialSizes = await initialSizesPromise;
            expect(initialSizes.length).toBeGreaterThan(0);

            // Reclaim and reopen while file is unchanged: succeeds and reuses the original pageSizesPromise.
            reclaimCallback!({
                cycleId: releaseCalls.at(-1)!.cycleId,
                leaseId: releaseCalls.at(-1)!.leaseId!,
                generation: 1,
            });
            await Promise.resolve();
            await expect(previewSource.getOutline!()).resolves.toEqual([]);
            expect(previewSource.getPageSizes()).toBe(initialSizesPromise);

            // Reclaim again, then replace bytes on disk (same size & mtime, mutated payload).
            reclaimCallback!({
                cycleId: releaseCalls.at(-1)!.cycleId,
                leaseId: releaseCalls.at(-1)!.leaseId!,
                generation: 2,
            });
            await Promise.resolve();
            activeBytes = Uint8Array.from(originalBytes);
            activeBytes[activeBytes.length - 1] = (activeBytes[activeBytes.length - 1] ?? 0) ^ 0xff;
            activeModifiedAt = 1_700_000_000_000;

            await expect(previewSource.getOutline!()).rejects.toThrow('DjVu document changed on disk');
            // Subsequent geometry access is invalidated instead of serving stale cached dimensions.
            await expect(previewSource.getPageSizes()).rejects.toThrow('DjVu document changed on disk');
            await expect(previewSource.getPageSize(1)).rejects.toThrow('DjVu document changed on disk');
            expect(RecordingWorker.instances).toHaveLength(2);
        } finally {
            previewSource?.terminate();
            rendererHeavyWorkClient.reset();
        }
    });

    it('cancels initial desktop DjVu preview open before broker grant when document-open signal aborts', async () => {
        vi.resetModules();
        vi.stubGlobal('Worker', RecordingWorker);
        const { requireDocumentRef } = await import('@contracts/documentRef');
        const { createElectronPlatformApiFixture } = await import('@tests/helpers/createElectronPlatformApiFixture');
        const { rendererHeavyWorkClient } = await import('@app/platform/browser-api/rendererHeavyWork');

        const fixtureBytes = await readFile(resolve('tests/fixtures/djvu/sources/photo-art.djvu'));
        const acquireStarted = Promise.withResolvers<void>();
        const releaseObserved = Promise.withResolvers<void>();
        let acquireAborted = false;

        const electronApi = createElectronPlatformApiFixture({
            documentFiles: {
                statFile: vi.fn(async () => ({ size: fixtureBytes.byteLength })),
                readFileRange: vi.fn(async (_path, offset, length) => Uint8Array.from(fixtureBytes.subarray(offset, offset + length))),
            },
            djvu: {
                getInfo: vi.fn(async () => ({
                    pageCount: 1,
                    sourceDpi: 300,
                    hasBookmarks: false,
                    hasText: false,
                    metadata: {},
                })),
            },
            system: {
                acquireRendererHeavyWork: vi.fn((_request, options) => {
                    acquireStarted.resolve();
                    return new Promise<{ cycleId: string; leaseId: string; generation: number }>((_resolve, reject) => {
                        // adaptElectronPlatformApi adapts AbortSignal into a preload abort-subscription function.
                        const rawSignal = (options as { signal?: ((onAbort: () => void) => () => void) | AbortSignal } | undefined)?.signal;
                        if (typeof rawSignal === 'function') {
                            rawSignal(() => {
                                acquireAborted = true;
                                reject(new DOMException('Aborted', 'AbortError'));
                            });
                        } else {
                            rawSignal?.addEventListener(
                                'abort',
                                () => {
                                    acquireAborted = true;
                                    reject(new DOMException('Aborted', 'AbortError'));
                                },
                                { once: true },
                            );
                        }
                    });
                }),
                releaseRendererHeavyWork: vi.fn(async () => {
                    releaseObserved.resolve();
                    return false;
                }),
                onRendererHeavyWorkReclaim: vi.fn(() => () => undefined),
            },
        });
        vi.stubGlobal('window', { electronAPI: electronApi });

        try {
            const { createDjvuPagePreviewSourceFromPath } = await import('@app/platform/browser-api/createDjvuWorkerFromPath');
            const openAbort = new AbortController();
            const pendingOpen = createDjvuPagePreviewSourceFromPath(requireDocumentRef('/tmp/superseded-open.djvu'), {
                signal: openAbort.signal,
            });
            await acquireStarted.promise;
            openAbort.abort();
            await expect(pendingOpen).rejects.toThrow('DjVu conversion canceled');
            await releaseObserved.promise;
            expect(acquireAborted).toBe(true);
            expect(RecordingWorker.instances).toHaveLength(0);
        } finally {
            rendererHeavyWorkClient.reset();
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
