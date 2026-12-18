import { afterEach, describe, expect, it, vi } from 'vitest';
import { parseDocumentRevisionToken } from '@contracts/documentRevision';

describe('runBrowserEngine and engine.worker regressions (D4/R01-2, D5/R06-1, D6/R06-2)', () => {
    afterEach(() => {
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
});
