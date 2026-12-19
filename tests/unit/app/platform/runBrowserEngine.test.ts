import { afterEach, describe, expect, it, vi } from 'vitest';
import { createHash } from 'node:crypto';
import { parseDocumentRevisionToken } from '@contracts/documentRevision';
import { PRECOMPILED_WASM_MODULE_MESSAGE_TYPE } from '@contracts/precompiledWasmModule';
import { WASM_REQUEST_ALLOCATION_ABI_VERSION } from '@contracts/getCheckedWasmMemoryView';

describe('runBrowserEngine and engine.worker regressions (D4/R01-2, D5/R06-1, D6/R06-2)', () => {
    afterEach(() => {
        vi.doUnmock('@app/platform/browser/loadWasmWithDeadline');
        vi.doUnmock('@app/platform/browser/nativeWasmTool');
        vi.doUnmock('@app/platform/browser/browserWasmAssets');
        vi.unstubAllGlobals();
        vi.resetModules();
        vi.restoreAllMocks();
    });

    it('R01-2 (D4): aborts a waiting queued request immediately on its own signal while preserving FIFO single-worker admission', async () => {
        const workers: Array<{
            onmessage: ((event: MessageEvent) => void) | null;
            postMessage: ReturnType<typeof vi.fn>;
            terminate: ReturnType<typeof vi.fn>;
        }> = [];
        class FakeWorker {
            public onmessage: ((event: MessageEvent) => void) | null = null;
            public onerror: ((event: ErrorEvent) => void) | null = null;
            public onmessageerror: (() => void) | null = null;
            public postMessage = vi.fn();
            public terminate = vi.fn();
            public constructor() {
                workers.push(this);
            }
        }
        vi.stubGlobal('Worker', FakeWorker);
        vi.doMock('@app/platform/androidShell', () => ({ isInstalledAndroidApp: () => false }));
        vi.doMock('@app/platform/browser-api/warmBrowserPdfOpenEngines', () => ({
            stopPrefetchingBrowserPdfOpenEngines: () => undefined,
        }));
        vi.doMock('@app/platform/browser/loadWasmWithDeadline', () => ({
            flushPrecompiledWasmModuleReports: () => Promise.resolve(),
            handlePrecompiledWasmModuleMessage: () => false,
            postPrecompiledWasmModules: () => undefined,
        }));

        const { runBrowserEngine } = await import('@app/platform/browser-api/runBrowserEngine');
        const first = runBrowserEngine({ kind: 'fingerprint' }, [new Blob(['first'])]);
        const c2 = new AbortController();
        const second = runBrowserEngine({ kind: 'fingerprint' }, [new Blob(['second'])], { signal: c2.signal });
        const third = runBrowserEngine({ kind: 'fingerprint' }, [new Blob(['third'])]);

        await vi.waitFor(() => expect(workers).toHaveLength(1));

        const abortReason = new DOMException('Second canceled', 'AbortError');
        c2.abort(abortReason);

        // Second rejects immediately while first is still running, and third stays queued behind first.
        await expect(second).rejects.toBe(abortReason);
        expect(workers).toHaveLength(1);

        workers[0]!.onmessage?.({
            data: {
                type: 'result',
                output: null,
                result: { output: null, kind: 'fingerprint', report: { bytes: 5, sha256: '1'.repeat(64) } },
            },
        } as MessageEvent);
        await expect(first).resolves.toMatchObject({ report: { bytes: 5 } });

        await vi.waitFor(() => expect(workers).toHaveLength(2));
        workers[1]!.onmessage?.({
            data: {
                type: 'result',
                output: null,
                result: { output: null, kind: 'fingerprint', report: { bytes: 5, sha256: '3'.repeat(64) } },
            },
        } as MessageEvent);
        await expect(third).resolves.toMatchObject({ report: { sha256: '3'.repeat(64) } });
        expect(workers).toHaveLength(2);
    });

    it('R06-1 (D5): preserves typed NotReadableError across engine.worker transport to refresh once without relying on English text', async () => {
        const size = 32;
        const staleBlob = new Blob([new Uint8Array(size).fill(1)]);
        const freshBlob = new Blob([new Uint8Array(size).fill(2)]);
        const token = parseDocumentRevisionToken('drt1:browser:stale:1')!;
        const instance = Symbol('rev');

        const readableRevision = vi
            .fn()
            .mockResolvedValueOnce({ blob: staleBlob, token, byteRevision: 1, instance })
            .mockResolvedValueOnce({ blob: freshBlob, token, byteRevision: 1, instance });
        const assertDocumentRevisionCurrent = vi.fn().mockResolvedValue(undefined);
        vi.doMock('@app/platform/browserDocumentStore', () => ({
            browserDocumentStore: { readableRevision, assertDocumentRevisionCurrent },
        }));
        vi.doMock('@app/platform/androidShell', () => ({ isInstalledAndroidApp: () => false }));
        vi.doMock('@app/platform/browser-api/warmBrowserPdfOpenEngines', () => ({
            stopPrefetchingBrowserPdfOpenEngines: () => undefined,
        }));
        vi.doMock('@app/platform/browser/loadWasmWithDeadline', () => ({
            flushPrecompiledWasmModuleReports: () => Promise.resolve(),
            handlePrecompiledWasmModuleMessage: () => false,
            postPrecompiledWasmModules: () => undefined,
        }));

        let mode: 'normal' | 'unrelated-io' = 'normal';
        let capturedImports: ((getMemory: () => WebAssembly.Memory) => WebAssembly.Imports) | undefined;
        vi.doMock('@app/platform/browser/nativeWasmTool', () => ({
            createNativeWasmToolLoader: (desc: { imports: (getMemory: () => WebAssembly.Memory) => WebAssembly.Imports }) => {
                capturedImports = desc.imports;
                return {
                    load: async () => ({ memory: new WebAssembly.Memory({ initial: 1 }) }),
                    callLoaded: (tool: { memory: WebAssembly.Memory }) => {
                        if (mode === 'unrelated-io') {
                            throw new Error('Disk read failed');
                        }
                        const imports = capturedImports!(() => tool.memory) as {
                            evb_host: { evb_host_source_read: (i: number, o: number, p: number, l: number) => number };
                        };
                        imports.evb_host.evb_host_source_read(0, 0, 0, 8);
                        return {
                            status: 'ok',
                            output: new TextEncoder().encode(
                                JSON.stringify({
                                    type: 'result',
                                    result: { output: null, kind: 'fingerprint', report: { bytes: size, sha256: 'a'.repeat(64) } },
                                }),
                            ),
                        };
                    },
                    discard: () => undefined,
                };
            },
        }));

        const workerListeners: Array<(e: MessageEvent) => void> = [];
        let deliverToParent: ((e: MessageEvent) => void) | null = null;
        vi.stubGlobal('self', {
            crossOriginIsolated: false,
            addEventListener: (type: string, fn: (e: MessageEvent) => void) => {
                if (type === 'message') {
                    workerListeners.push(fn);
                }
            },
            postMessage: (data: unknown) => {
                queueMicrotask(() => deliverToParent?.({ data } as MessageEvent));
            },
        });
        const staleSlices = new WeakSet<Blob>();
        vi.stubGlobal(
            'FileReaderSync',
            class {
                public readAsArrayBuffer(blob: Blob) {
                    if (staleSlices.has(blob)) {
                        // Localized non-English message proves retry relies on typed error identity, not English text.
                        throw new DOMException('Datei konnte nicht gelesen werden.', 'NotReadableError');
                    }
                    return new ArrayBuffer(blob.size);
                }
            },
        );
        const origSlice = staleBlob.slice.bind(staleBlob);
        staleBlob.slice = (...args: Parameters<Blob['slice']>) => {
            const sliced = origSlice(...args);
            staleSlices.add(sliced);
            return sliced;
        };

        await import('@app/platform/browser-api/engine.worker');

        class BridgedWorker {
            public onerror: ((e: ErrorEvent) => void) | null = null;
            public onmessageerror: (() => void) | null = null;
            public set onmessage(handler: ((e: MessageEvent) => void) | null) {
                deliverToParent = handler;
            }
            public postMessage(data: unknown) {
                for (const fn of workerListeners) {
                    fn({ data } as MessageEvent);
                }
            }
            public terminate() {
                // noop
            }
        }
        vi.stubGlobal('Worker', BridgedWorker);

        const { openBrowserPdfRevision } = await import('@app/platform/browser-api/browserPdfRevision');
        const { runBrowserEngine } = await import('@app/platform/browser-api/runBrowserEngine');

        const rev = await openBrowserPdfRevision('browser://documents/stale.pdf');
        const res = await rev.withBlob((blob) => runBrowserEngine({ kind: 'fingerprint' }, [blob]));
        expect(res.report.bytes).toBe(size);
        expect(readableRevision).toHaveBeenCalledTimes(2);

        // Unrelated I/O error propagates without refreshing the Blob.
        mode = 'unrelated-io';
        await expect(rev.withBlob((blob) => runBrowserEngine({ kind: 'fingerprint' }, [blob]))).rejects.toThrow('Disk read failed');
        expect(readableRevision).toHaveBeenCalledTimes(2);
    });

    it('R06-2 (D6): falls back to serial once on threaded scan startup failure only, reporting 1 core', async () => {
        const { NativeWasmThreadStartError } = await import('@app/platform/browser/nativeWasmThreadedTool');
        const loadedDescriptors: Array<{ hasThreads: boolean }> = [];
        const requestCores: number[] = [];
        const discards = vi.fn();
        let threadedBehavior: 'ok' | 'start-error' | 'post-start-error' = 'start-error';

        vi.doMock('@app/platform/browser/loadWasmWithDeadline', () => ({
            flushPrecompiledWasmModuleReports: () => Promise.resolve(),
            handlePrecompiledWasmModuleMessage: () => false,
        }));
        vi.doMock('@app/platform/browser/nativeWasmTool', () => ({
            createNativeWasmToolLoader: (desc: { threads?: unknown }) => {
                const hasThreads = desc.threads !== undefined;
                loadedDescriptors.push({ hasThreads });
                return {
                    load: async () => {
                        if (hasThreads && threadedBehavior === 'start-error') {
                            throw new NativeWasmThreadStartError(
                                'The document engine could not start its threads: Nested worker unavailable',
                            );
                        }
                        return { memory: new WebAssembly.Memory({ initial: 1 }) };
                    },
                    callLoaded: (_tool: unknown, reqBytes: Uint8Array) => {
                        const req = JSON.parse(new TextDecoder().decode(reqBytes)) as { cores: number };
                        requestCores.push(req.cores);
                        if (hasThreads && threadedBehavior === 'post-start-error') {
                            throw new Error('Post-start I/O failure');
                        }
                        return {
                            status: 'ok',
                            output: new TextEncoder().encode(
                                JSON.stringify({
                                    type: 'result',
                                    result: {
                                        output: null,
                                        kind: 'scan-detect',
                                        report: { pageCount: 1, outputMappings: [], perPageStreamSizes: [] },
                                    },
                                }),
                            ),
                        };
                    },
                    discard: discards,
                };
            },
        }));

        const replies: unknown[] = [];
        const listeners: Array<(e: MessageEvent) => void> = [];
        vi.stubGlobal('self', {
            crossOriginIsolated: true,
            addEventListener: (type: string, fn: (e: MessageEvent) => void) => {
                if (type === 'message') {
                    listeners.push(fn);
                }
            },
            postMessage: (msg: unknown) => replies.push(msg),
        });
        vi.stubGlobal('navigator', { hardwareConcurrency: 4 });
        vi.stubGlobal('FileReaderSync', class {});

        await import('@app/platform/browser-api/engine.worker');

        // 1. Thread startup failure falls back to serial once with cores: 1.
        listeners[0]!({
            data: { job: { kind: 'scan-detect', options: { settings: {} } }, inputs: [new Blob(['%PDF-1.7'])], scratch: '' },
        } as MessageEvent);
        await vi.waitFor(() => expect(replies).toHaveLength(1));
        expect(replies[0]).toMatchObject({ type: 'result', result: { kind: 'scan-detect', report: { pageCount: 1 } } });
        expect(loadedDescriptors).toEqual([{ hasThreads: true }, { hasThreads: false }]);
        expect(requestCores).toEqual([1]);
        expect(discards).toHaveBeenCalledTimes(2);

        // 2. Healthy threaded run uses threaded descriptor with cores: 4.
        loadedDescriptors.length = 0;
        requestCores.length = 0;
        threadedBehavior = 'ok';
        listeners[0]!({
            data: { job: { kind: 'scan-detect', options: { settings: {} } }, inputs: [new Blob(['%PDF-1.7'])], scratch: '' },
        } as MessageEvent);
        await vi.waitFor(() => expect(replies).toHaveLength(2));
        expect(replies[1]).toMatchObject({ type: 'result' });
        expect(loadedDescriptors).toEqual([{ hasThreads: true }]);
        expect(requestCores).toEqual([4]);

        // 3. Post-start failure does NOT fall back to serial.
        loadedDescriptors.length = 0;
        requestCores.length = 0;
        threadedBehavior = 'post-start-error';
        listeners[0]!({
            data: { job: { kind: 'scan-detect', options: { settings: {} } }, inputs: [new Blob(['%PDF-1.7'])], scratch: '' },
        } as MessageEvent);
        await vi.waitFor(() => expect(replies).toHaveLength(3));
        expect(replies[2]).toMatchObject({ type: 'error', code: 'io', message: 'Post-start I/O failure' });
        expect(loadedDescriptors).toEqual([{ hasThreads: true }]);
        expect(requestCores).toEqual([4]);
    });

    it('hands off a cold-compiled engine module before terminating its worker even when SHA-256 finishes after job execution', async () => {
        const EMPTY_WASM = Uint8Array.of(0, 97, 115, 109, 1, 0, 0, 0);
        const expectedDigest = createHash('sha256').update(EMPTY_WASM).digest('hex');
        let currentEngineWasmPath = '/wasm/by-content/test-rev-1/evb-engine.wasm';
        const memory = new WebAssembly.Memory({ initial: 1 });
        const resultPayload = new TextEncoder().encode(
            JSON.stringify({
                type: 'result',
                result: { output: null, kind: 'fingerprint', report: { bytes: 5, sha256: 'b'.repeat(64) } },
            }),
        );
        const toolExports = {
            memory,
            evb_wasm_request_allocation_abi_version: () => WASM_REQUEST_ALLOCATION_ABI_VERSION,
            evb_engine_alloc: (_byteLength: number) => 16,
            evb_engine_free: (_pointer: number, _byteLength: number) => undefined,
            evb_engine_run: (_pointer: number, _byteLength: number) => {
                new Uint8Array(memory.buffer, 128, resultPayload.byteLength).set(resultPayload);
                return 0;
            },
            evb_engine_output_ptr: () => 128,
            evb_engine_output_len: () => resultPayload.byteLength,
            evb_engine_error_ptr: () => 0,
            evb_engine_error_len: () => 0,
        } as unknown as WebAssembly.Exports;

        vi.stubGlobal('location', { href: 'https://viewer.test/workspace' });
        vi.stubGlobal('FileReaderSync', class {});
        vi.doMock('@app/platform/androidShell', () => ({ isInstalledAndroidApp: () => false }));
        vi.doMock('@app/platform/browser-api/warmBrowserPdfOpenEngines', () => ({
            stopPrefetchingBrowserPdfOpenEngines: () => undefined,
        }));
        vi.doMock('@app/platform/browser/browserWasmAssets', () => ({
            browserWasmPath: (name: string) => (name === 'evb-engine.wasm' ? currentEngineWasmPath : `/wasm/by-content/test-rev-1/${name}`),
        }));

        const fetchMock = vi.fn(async () => new Response(EMPTY_WASM, { headers: { 'content-type': 'application/wasm' } }));
        vi.stubGlobal('fetch', fetchMock);

        const realCompile = WebAssembly.compile.bind(WebAssembly);
        const instantiateStreamingMock = vi.fn(async (response: Response) => {
            const module = await realCompile(await response.arrayBuffer());
            return { module, instance: { exports: toolExports } as unknown as WebAssembly.Instance };
        });
        const instantiateMock = vi.fn(async (source: WebAssembly.Module | BufferSource) => {
            if (source instanceof WebAssembly.Module) {
                return { exports: toolExports } as unknown as WebAssembly.Instance;
            }
            const module = await realCompile(source);
            return { module, instance: { exports: toolExports } as unknown as WebAssembly.Instance };
        });
        vi.spyOn(WebAssembly, 'instantiateStreaming').mockImplementation(
            instantiateStreamingMock as unknown as typeof WebAssembly.instantiateStreaming,
        );
        vi.spyOn(WebAssembly, 'instantiate').mockImplementation(instantiateMock as unknown as typeof WebAssembly.instantiate);

        const realDigest = crypto.subtle.digest.bind(crypto.subtle);
        let pendingDigestGate: ReturnType<typeof Promise.withResolvers<void>> | null = null;
        let failNextDigest = false;
        const digestMock = vi.spyOn(crypto.subtle, 'digest').mockImplementation(async (algorithm, data) => {
            if (pendingDigestGate) {
                const gate = pendingDigestGate;
                pendingDigestGate = null;
                await gate.promise;
            }
            if (failNextDigest) {
                failNextDigest = false;
                throw new Error('SHA-256 failed');
            }
            return realDigest(algorithm, data);
        });

        // Separate parent and worker module instances so main thread and each spawned worker
        // maintain independent `readyModules` caches, matching real DedicatedWorker isolation.
        const parentLoadWasm = await import('@app/platform/browser/loadWasmWithDeadline');
        const { runBrowserEngine } = await import('@app/platform/browser-api/runBrowserEngine');

        const workerLogs: Array<{
            terminated: boolean;
            postedToWorker: unknown[];
            receivedFromWorker: unknown[];
            droppedAfterTerminate: number;
        }> = [];

        class IsolatedEngineWorker {
            public onmessage: ((event: MessageEvent) => void) | null = null;
            public onerror: ((event: ErrorEvent) => void) | null = null;
            public onmessageerror: (() => void) | null = null;
            private terminated = false;
            private readonly inbox: unknown[] = [];
            private listener: ((event: MessageEvent) => void) | null = null;
            private readonly ready: Promise<void>;
            private readonly log: (typeof workerLogs)[number];

            public constructor() {
                this.log = { terminated: false, postedToWorker: [], receivedFromWorker: [], droppedAfterTerminate: 0 };
                workerLogs.push(this.log);
                const workerSelf = {
                    crossOriginIsolated: false,
                    location: { href: 'https://viewer.test/_nuxt/engine.worker.js' },
                    addEventListener: (type: string, fn: (event: MessageEvent) => void) => {
                        if (type === 'message') {
                            this.listener = fn;
                        }
                    },
                    postMessage: (data: unknown) => {
                        // Match DedicatedWorker semantics: messages posted after terminate() are dropped.
                        if (this.terminated) {
                            this.log.droppedAfterTerminate += 1;
                            return;
                        }
                        this.log.receivedFromWorker.push(data);
                        queueMicrotask(() => {
                            if (!this.terminated) {
                                this.onmessage?.({ data } as MessageEvent);
                            }
                        });
                    },
                };
                this.ready = (async () => {
                    vi.resetModules();
                    vi.stubGlobal('self', workerSelf);
                    await import('@app/platform/browser-api/engine.worker');
                    for (const queued of this.inbox.splice(0)) {
                        if (!this.terminated) {
                            this.listener?.({ data: queued } as MessageEvent);
                        }
                    }
                })();
            }

            public postMessage(data: unknown) {
                this.log.postedToWorker.push(data);
                if (this.listener) {
                    this.listener({ data } as MessageEvent);
                } else {
                    this.inbox.push(data);
                }
                void this.ready;
            }

            public terminate() {
                this.terminated = true;
                this.log.terminated = true;
            }
        }

        vi.stubGlobal('Worker', IsolatedEngineWorker);

        // 1. Failed SHA-256 must NOT hang the job and must NOT cache or hand off an unverified module.
        failNextDigest = true;
        const unverified = await runBrowserEngine({ kind: 'fingerprint' }, [new Blob(['first'])]);
        expect(unverified.report.bytes).toBe(5);
        expect(
            workerLogs[0]!.receivedFromWorker.some(
                (msg) => typeof msg === 'object' && msg !== null && Reflect.get(msg, 'type') === PRECOMPILED_WASM_MODULE_MESSAGE_TYPE,
            ),
        ).toBe(false);
        expect(fetchMock).toHaveBeenCalledTimes(1);
        expect(digestMock).toHaveBeenCalledTimes(1);

        // 2. Cold compile whose SHA-256 finishes AFTER instantiateStreaming + synchronous callLoaded:
        //    worker must flush the verified handoff BEFORE posting 'result' so the parent receives it
        //    before calling terminate().
        const digestGate = Promise.withResolvers<void>();
        pendingDigestGate = digestGate;
        const coldJob = runBrowserEngine({ kind: 'fingerprint' }, [new Blob(['second'])]);
        await vi.waitFor(() => expect(digestMock).toHaveBeenCalledTimes(2));
        // Even after instantiateStreaming and callLoaded ran, 'result' has not terminated worker #2 yet.
        expect(workerLogs[1]!.terminated).toBe(false);
        digestGate.resolve();
        const coldResult = await coldJob;
        expect(coldResult.report.bytes).toBe(5);
        expect(workerLogs[1]!.terminated).toBe(true);
        const handoffIndex = workerLogs[1]!.receivedFromWorker.findIndex(
            (msg) => typeof msg === 'object' && msg !== null && Reflect.get(msg, 'type') === PRECOMPILED_WASM_MODULE_MESSAGE_TYPE,
        );
        const resultIndex = workerLogs[1]!.receivedFromWorker.findIndex(
            (msg) => typeof msg === 'object' && msg !== null && Reflect.get(msg, 'type') === 'result',
        );
        expect(handoffIndex).toBeGreaterThanOrEqual(0);
        expect(resultIndex).toBeGreaterThan(handoffIndex);
        expect(workerLogs[1]!.receivedFromWorker[handoffIndex]).toMatchObject({
            type: PRECOMPILED_WASM_MODULE_MESSAGE_TYPE,
            path: `https://viewer.test${currentEngineWasmPath}`,
            digest: expectedDigest,
        });

        // 3. Subsequent jobs reuse the precompiled module with zero extra fetches, compilations, or hashes.
        const warmResult = await runBrowserEngine({ kind: 'fingerprint' }, [new Blob(['third'])]);
        expect(warmResult.report.bytes).toBe(5);
        expect(fetchMock).toHaveBeenCalledTimes(2);
        expect(instantiateStreamingMock).toHaveBeenCalledTimes(2);
        expect(digestMock).toHaveBeenCalledTimes(2);
        expect(instantiateMock).toHaveBeenCalledTimes(1);
        expect(
            workerLogs[2]!.postedToWorker.some(
                (msg) =>
                    typeof msg === 'object' &&
                    msg !== null &&
                    Reflect.get(msg, 'type') === PRECOMPILED_WASM_MODULE_MESSAGE_TYPE &&
                    Reflect.get(msg, 'digest') === expectedDigest,
            ),
        ).toBe(true);

        // 4. Cancellation while a cold digest flush is pending aborts immediately and terminates the worker.
        const neverDigest = Promise.withResolvers<void>();
        pendingDigestGate = neverDigest;
        // Use a distinct revision URL so this worker cold-compiles again (not cached by parentLoadWasm).
        currentEngineWasmPath = '/wasm/by-content/test-rev-2/evb-engine.wasm';
        const abortController = new AbortController();
        const abortedJob = runBrowserEngine({ kind: 'fingerprint' }, [new Blob(['fourth'])], { signal: abortController.signal });
        await vi.waitFor(() => expect(digestMock).toHaveBeenCalledTimes(3));
        const abortReason = new DOMException('Cancelled during flush', 'AbortError');
        abortController.abort(abortReason);
        await expect(abortedJob).rejects.toBe(abortReason);
        expect(workerLogs[3]!.terminated).toBe(true);
        neverDigest.resolve();
        await vi.waitFor(() => expect(workerLogs[3]!.droppedAfterTerminate).toBeGreaterThanOrEqual(2));
        // Keep parentLoadWasm referenced so module cache stays live during the assertions.
        expect(typeof parentLoadWasm.handlePrecompiledWasmModuleMessage).toBe('function');
    });

    it('reuses a warm engine worker and WASM instance across read-only viewer PDF operations, disposing on abort, non-viewer jobs, and idle TTL', async () => {
        vi.useFakeTimers();
        const EMPTY_WASM = Uint8Array.of(0, 97, 115, 109, 1, 0, 0, 0);
        const memory = new WebAssembly.Memory({ initial: 1 });
        let wasmInstantiations = 0;
        let callIndex = 0;
        const encodeResult = () =>
            new TextEncoder().encode(
                JSON.stringify({
                    type: 'result',
                    result: {
                        output: null,
                        kind: 'pdf-operation',
                        report: { pageCount: 1, bytes: 0, appended: false, data: { callIndex } },
                    },
                }),
            );
        const toolExports = {
            memory,
            evb_wasm_request_allocation_abi_version: () => WASM_REQUEST_ALLOCATION_ABI_VERSION,
            evb_engine_alloc: (_byteLength: number) => 16,
            evb_engine_free: (_pointer: number, _byteLength: number) => undefined,
            evb_engine_run: (_pointer: number, _byteLength: number) => {
                callIndex += 1;
                const payload = encodeResult();
                new Uint8Array(memory.buffer, 128, payload.byteLength).set(payload);
                return 0;
            },
            evb_engine_output_ptr: () => 128,
            evb_engine_output_len: () => encodeResult().byteLength,
            evb_engine_error_ptr: () => 0,
            evb_engine_error_len: () => 0,
        } as unknown as WebAssembly.Exports;

        vi.stubGlobal('location', { href: 'https://viewer.test/workspace' });
        vi.stubGlobal('FileReaderSync', class {});
        vi.stubGlobal(
            'fetch',
            vi.fn(async () => new Response(EMPTY_WASM, { headers: { 'content-type': 'application/wasm' } })),
        );
        const realCompile = WebAssembly.compile.bind(WebAssembly);
        vi.spyOn(WebAssembly, 'instantiateStreaming').mockImplementation((async (response: Response) => {
            wasmInstantiations += 1;
            const module = await realCompile(await response.arrayBuffer());
            return { module, instance: { exports: toolExports } as unknown as WebAssembly.Instance };
        }) as unknown as typeof WebAssembly.instantiateStreaming);
        vi.spyOn(WebAssembly, 'instantiate').mockImplementation((async (source: WebAssembly.Module | BufferSource) => {
            wasmInstantiations += 1;
            if (source instanceof WebAssembly.Module) {
                return { exports: toolExports } as unknown as WebAssembly.Instance;
            }
            const module = await realCompile(source);
            return { module, instance: { exports: toolExports } as unknown as WebAssembly.Instance };
        }) as unknown as typeof WebAssembly.instantiate);
        vi.doMock('@app/platform/androidShell', () => ({ isInstalledAndroidApp: () => false }));
        vi.doMock('@app/platform/browser-api/warmBrowserPdfOpenEngines', () => ({
            stopPrefetchingBrowserPdfOpenEngines: () => undefined,
        }));
        vi.doMock('@app/platform/browser/browserWasmAssets', () => ({
            browserWasmPath: (name: string) => `/wasm/by-content/pool-test/${name}`,
        }));

        const { runBrowserEngine } = await import('@app/platform/browser-api/runBrowserEngine');

        const workerLogs: Array<{ terminated: boolean; posts: number }> = [];
        let holdNextWorkerReply = false;
        let releaseHeldReply: (() => void) | null = null;

        class PooledEngineWorker {
            public onmessage: ((event: MessageEvent) => void) | null = null;
            public onerror: ((event: ErrorEvent) => void) | null = null;
            public onmessageerror: (() => void) | null = null;
            private terminated = false;
            private listener: ((event: MessageEvent) => void) | null = null;
            private readonly inbox: unknown[] = [];
            private readonly log: (typeof workerLogs)[number];

            public constructor() {
                this.log = { terminated: false, posts: 0 };
                workerLogs.push(this.log);
                const workerSelf = {
                    crossOriginIsolated: false,
                    location: { href: 'https://viewer.test/_nuxt/engine.worker.js' },
                    addEventListener: (type: string, fn: (event: MessageEvent) => void) => {
                        if (type === 'message') {
                            this.listener = fn;
                        }
                    },
                    postMessage: (data: unknown) => {
                        const deliver = () => {
                            if (!this.terminated) {
                                this.onmessage?.({ data } as MessageEvent);
                            }
                        };
                        if (holdNextWorkerReply) {
                            holdNextWorkerReply = false;
                            releaseHeldReply = deliver;
                            return;
                        }
                        queueMicrotask(deliver);
                    },
                };
                void (async () => {
                    vi.resetModules();
                    vi.stubGlobal('self', workerSelf);
                    await import('@app/platform/browser-api/engine.worker');
                    for (const queued of this.inbox.splice(0)) {
                        if (!this.terminated) {
                            this.listener?.({ data: queued } as MessageEvent);
                        }
                    }
                })();
            }

            public postMessage(data: unknown) {
                this.log.posts += 1;
                if (this.listener) {
                    this.listener({ data } as MessageEvent);
                } else {
                    this.inbox.push(data);
                }
            }

            public terminate() {
                this.terminated = true;
                this.log.terminated = true;
            }
        }

        vi.stubGlobal('Worker', PooledEngineWorker);
        try {
            const pdf = new Blob(['%PDF-1.7']);
            const first = await runBrowserEngine(
                { kind: 'pdf-operation', options: { operation: 'readViewerData', afterPage: 0, payload: { kind: 'page', pageNumber: 1 } } },
                [pdf],
            );
            const second = await runBrowserEngine(
                { kind: 'pdf-operation', options: { operation: 'readPageDisplayList', pages: [1], afterPage: 0 } },
                [pdf],
            );
            const third = await runBrowserEngine(
                { kind: 'pdf-operation', options: { operation: 'readViewerSlice', pages: [1], afterPage: 0, payload: {} } },
                [pdf],
            );
            expect(first.report.data).toEqual({ callIndex: 1 });
            expect(second.report.data).toEqual({ callIndex: 2 });
            expect(third.report.data).toEqual({ callIndex: 3 });
            // All three read-only viewer operations shared one worker and one WASM instantiation.
            expect(workerLogs).toHaveLength(1);
            expect(workerLogs[0]!.terminated).toBe(false);
            expect(wasmInstantiations).toBe(1);

            // An aborted viewer read terminates the pooled worker immediately.
            holdNextWorkerReply = true;
            const abortController = new AbortController();
            const aborted = runBrowserEngine(
                { kind: 'pdf-operation', options: { operation: 'readPageDisplayList', pages: [2], afterPage: 0 } },
                [pdf],
                { signal: abortController.signal },
            );
            await vi.waitFor(() => expect(releaseHeldReply).not.toBeNull());
            const abortReason = new DOMException('Viewer read cancelled', 'AbortError');
            abortController.abort(abortReason);
            await expect(aborted).rejects.toBe(abortReason);
            expect(workerLogs[0]!.terminated).toBe(true);
            releaseHeldReply = null;

            // The next viewer read spawns a fresh pooled worker, which then terminates after the idle TTL.
            await runBrowserEngine({ kind: 'pdf-operation', options: { operation: 'readPageDisplayList', pages: [3], afterPage: 0 } }, [
                pdf,
            ]);
            expect(workerLogs).toHaveLength(2);
            expect(workerLogs[1]!.terminated).toBe(false);
            vi.advanceTimersByTime(15_000);
            expect(workerLogs[1]!.terminated).toBe(true);

            // A non-poolable job disposes any idle pooled worker before running one-shot.
            await runBrowserEngine({ kind: 'pdf-operation', options: { operation: 'readPageSizes' } }, [pdf]);
            expect(workerLogs).toHaveLength(3);
            expect(workerLogs[2]!.terminated).toBe(false);
            await runBrowserEngine({ kind: 'pdf-operation', options: { operation: 'textBoxAppearance' } }, [pdf]);
            expect(workerLogs[2]!.terminated).toBe(true);
            expect(workerLogs).toHaveLength(4);
            expect(workerLogs[3]!.terminated).toBe(true);
        } finally {
            vi.useRealTimers();
        }
    });
});
