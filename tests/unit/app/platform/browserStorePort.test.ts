import { afterEach, describe, expect, it, vi } from 'vitest';
import { BrowserDocumentStore } from '@app/platform/browser/browserDocumentRepository';
import { publishSourceBlob } from '@app/platform/browser/browserPublication';
import {
    browserWitnessPort,
    createMemoryStorePort,
    createWorkerStorePort,
    openBrowserStorePort,
    openStoreFileBlob,
} from '@app/platform/browser/browserStorePort';
import type { TOpfsRequest } from '@app/platform/browser/opfsStore.worker';
import { contentWitness } from '@document-store/contentWitness';
import { createDocument } from '@document-store/documentDirectory';

class MockStoreWorker extends EventTarget {
    readonly sent: TOpfsRequest[] = [];
    terminated = false;
    private readonly handler: (request: TOpfsRequest) => {
        result?: unknown;
        error?: { name: string; message: string };
    } | null;
    private readonly onPostMessage: ((request: TOpfsRequest) => void) | undefined;

    constructor(
        handler: (request: TOpfsRequest) => {
            result?: unknown;
            error?: { name: string; message: string };
        } | null,
        onPostMessage?: (request: TOpfsRequest) => void,
    ) {
        super();
        this.handler = handler;
        this.onPostMessage = onPostMessage;
    }

    postMessage(message: unknown) {
        if (typeof message !== 'object' || message === null || !('op' in message)) {
            return;
        }
        const request = message as TOpfsRequest;
        this.onPostMessage?.(request);
        this.sent.push(request);
        const reply = this.handler(request);
        if (!reply) {
            return;
        }
        queueMicrotask(() => {
            this.dispatchEvent(
                new MessageEvent('message', {
                    data: {
                        id: request.id,
                        ...reply,
                    },
                }),
            );
        });
    }

    deliverReply(id: number, reply: { result?: unknown; error?: { name: string; message: string } }) {
        this.dispatchEvent(new MessageEvent('message', { data: { id, ...reply } }));
    }

    emitWorkerError(message: string) {
        const event = new Event('error');
        Object.defineProperty(event, 'message', { value: message });
        this.dispatchEvent(event);
    }

    emitMessageError() {
        this.dispatchEvent(new MessageEvent('messageerror'));
    }

    terminate() {
        this.terminated = true;
    }
}

describe('browserStorePort typed worker RPC', () => {
    it('falls back to the memory store when OPFS worker probing fails', async () => {
        const failingWorker = new MockStoreWorker(() => ({
            error: { name: 'SecurityError', message: 'OPFS disabled' },
        }));
        vi.stubGlobal('Worker', MockStoreWorker);
        vi.stubGlobal('navigator', {
            storage: { getDirectory: vi.fn() },
            locks: { request: vi.fn() },
        });

        try {
            const opened = await openBrowserStorePort(() => failingWorker as unknown as Worker);

            expect(failingWorker.sent.map((request) => request.op)).toEqual(['probe']);
            expect(opened.durable).toBe(false);
            await opened.port.writeAtomic('docs/test.txt', new Uint8Array([65, 66]));
            expect(await opened.port.read('docs/test.txt')).toEqual(new Uint8Array([65, 66]));
        } finally {
            vi.unstubAllGlobals();
        }
    });

    it('cancels and expires hung worker witnessBlob jobs immediately, ignores late replies, and never terminates the shared OPFS worker', async () => {
        const files = new Map<string, Uint8Array>();
        const witnessReqIds: number[] = [];
        const worker = new MockStoreWorker((request) => {
            switch (request.op) {
                case 'probe':
                    return { result: true };
                case 'list':
                    return { result: [] };
                case 'witnessBlob':
                    witnessReqIds.push(request.id);
                    // Simulate a permanently hung Blob read inside the worker (no reply).
                    return null;
                case 'cancelWitnessJob':
                case 'promoteWitnessJob':
                    return { result: undefined };
                case 'writeAtomic': {
                    const [path, bytes] = request.args as [string, Uint8Array];
                    files.set(path, bytes.slice());
                    return { result: undefined };
                }
                case 'read': {
                    const [path] = request.args as [string];
                    return { result: files.get(path)?.slice() ?? new Uint8Array(0) };
                }
                default:
                    return { result: undefined };
            }
        });
        vi.stubGlobal('Worker', MockStoreWorker);
        vi.stubGlobal('navigator', {
            storage: { getDirectory: vi.fn() },
            locks: { request: vi.fn() },
        });

        try {
            const opened = await openBrowserStorePort(() => worker as unknown as Worker);
            expect(opened.durable).toBe(true);

            // 1. Timeout on a hung witnessBlob settles with TimeoutError, sends cancelWitnessJob, ignores late reply, and keeps worker alive.
            const expiringTask = browserWitnessPort.start(new Blob(['hung-timeout']), { background: false, timeoutMs: 25 });
            await expect(expiringTask.promise).rejects.toMatchObject({ name: 'TimeoutError' });
            expect(worker.terminated).toBe(false);
            expect(worker.sent.some((req) => req.op === 'cancelWitnessJob')).toBe(true);
            worker.deliverReply(witnessReqIds[0]!, { result: 'content-v2:12:late-reply' });

            // 2. Explicit cancel() on a hung witnessBlob settles immediately with AbortError and keeps worker alive.
            const cancelledTask = browserWitnessPort.start(new Blob(['hung-cancel']), { background: true });
            cancelledTask.cancel();
            await expect(cancelledTask.promise).rejects.toMatchObject({ name: 'AbortError' });
            expect(worker.terminated).toBe(false);
            worker.deliverReply(witnessReqIds[1]!, { result: 'content-v2:11:late-cancel' });

            // 3. Another document committing on the SAME shared OPFS worker still succeeds undisturbed.
            await opened.port.writeAtomic('documents/other/manifest.json', new TextEncoder().encode('{"ok":true}'));
            expect(new TextDecoder().decode(await opened.port.read('documents/other/manifest.json'))).toBe('{"ok":true}');
            expect(worker.terminated).toBe(false);
        } finally {
            worker.emitWorkerError('test cleanup');
            vi.unstubAllGlobals();
        }
    });

    it('shares one background witness admission limit across multiple documents, and lets cancel/promote bypass the queue', async () => {
        const witnessRequests: Array<{ id: number; background: boolean }> = [];
        const worker = new MockStoreWorker((request) => {
            switch (request.op) {
                case 'probe':
                    return { result: true };
                case 'list':
                    return { result: [] };
                case 'witnessBlob': {
                    const [, opts] = request.args as [Blob, { jobId?: number; background?: boolean } | undefined];
                    witnessRequests.push({ id: request.id, background: opts?.background === true });
                    return null;
                }
                case 'cancelWitnessJob':
                case 'promoteWitnessJob':
                    return { result: undefined };
                default:
                    return { result: undefined };
            }
        });
        vi.stubGlobal('Worker', MockStoreWorker);
        vi.stubGlobal('navigator', {
            storage: { getDirectory: vi.fn() },
            locks: { request: vi.fn() },
        });

        try {
            const opened = await openBrowserStorePort(() => worker as unknown as Worker);
            expect(opened.durable).toBe(true);

            // Start 4 background document hashes concurrently: only the first is admitted to the worker.
            const taskA = browserWitnessPort.start(new Blob(['doc-A']), { background: true });
            const taskB = browserWitnessPort.start(new Blob(['doc-B']), { background: true });
            const taskC = browserWitnessPort.start(new Blob(['doc-C']), { background: true });
            const taskD = browserWitnessPort.start(new Blob(['doc-D']), { background: true });
            expect(witnessRequests).toHaveLength(1);
            expect(witnessRequests[0]!.background).toBe(true);

            // Cancelling queued taskB settles it immediately without ever sending a worker RPC.
            taskB.cancel();
            await expect(taskB.promise).rejects.toMatchObject({ name: 'AbortError' });
            expect(witnessRequests).toHaveLength(1);

            // Promoting queued taskC starts it urgently right away without waiting for active background taskA.
            taskC.promote();
            expect(witnessRequests).toHaveLength(2);
            expect(witnessRequests[1]!.background).toBe(false);
            worker.deliverReply(witnessRequests[1]!.id, { result: 'content-v2:5:doc-c' });
            expect(await taskC.promise).toBe('content-v2:5:doc-c');
            // TaskD is still waiting for taskA's background slot.
            expect(witnessRequests).toHaveLength(2);

            // Finishing taskA releases the single background slot and admits queued taskD.
            worker.deliverReply(witnessRequests[0]!.id, { result: 'content-v2:5:doc-a' });
            expect(await taskA.promise).toBe('content-v2:5:doc-a');
            expect(witnessRequests).toHaveLength(3);
            expect(witnessRequests[2]!.background).toBe(true);
            worker.deliverReply(witnessRequests[2]!.id, { result: 'content-v2:5:doc-d' });
            expect(await taskD.promise).toBe('content-v2:5:doc-d');
        } finally {
            worker.emitWorkerError('test cleanup');
            vi.unstubAllGlobals();
        }
    });
});

function createFakeOpfsRoot(backing = new Map<string, Uint8Array>(), writeError?: () => unknown) {
    const dirHandle = (prefix: string): FileSystemDirectoryHandle => {
        const keyOf = (name: string) => (prefix ? `${prefix}/${name}` : name);
        return {
            kind: 'directory',
            name: prefix.split('/').at(-1) ?? '',
            async getDirectoryHandle(name: string, options?: FileSystemGetDirectoryOptions) {
                const sub = keyOf(name);
                if (!options?.create && ![...backing.keys()].some((k) => k === sub || k.startsWith(`${sub}/`))) {
                    throw new DOMException(`Missing dir: ${sub}`, 'NotFoundError');
                }
                return dirHandle(sub);
            },
            async getFileHandle(name: string, options?: FileSystemGetFileOptions) {
                const fullPath = keyOf(name);
                if (!backing.has(fullPath)) {
                    if (!options?.create) {
                        throw new DOMException(`Missing file: ${fullPath}`, 'NotFoundError');
                    }
                    backing.set(fullPath, new Uint8Array(0));
                }
                let currentPath = fullPath;
                return {
                    kind: 'file',
                    name,
                    async getFile() {
                        const bytes = backing.get(currentPath);
                        if (!bytes) {
                            throw new DOMException(`Missing file: ${currentPath}`, 'NotFoundError');
                        }
                        return new File([bytes as Uint8Array<ArrayBuffer>], name);
                    },
                    async createSyncAccessHandle() {
                        return {
                            getSize: () => backing.get(currentPath)?.byteLength ?? 0,
                            read(buf: ArrayBufferView, opts?: { at?: number }) {
                                const src = backing.get(currentPath) ?? new Uint8Array(0);
                                const at = opts?.at ?? 0;
                                const target = new Uint8Array(buf.buffer, buf.byteOffset, buf.byteLength);
                                const slice = src.subarray(at, Math.min(src.byteLength, at + target.byteLength));
                                target.set(slice);
                                return slice.byteLength;
                            },
                            write(buf: ArrayBufferView, opts?: { at?: number }) {
                                if (writeError) {
                                    throw writeError();
                                }
                                const at = opts?.at ?? 0;
                                const src = new Uint8Array(buf.buffer, buf.byteOffset, buf.byteLength);
                                const prev = backing.get(currentPath) ?? new Uint8Array(0);
                                const next = new Uint8Array(Math.max(prev.byteLength, at + src.byteLength));
                                next.set(prev);
                                next.set(src, at);
                                backing.set(currentPath, next);
                                return src.byteLength;
                            },
                            truncate(len: number) {
                                const prev = backing.get(currentPath) ?? new Uint8Array(0);
                                const next = new Uint8Array(len);
                                next.set(prev.subarray(0, Math.min(prev.byteLength, len)));
                                backing.set(currentPath, next);
                            },
                            flush() {},
                            close() {},
                        };
                    },
                    async move(_dir: FileSystemDirectoryHandle, targetName: string) {
                        const targetPath = keyOf(targetName);
                        const bytes = backing.get(currentPath) ?? new Uint8Array(0);
                        backing.delete(currentPath);
                        backing.set(targetPath, bytes);
                        currentPath = targetPath;
                    },
                } as unknown as FileSystemFileHandle;
            },
            async removeEntry(name: string, options?: FileSystemRemoveOptions) {
                const target = keyOf(name);
                let removed = false;
                for (const key of [...backing.keys()]) {
                    if (key === target || (options?.recursive && key.startsWith(`${target}/`))) {
                        backing.delete(key);
                        removed = true;
                    }
                }
                if (!removed) {
                    throw new DOMException(`Missing entry: ${target}`, 'NotFoundError');
                }
            },
            async *keys() {
                const seen = new Set<string>();
                const base = prefix ? `${prefix}/` : '';
                for (const key of backing.keys()) {
                    if (key.startsWith(base)) {
                        const child = key.slice(base.length).split('/')[0]!;
                        if (!seen.has(child)) {
                            seen.add(child);
                            yield child;
                        }
                    }
                }
            },
        } as unknown as FileSystemDirectoryHandle;
    };
    return { backing, root: dirHandle('') };
}

function withTimeout<T>(promise: Promise<T>, label: string, ms = 250): Promise<T> {
    let timer: ReturnType<typeof setTimeout> | undefined;
    return Promise.race([
        promise,
        new Promise<never>((_resolve, reject) => {
            timer = setTimeout(() => reject(new Error(`Timed out waiting for ${label}`)), ms);
        }),
    ]).finally(() => {
        if (timer !== undefined) {
            clearTimeout(timer);
        }
    });
}

interface ITrackedPairedWorker {
    isIdle(): boolean;
    waitForIdle(): Promise<void>;
    terminate(): void;
}

let pairedWorkerSetupChain: Promise<void> = Promise.resolve();
const pendingPairedWorkerSetups = new Set<Promise<unknown>>();
const activePairedWorkers = new Set<ITrackedPairedWorker>();

async function waitForActivePairedWorkersIdle(): Promise<void> {
    while ([...activePairedWorkers].some((worker) => !worker.isIdle())) {
        await Promise.all([...activePairedWorkers].map((worker) => worker.waitForIdle()));
    }
}

async function drainPairedWorkers(): Promise<void> {
    while (pendingPairedWorkerSetups.size > 0 || [...activePairedWorkers].some((worker) => !worker.isIdle())) {
        if (pendingPairedWorkerSetups.size > 0) {
            await Promise.allSettled([...pendingPairedWorkerSetups]);
        }
        await waitForActivePairedWorkersIdle();
    }
    for (const worker of activePairedWorkers) {
        worker.terminate();
    }
    activePairedWorkers.clear();
}

function createPairedOpfsWorker(
    backing: Map<string, Uint8Array>,
    options: { failReplyOn?: (message: unknown) => boolean; onWriteAtomic?: (path: string) => void; writeError?: () => unknown } = {},
) {
    const setup = (async () => {
        const previousSetup = pairedWorkerSetupChain;
        let releaseSetup!: () => void;
        pairedWorkerSetupChain = new Promise<void>((resolve) => {
            releaseSetup = resolve;
        });
        await previousSetup;
        try {
            // Drain any already-started requests on earlier paired workers before replacing global `self`.
            await waitForActivePairedWorkersIdle();
            const workerBus = new EventTarget();
            const hostBus = new EventTarget();
            let terminated = false;
            let inFlight = 0;
            const pendingRequestIds = new Map<number, number>();
            const idleWaiters: Array<() => void> = [];
            const enterInFlight = () => {
                inFlight += 1;
            };
            const leaveInFlight = () => {
                inFlight -= 1;
                if (inFlight === 0) {
                    for (const resolve of idleWaiters.splice(0)) {
                        resolve();
                    }
                }
            };
            const resolveRequestId = (id: number) => {
                const count = pendingRequestIds.get(id);
                if (!count) {
                    return;
                }
                if (count === 1) {
                    pendingRequestIds.delete(id);
                } else {
                    pendingRequestIds.set(id, count - 1);
                }
                leaveInFlight();
            };
            const workerSelf = Object.assign(workerBus, {
                setTimeout(fn: () => void) {
                    enterInFlight();
                    queueMicrotask(() => {
                        try {
                            if (terminated) {
                                return;
                            }
                            try {
                                fn();
                            } catch (error) {
                                const message = error instanceof Error ? error.message : String(error);
                                hostBus.dispatchEvent(new ErrorEvent('error', { message }));
                            }
                        } finally {
                            leaveInFlight();
                        }
                    });
                    return 0;
                },
                postMessage(message: unknown) {
                    const replyId =
                        typeof message === 'object' && message !== null && typeof Reflect.get(message, 'id') === 'number'
                            ? (Reflect.get(message, 'id') as number)
                            : null;
                    if (terminated) {
                        if (replyId !== null) {
                            resolveRequestId(replyId);
                        }
                        return;
                    }
                    if (options.failReplyOn?.(message)) {
                        if (replyId !== null && typeof message === 'object' && message !== null && 'transportError' in message) {
                            resolveRequestId(replyId);
                        }
                        throw new DOMException('Reply could not be cloned', 'DataCloneError');
                    }
                    enterInFlight();
                    if (replyId !== null) {
                        resolveRequestId(replyId);
                    }
                    queueMicrotask(() => {
                        try {
                            if (!terminated) {
                                hostBus.dispatchEvent(new MessageEvent('message', { data: message }));
                            }
                        } finally {
                            leaveInFlight();
                        }
                    });
                },
            });
            const { root } = createFakeOpfsRoot(backing, options.writeError);
            const existingLocks = typeof navigator !== 'undefined' ? navigator.locks : undefined;
            vi.stubGlobal('self', workerSelf);
            vi.stubGlobal('navigator', {
                storage: { getDirectory: async () => root },
                locks: existingLocks ?? {
                    request: async (_name: string, _optsOrCb: unknown, maybeCb?: (lock: object) => unknown) => {
                        const cb = typeof _optsOrCb === 'function' ? (_optsOrCb as (lock: object) => unknown) : maybeCb!;
                        return cb({ name: _name });
                    },
                },
            });
            vi.resetModules();
            await import('@app/platform/browser/opfsStore.worker');
            const hostWorker = Object.assign(hostBus, {
                terminated: false,
                isIdle() {
                    return inFlight === 0;
                },
                waitForIdle() {
                    return inFlight === 0
                        ? Promise.resolve()
                        : new Promise<void>((resolve) => {
                              idleWaiters.push(resolve);
                          });
                },
                postMessage(message: unknown) {
                    if (terminated) {
                        return;
                    }
                    if (typeof message === 'object' && message !== null && Reflect.get(message, 'op') === 'writeAtomic') {
                        const args = Reflect.get(message, 'args') as [string, Uint8Array];
                        options.onWriteAtomic?.(args[0]);
                    }
                    const requestId =
                        typeof message === 'object' && message !== null && typeof Reflect.get(message, 'id') === 'number'
                            ? (Reflect.get(message, 'id') as number)
                            : null;
                    enterInFlight();
                    queueMicrotask(() => {
                        if (terminated) {
                            leaveInFlight();
                            return;
                        }
                        if (requestId !== null) {
                            pendingRequestIds.set(requestId, (pendingRequestIds.get(requestId) ?? 0) + 1);
                            workerBus.dispatchEvent(new MessageEvent('message', { data: message }));
                        } else {
                            try {
                                workerBus.dispatchEvent(new MessageEvent('message', { data: message }));
                            } finally {
                                leaveInFlight();
                            }
                        }
                    });
                },
                emitWorkerMessageError() {
                    workerBus.dispatchEvent(new MessageEvent('messageerror'));
                },
                terminate() {
                    terminated = true;
                    this.terminated = true;
                },
            });
            activePairedWorkers.add(hostWorker);
            return hostWorker;
        } finally {
            releaseSetup();
        }
    })();
    pendingPairedWorkerSetups.add(setup);
    void setup.finally(() => {
        pendingPairedWorkerSetups.delete(setup);
    });
    return setup;
}

describe('G-4 OPFS worker transport fault handling', () => {
    afterEach(async () => {
        await drainPairedWorkers();
        vi.unstubAllGlobals();
        vi.restoreAllMocks();
    });

    it('names a full store QuotaExceededError across the worker boundary, whichever name the engine gave it', async () => {
        for (const writeError of [
            () => new DOMException('The quota has been exceeded.', 'QuotaExceededError'),
            () => Object.assign(new Error('Persistent storage maximum size reached'), { name: 'NS_ERROR_DOM_QUOTA_REACHED' }),
        ]) {
            const worker = await createPairedOpfsWorker(new Map(), { writeError });
            const port = createWorkerStorePort(worker as unknown as Worker);
            await expect(port.writeAtomic('ocr-checkpoints/job/page-1.pdf', new Uint8Array([1]))).rejects.toMatchObject({
                name: 'QuotaExceededError',
            });
            worker.terminate();
        }
    });

    it('settles all outstanding requests and rejects future calls on main-side messageerror instead of hanging', async () => {
        const worker = new MockStoreWorker(() => null);
        const port = createWorkerStorePort(worker as unknown as Worker);

        const first = port.list('a');
        const second = port.read('b');
        worker.emitMessageError();

        await expect(withTimeout(first, 'first request after messageerror')).rejects.toMatchObject({ name: 'StoreTransportError' });
        await expect(withTimeout(second, 'second request after messageerror')).rejects.toMatchObject({ name: 'StoreTransportError' });
        expect(worker.terminated).toBe(true);
        const sentBefore = worker.sent.length;
        await expect(withTimeout(port.list('after-fault'), 'future call on broken port')).rejects.toMatchObject({
            name: 'StoreTransportError',
        });
        expect(worker.sent.length).toBe(sentBefore);
    });

    it('settles requests and marks port broken on worker-side messageerror and split reply postMessage failure', async () => {
        const backing = new Map<string, Uint8Array>();
        const worker1 = await createPairedOpfsWorker(backing);
        const port1 = createWorkerStorePort(worker1 as unknown as Worker);

        const pending1 = port1.list('documents');
        worker1.emitWorkerMessageError();
        await expect(withTimeout(pending1, 'worker messageerror settlement')).rejects.toMatchObject({ name: 'StoreTransportError' });
        await expect(withTimeout(port1.list('after-worker-messageerror'), 'future call after worker messageerror')).rejects.toMatchObject({
            name: 'StoreTransportError',
        });

        let failedOnce = false;
        const worker2 = await createPairedOpfsWorker(backing, {
            failReplyOn: (msg) => {
                if (!failedOnce && typeof msg === 'object' && msg !== null && 'result' in msg && Reflect.get(msg, 'result') === undefined) {
                    failedOnce = true;
                    return true;
                }
                return false;
            },
        });
        const port2 = createWorkerStorePort(worker2 as unknown as Worker);
        await expect(
            withTimeout(port2.writeAtomic('documents/doc1/manifest.json', new TextEncoder().encode('{"v":1}')), 'split reply fault'),
        ).rejects.toMatchObject({ name: 'StoreTransportError' });
        // The mutation executed before reply serialization failed: bytes are persisted, and future calls reject cleanly.
        expect(new TextDecoder().decode(backing.get('documents/doc1/manifest.json'))).toBe('{"v":1}');
        await expect(withTimeout(port2.read('documents/doc1/manifest.json'), 'future call after reply fault')).rejects.toMatchObject({
            name: 'StoreTransportError',
        });
    });

    it('reopens the durable store under lock and reads back the manifest after a failed mutation reply without retrying the mutation', async () => {
        const backing = new Map<string, Uint8Array>();
        const manifestWrites: string[] = [];
        let workerIndex = 0;
        let faultNextManifestReply = false;
        const createdWorkers: Array<{ terminated: boolean }> = [];

        const createLazyPairedWorker = () => {
            const index = ++workerIndex;
            let pendingManifestReplyId: number | null = null;
            const hostBus = new EventTarget();
            let inner: Awaited<ReturnType<typeof createPairedOpfsWorker>> | null = null;
            let terminated = false;
            const queued: unknown[] = [];
            const ready = createPairedOpfsWorker(backing, {
                onWriteAtomic: (path) => {
                    if (path.endsWith('/manifest.json')) {
                        manifestWrites.push(`${index}:${path}`);
                    }
                },
                failReplyOn: (msg) => {
                    if (
                        faultNextManifestReply &&
                        pendingManifestReplyId !== null &&
                        typeof msg === 'object' &&
                        msg !== null &&
                        Reflect.get(msg, 'id') === pendingManifestReplyId &&
                        'result' in msg
                    ) {
                        faultNextManifestReply = false;
                        return true;
                    }
                    return false;
                },
            }).then((paired) => {
                inner = paired;
                paired.addEventListener('message', (event) => {
                    if (!terminated) {
                        hostBus.dispatchEvent(new MessageEvent('message', { data: (event as MessageEvent).data }));
                    }
                });
                if (terminated) {
                    paired.terminate();
                    return;
                }
                for (const msg of queued.splice(0)) {
                    paired.postMessage(msg);
                }
            });
            void ready;
            const hostWorker = Object.assign(hostBus, {
                terminated: false,
                postMessage(message: unknown) {
                    if (terminated) {
                        return;
                    }
                    if (
                        faultNextManifestReply &&
                        typeof message === 'object' &&
                        message !== null &&
                        Reflect.get(message, 'op') === 'writeAtomic'
                    ) {
                        const args = Reflect.get(message, 'args') as [string, Uint8Array];
                        if (args[0].endsWith('/manifest.json')) {
                            pendingManifestReplyId = Reflect.get(message, 'id') as number;
                        }
                    }
                    if (inner) {
                        inner.postMessage(message);
                    } else {
                        queued.push(message);
                    }
                },
                terminate() {
                    terminated = true;
                    this.terminated = true;
                    inner?.terminate();
                },
            });
            createdWorkers.push(hostWorker);
            return hostWorker as unknown as Worker;
        };

        const { root } = createFakeOpfsRoot(backing);
        const activeLocks = new Set<string>();
        const observedReopenLocks: Array<{ op: string; held: boolean }> = [];
        const trackedCreateWorker = () => {
            const worker = createLazyPairedWorker();
            const idx = workerIndex;
            const origPost = worker.postMessage.bind(worker);
            worker.postMessage = (message: unknown) => {
                if (idx === 2 && typeof message === 'object' && message !== null) {
                    const op = Reflect.get(message, 'op');
                    if (op === 'probe' || op === 'read') {
                        observedReopenLocks.push({ op, held: activeLocks.has('evb-viewer:browser-store-reopen') });
                    }
                }
                origPost(message);
            };
            return worker;
        };
        vi.stubGlobal('Worker', MockStoreWorker);
        vi.stubGlobal('navigator', {
            storage: { getDirectory: async () => root },
            locks: {
                request: async (name: string, _optsOrCb: unknown, maybeCb?: (lock: object) => unknown) => {
                    const cb = typeof _optsOrCb === 'function' ? (_optsOrCb as (lock: object) => unknown) : maybeCb!;
                    activeLocks.add(name);
                    try {
                        return await cb({ name });
                    } finally {
                        activeLocks.delete(name);
                    }
                },
            },
        });
        const repo = new BrowserDocumentStore(trackedCreateWorker);
        const ref = await repo.createStoredDocument('fault.pdf', new TextEncoder().encode('rev-1'), {
            mimeType: 'application/pdf',
            kind: 'working',
        });
        const entry = await repo.requireEntry(ref);
        const token1 = repo.tokenOf(entry);
        const writesBefore = manifestWrites.length;

        faultNextManifestReply = true;
        await expect(
            withTimeout(
                repo.write(ref, new TextEncoder().encode('rev-2-committed-on-disk'), { expectedDocumentRevisionToken: token1 }),
                'mutation with failed reply',
                2_000,
            ),
        ).rejects.toMatchObject({ name: 'StoreTransportError' });

        // Mutation executed once on worker 1 and was NEVER retried on worker 2.
        expect(manifestWrites.length).toBe(writesBefore + 1);
        expect(createdWorkers.length).toBe(2);
        expect(createdWorkers[0]!.terminated).toBe(true);
        // Replacement worker probing and manifest readback ran while holding the named reopen lock.
        expect(observedReopenLocks.some((e) => e.op === 'probe' && e.held)).toBe(true);
        expect(observedReopenLocks.some((e) => e.op === 'read' && e.held)).toBe(true);
        expect(observedReopenLocks.every((e) => e.held)).toBe(true);
        // Locked store reopen + manifest readback recovered the committed revision from OPFS!
        expect(new TextDecoder().decode(await repo.read(ref))).toBe('rev-2-committed-on-disk');
        expect(repo.tokenOf(entry)).not.toBe(token1);
        // Next mutation succeeds cleanly on the replacement worker.
        await repo.write(ref, new TextEncoder().encode('rev-3-after-reopen'), { expectedDocumentRevisionToken: repo.tokenOf(entry) });
        expect(new TextDecoder().decode(await repo.read(ref))).toBe('rev-3-after-reopen');
        await repo.release(ref);
    });

    it('reopens cleanly and keeps the prior revision when a transport fault happens before manifest commit', async () => {
        const backing = new Map<string, Uint8Array>();
        let faultNextWriteAt = false;
        const createdWorkers: Array<{ terminated: boolean }> = [];
        const createLazyPairedWorker = () => {
            const hostBus = new EventTarget();
            let inner: Awaited<ReturnType<typeof createPairedOpfsWorker>> | null = null;
            let terminated = false;
            const queued: unknown[] = [];
            void createPairedOpfsWorker(backing).then((paired) => {
                inner = paired;
                paired.addEventListener('message', (event) => {
                    if (!terminated) {
                        hostBus.dispatchEvent(new MessageEvent('message', { data: (event as MessageEvent).data }));
                    }
                });
                if (terminated) {
                    paired.terminate();
                    return;
                }
                for (const msg of queued.splice(0)) {
                    paired.postMessage(msg);
                }
            });
            const hostWorker = Object.assign(hostBus, {
                terminated: false,
                postMessage(message: unknown) {
                    if (terminated) {
                        return;
                    }
                    if (faultNextWriteAt && typeof message === 'object' && message !== null && Reflect.get(message, 'op') === 'copyIn') {
                        faultNextWriteAt = false;
                        queueMicrotask(() => hostBus.dispatchEvent(new MessageEvent('messageerror')));
                        return;
                    }
                    if (inner) {
                        inner.postMessage(message);
                    } else {
                        queued.push(message);
                    }
                },
                terminate() {
                    terminated = true;
                    this.terminated = true;
                    inner?.terminate();
                },
            });
            createdWorkers.push(hostWorker);
            return hostWorker as unknown as Worker;
        };

        const { root } = createFakeOpfsRoot(backing);
        vi.stubGlobal('Worker', MockStoreWorker);
        vi.stubGlobal('navigator', {
            storage: { getDirectory: async () => root },
            locks: {
                request: async (_name: string, _optsOrCb: unknown, maybeCb?: (lock: object) => unknown) => {
                    const cb = typeof _optsOrCb === 'function' ? (_optsOrCb as (lock: object) => unknown) : maybeCb!;
                    return cb({ name: _name });
                },
            },
        });
        const repo = new BrowserDocumentStore(createLazyPairedWorker);
        const ref = await repo.createStoredDocument('uncommitted.pdf', new TextEncoder().encode('rev-1-intact'), {
            mimeType: 'application/pdf',
            kind: 'working',
        });
        const entry = await repo.requireEntry(ref);
        const token1 = repo.tokenOf(entry);

        faultNextWriteAt = true;
        await expect(
            withTimeout(
                repo.write(ref, new TextEncoder().encode('rev-2-never-committed'), { expectedDocumentRevisionToken: token1 }),
                'uncommitted mutation fault',
                2_000,
            ),
        ).rejects.toMatchObject({ name: 'StoreTransportError' });

        expect(createdWorkers.length).toBe(2);
        expect(createdWorkers[0]!.terminated).toBe(true);
        expect(repo.tokenOf(entry)).toBe(token1);
        expect(new TextDecoder().decode(await repo.read(ref))).toBe('rev-1-intact');
        await repo.release(ref);
    });

    it('preserves byteRevision epoch on unchanged reopen, advances it on changed reopen, and retries if a replacement worker faults during manifest readback', async () => {
        const backing = new Map<string, Uint8Array>();
        let workerIndex = 0;
        let faultNextManifestReply = false;
        let faultWorker2Read = true;
        let faultUncommittedCopyIn = false;
        const createdWorkers: Array<{ terminated: boolean }> = [];

        const createLazyPairedWorker = () => {
            const index = ++workerIndex;
            let pendingManifestReplyId: number | null = null;
            const hostBus = new EventTarget();
            let inner: Awaited<ReturnType<typeof createPairedOpfsWorker>> | null = null;
            let terminated = false;
            const queued: unknown[] = [];
            void createPairedOpfsWorker(backing, {
                failReplyOn: (msg) => {
                    if (
                        faultNextManifestReply &&
                        pendingManifestReplyId !== null &&
                        typeof msg === 'object' &&
                        msg !== null &&
                        Reflect.get(msg, 'id') === pendingManifestReplyId &&
                        'result' in msg
                    ) {
                        faultNextManifestReply = false;
                        return true;
                    }
                    return false;
                },
            }).then((paired) => {
                inner = paired;
                paired.addEventListener('message', (event) => {
                    if (!terminated) {
                        hostBus.dispatchEvent(new MessageEvent('message', { data: (event as MessageEvent).data }));
                    }
                });
                if (terminated) {
                    paired.terminate();
                    return;
                }
                for (const msg of queued.splice(0)) {
                    paired.postMessage(msg);
                }
            });
            const hostWorker = Object.assign(hostBus, {
                terminated: false,
                postMessage(message: unknown) {
                    if (terminated) {
                        return;
                    }
                    if (typeof message === 'object' && message !== null) {
                        const op = Reflect.get(message, 'op');
                        // Fault replacement worker #2 between probe() and manifest readback!
                        if (index === 2 && faultWorker2Read && op === 'read') {
                            faultWorker2Read = false;
                            queueMicrotask(() => hostBus.dispatchEvent(new MessageEvent('messageerror')));
                            return;
                        }
                        if (faultUncommittedCopyIn && op === 'copyIn') {
                            faultUncommittedCopyIn = false;
                            queueMicrotask(() => hostBus.dispatchEvent(new MessageEvent('messageerror')));
                            return;
                        }
                        if (faultNextManifestReply && op === 'writeAtomic') {
                            const args = Reflect.get(message, 'args') as [string, Uint8Array];
                            if (args[0].endsWith('/manifest.json')) {
                                pendingManifestReplyId = Reflect.get(message, 'id') as number;
                            }
                        }
                    }
                    if (inner) {
                        inner.postMessage(message);
                    } else {
                        queued.push(message);
                    }
                },
                terminate() {
                    terminated = true;
                    this.terminated = true;
                    inner?.terminate();
                },
            });
            createdWorkers.push(hostWorker);
            return hostWorker as unknown as Worker;
        };

        const { root } = createFakeOpfsRoot(backing);
        vi.stubGlobal('Worker', MockStoreWorker);
        vi.stubGlobal('navigator', {
            storage: { getDirectory: async () => root },
            locks: {
                request: async (_name: string, _optsOrCb: unknown, maybeCb?: (lock: object) => unknown) => {
                    const cb = typeof _optsOrCb === 'function' ? (_optsOrCb as (lock: object) => unknown) : maybeCb!;
                    return cb({ name: _name });
                },
            },
        });
        const repo = new BrowserDocumentStore(createLazyPairedWorker);
        const ref = await repo.createStoredDocument('epoch.pdf', new TextEncoder().encode('rev-1'), {
            mimeType: 'application/pdf',
            kind: 'working',
        });
        const entry = await repo.requireEntry(ref);
        // Advance byteRevision from 0 -> 1 before any fault.
        await repo.write(ref, new TextEncoder().encode('rev-2'), { expectedDocumentRevisionToken: repo.tokenOf(entry) });
        const readerBefore = await repo.readableRevision(ref);
        expect(readerBefore.byteRevision).toBe(1);

        // Uncommitted fault on worker 1 -> worker 2 passes probe() then faults on manifest read -> worker 3 succeeds!
        faultUncommittedCopyIn = true;
        await expect(
            withTimeout(
                repo.write(ref, new TextEncoder().encode('rev-3-aborted'), { expectedDocumentRevisionToken: readerBefore.token }),
                'uncommitted fault with worker 2 readback fault',
                2_000,
            ),
        ).rejects.toMatchObject({ name: 'StoreTransportError' });

        // Worker 3 recovered cleanly (worker 2 was NOT cached broken!) and preserved byteRevision === 1 for unchanged bytes.
        expect(createdWorkers.length).toBe(3);
        expect(createdWorkers[0]!.terminated).toBe(true);
        expect(createdWorkers[1]!.terminated).toBe(true);
        await expect(
            repo.assertDocumentRevisionCurrent(ref, readerBefore.token, {
                strict: true,
                expectedInstance: readerBefore.instance,
                expectedByteRevision: readerBefore.byteRevision!,
            }),
        ).resolves.toBeUndefined();

        // Now fault AFTER manifest commit on worker 3 -> worker 4 recovers committed bytes AND advances byteRevision so stale readers refuse!
        faultNextManifestReply = true;
        await expect(
            withTimeout(
                repo.write(ref, new TextEncoder().encode('rev-3-committed'), { expectedDocumentRevisionToken: readerBefore.token }),
                'committed fault advances byteRevision',
                2_000,
            ),
        ).rejects.toMatchObject({ name: 'StoreTransportError' });

        expect(createdWorkers.length).toBe(4);
        await expect(
            repo.assertDocumentRevisionCurrent(ref, readerBefore.token, {
                strict: true,
                expectedInstance: readerBefore.instance,
                expectedByteRevision: readerBefore.byteRevision!,
            }),
        ).rejects.toMatchObject({ code: 'STALE_REVISION' });
        const readerAfter = await repo.readableRevision(ref);
        expect(readerAfter.byteRevision).toBeGreaterThan(readerBefore.byteRevision!);
        expect(new TextDecoder().decode(await repo.read(ref))).toBe('rev-3-committed');
        await repo.release(ref);
    });

    it('drains an in-flight OPFS page rewrite before manifest recovery removes its uncommitted output', async () => {
        const backing = new Map<string, Uint8Array>();
        const lockedOutputs = new Set<string>();
        let worker1Bus: EventTarget | null = null;
        const createdWorkers: Array<{ terminated: boolean }> = [];

        const createLazyPairedWorker = () => {
            const hostBus = new EventTarget();
            worker1Bus ??= hostBus;
            let inner: Awaited<ReturnType<typeof createPairedOpfsWorker>> | null = null;
            let terminated = false;
            const queued: unknown[] = [];
            void createPairedOpfsWorker(backing).then((paired) => {
                inner = paired;
                paired.addEventListener('message', (event) => {
                    if (!terminated) {
                        hostBus.dispatchEvent(new MessageEvent('message', { data: (event as MessageEvent).data }));
                    }
                });
                if (terminated) {
                    paired.terminate();
                    return;
                }
                for (const msg of queued.splice(0)) {
                    paired.postMessage(msg);
                }
            });
            const hostWorker = Object.assign(hostBus, {
                terminated: false,
                postMessage(message: unknown) {
                    if (terminated) {
                        return;
                    }
                    // Simulate OPFS NoModificationAllowedError if recovery tries to remove an output still held by pageOps worker.
                    if (typeof message === 'object' && message !== null && Reflect.get(message, 'op') === 'remove') {
                        const target = (Reflect.get(message, 'args') as [string])[0];
                        if (lockedOutputs.has(target)) {
                            const id = Reflect.get(message, 'id') as number;
                            queueMicrotask(() =>
                                hostBus.dispatchEvent(
                                    new MessageEvent('message', {
                                        data: { id, error: { name: 'NoModificationAllowedError', message: `Locked: ${target}` } },
                                    }),
                                ),
                            );
                            return;
                        }
                    }
                    if (inner) {
                        inner.postMessage(message);
                    } else {
                        queued.push(message);
                    }
                },
                terminate() {
                    terminated = true;
                    this.terminated = true;
                    inner?.terminate();
                },
            });
            createdWorkers.push(hostWorker);
            return hostWorker as unknown as Worker;
        };

        const { root } = createFakeOpfsRoot(backing);
        vi.stubGlobal('Worker', MockStoreWorker);
        vi.stubGlobal('navigator', {
            storage: { getDirectory: async () => root },
            locks: {
                request: async (_name: string, _optsOrCb: unknown, maybeCb?: (lock: object) => unknown) => {
                    const cb = typeof _optsOrCb === 'function' ? (_optsOrCb as (lock: object) => unknown) : maybeCb!;
                    return cb({ name: _name });
                },
            },
        });
        const repo = new BrowserDocumentStore(createLazyPairedWorker);
        const ref = await repo.createStoredDocument('rewrite-race.pdf', new TextEncoder().encode('rev-1'), {
            mimeType: 'application/pdf',
            kind: 'working',
        });
        const entry = await repo.requireEntry(ref);
        const token1 = repo.tokenOf(entry);

        let writerStarted!: () => void;
        let releaseWriter!: () => void;
        const started = new Promise<void>((r) => {
            writerStarted = r;
        });
        const release = new Promise<void>((r) => {
            releaseWriter = r;
        });

        const rewritePromise = repo.rewrite(ref, token1, async (_source, output) => {
            expect(output).not.toBeNull();
            backing.set(output!, new TextEncoder().encode('partial uncommitted output'));
            lockedOutputs.add(output!);
            writerStarted();
            await release;
            lockedOutputs.delete(output!);
            return undefined;
        });

        await started;
        // Transport fault hits worker 1 while the external pageOps worker still holds `output` locked!
        worker1Bus!.dispatchEvent(new MessageEvent('messageerror'));
        // Yield microtasks so recovery queues behind the in-flight rewrite, then release the external writer's sync handle.
        await Promise.resolve();
        await Promise.resolve();
        releaseWriter();

        await expect(withTimeout(rewritePromise, 'in-flight rewrite after fault', 2_000)).rejects.toMatchObject({
            name: 'StoreTransportError',
        });
        expect(createdWorkers.length).toBe(2);
        // Recovery waited for the rewrite to finish, cleaned up the uncommitted output, and rebound the entry to worker 2.
        expect(new TextDecoder().decode(await repo.read(ref))).toBe('rev-1');
        await repo.write(ref, new TextEncoder().encode('rev-2-after-drain'), { expectedDocumentRevisionToken: repo.tokenOf(entry) });
        expect(new TextDecoder().decode(await repo.read(ref))).toBe('rev-2-after-drain');
        await repo.release(ref);
    });

    it('recovers without deadlock during writeStream, retries a replacement worker that faults during probe, and preserves live Undo retention', async () => {
        const backing = new Map<string, Uint8Array>();
        let workerIndex = 0;
        let faultStreamWriteAt = false;
        let faultWorker2Probe = true;
        const createdWorkers: Array<{ terminated: boolean }> = [];

        const createLazyPairedWorker = () => {
            const index = ++workerIndex;
            const hostBus = new EventTarget();
            let inner: Awaited<ReturnType<typeof createPairedOpfsWorker>> | null = null;
            let terminated = false;
            const queued: unknown[] = [];
            void createPairedOpfsWorker(backing).then((paired) => {
                inner = paired;
                paired.addEventListener('message', (event) => {
                    if (!terminated) {
                        hostBus.dispatchEvent(new MessageEvent('message', { data: (event as MessageEvent).data }));
                    }
                });
                if (terminated) {
                    paired.terminate();
                    return;
                }
                for (const msg of queued.splice(0)) {
                    paired.postMessage(msg);
                }
            });
            const hostWorker = Object.assign(hostBus, {
                terminated: false,
                postMessage(message: unknown) {
                    if (terminated) {
                        return;
                    }
                    if (typeof message === 'object' && message !== null) {
                        const op = Reflect.get(message, 'op');
                        if (index === 2 && faultWorker2Probe && op === 'probe') {
                            faultWorker2Probe = false;
                            queueMicrotask(() => hostBus.dispatchEvent(new MessageEvent('messageerror')));
                            return;
                        }
                        if (faultStreamWriteAt && op === 'writeAt') {
                            faultStreamWriteAt = false;
                            queueMicrotask(() => hostBus.dispatchEvent(new MessageEvent('messageerror')));
                            return;
                        }
                    }
                    if (inner) {
                        inner.postMessage(message);
                    } else {
                        queued.push(message);
                    }
                },
                terminate() {
                    terminated = true;
                    this.terminated = true;
                    inner?.terminate();
                },
            });
            createdWorkers.push(hostWorker);
            return hostWorker as unknown as Worker;
        };

        const { root } = createFakeOpfsRoot(backing);
        vi.stubGlobal('Worker', MockStoreWorker);
        vi.stubGlobal('navigator', {
            storage: { getDirectory: async () => root },
            locks: {
                request: async (_name: string, _optsOrCb: unknown, maybeCb?: (lock: object) => unknown) => {
                    const cb = typeof _optsOrCb === 'function' ? (_optsOrCb as (lock: object) => unknown) : maybeCb!;
                    return cb({ name: _name });
                },
            },
        });
        const repo = new BrowserDocumentStore(createLazyPairedWorker);
        const ref = await repo.createStoredDocument('stream-undo.pdf', new TextEncoder().encode('rev-1'), {
            mimeType: 'application/pdf',
            kind: 'working',
        });
        const entry = await repo.requireEntry(ref);
        const token1 = repo.tokenOf(entry);
        await repo.write(ref, new TextEncoder().encode('rev-2'), { expectedDocumentRevisionToken: token1 });
        const token2 = repo.tokenOf(entry);
        await repo.retainRevisions(ref, [token1, token2]);
        await repo.write(ref, new TextEncoder().encode('rev-3'), { expectedDocumentRevisionToken: token2 });
        const token3 = repo.tokenOf(entry);
        await repo.retainRevisions(ref, [token1, token2, token3]);

        // Start a writeStream and inject a transport fault mid-stream (plus worker #2 faulting during probe!).
        const stream = await repo.writeStream(ref);
        faultStreamWriteAt = true;
        await stream.write(new TextEncoder().encode('streamed-chunk'));
        await expect(withTimeout(stream.close(), 'writeStream fault without deadlock', 2_000)).rejects.toMatchObject({
            name: 'StoreTransportError',
        });

        // Worker #2 faulted during probe -> recovery retried and succeeded on Worker #3!
        expect(createdWorkers.length).toBe(3);
        expect(createdWorkers[0]!.terminated).toBe(true);
        expect(createdWorkers[1]!.terminated).toBe(true);
        expect(new TextDecoder().decode(await repo.read(ref))).toBe('rev-3');

        // Both consecutive Undos succeed because the live retained set was restored on the reopened directory!
        await repo.restoreRevision(ref, token2, repo.tokenOf(entry));
        expect(new TextDecoder().decode(await repo.read(ref))).toBe('rev-2');
        await repo.restoreRevision(ref, token1, repo.tokenOf(entry));
        expect(new TextDecoder().decode(await repo.read(ref))).toBe('rev-1');
        await repo.release(ref);
    });

    it('rebinds a dirty document if the worker faults while hold() awaits checkpoint naming, and heals transient NoModificationAllowedError on reopen', async () => {
        const backing = new Map<string, Uint8Array>();
        let workerIndex = 0;
        let worker1Bus: EventTarget | null = null;
        let worker2OpenFailCount = 4; // Fails all 3 retries during reopen, then succeeds on subsequent read!
        const createdWorkers: Array<{ terminated: boolean }> = [];

        const createLazyPairedWorker = () => {
            const index = ++workerIndex;
            const hostBus = new EventTarget();
            if (index === 1) {
                worker1Bus = hostBus;
            }
            let inner: Awaited<ReturnType<typeof createPairedOpfsWorker>> | null = null;
            let terminated = false;
            const queued: unknown[] = [];
            void createPairedOpfsWorker(backing).then((paired) => {
                inner = paired;
                paired.addEventListener('message', (event) => {
                    if (!terminated) {
                        hostBus.dispatchEvent(new MessageEvent('message', { data: (event as MessageEvent).data }));
                    }
                });
                if (terminated) {
                    paired.terminate();
                    return;
                }
                for (const msg of queued.splice(0)) {
                    paired.postMessage(msg);
                }
            });
            const hostWorker = Object.assign(hostBus, {
                terminated: false,
                postMessage(message: unknown) {
                    if (terminated) {
                        return;
                    }
                    if (
                        index === 2 &&
                        worker2OpenFailCount > 0 &&
                        typeof message === 'object' &&
                        message !== null &&
                        Reflect.get(message, 'op') === 'open'
                    ) {
                        worker2OpenFailCount -= 1;
                        const id = Reflect.get(message, 'id') as number;
                        queueMicrotask(() => {
                            if (!terminated) {
                                hostBus.dispatchEvent(
                                    new MessageEvent('message', {
                                        data: { id, error: { name: 'NoModificationAllowedError', message: 'Sync handle still closing' } },
                                    }),
                                );
                            }
                        });
                        return;
                    }
                    if (inner) {
                        inner.postMessage(message);
                    } else {
                        queued.push(message);
                    }
                },
                terminate() {
                    terminated = true;
                    this.terminated = true;
                    inner?.terminate();
                },
            });
            createdWorkers.push(hostWorker);
            return hostWorker as unknown as Worker;
        };

        const { root } = createFakeOpfsRoot(backing);
        vi.stubGlobal('Worker', MockStoreWorker);
        vi.stubGlobal('navigator', {
            storage: { getDirectory: async () => root },
            locks: {
                request: async (_name: string, _optsOrCb: unknown, maybeCb?: (lock: object) => unknown) => {
                    const cb = typeof _optsOrCb === 'function' ? (_optsOrCb as (lock: object) => unknown) : maybeCb!;
                    return cb({ name: _name });
                },
            },
        });
        const repo = new BrowserDocumentStore(createLazyPairedWorker);
        let faultedDuringNaming = false;
        repo.onDirectoryEdited = async () => {
            if (!faultedDuringNaming) {
                faultedDuringNaming = true;
                worker1Bus!.dispatchEvent(new MessageEvent('messageerror'));
                await Promise.resolve();
                await Promise.resolve();
            }
            return true;
        };

        // Creating a dirty working document awaits onDirectoryEdited inside hold(); worker 1 faults mid-hold,
        // and worker 2 transiently rejects open with NoModificationAllowedError during reopen.
        const ref = await repo.createStoredDocument('dirty-hold.pdf', new TextEncoder().encode('dirty-bytes'), {
            mimeType: 'application/pdf',
            kind: 'working',
        });
        expect(createdWorkers.length).toBe(2);
        expect(createdWorkers[0]!.terminated).toBe(true);
        // Subsequent read transparently rebinds the entry onto worker 2 and reads the committed bytes!
        expect(new TextDecoder().decode(await repo.read(ref))).toBe('dirty-bytes');
        await repo.release(ref);
    });

    it('rejects a stale memory-backed rewrite when an edit and Undo run while the rewrite is in flight', async () => {
        vi.stubGlobal('Worker', undefined);
        const repo = new BrowserDocumentStore();
        const ref = await repo.createStoredDocument('mem-rewrite.pdf', new TextEncoder().encode('rev-1'), {
            mimeType: 'application/pdf',
            kind: 'working',
        });
        const entry = await repo.requireEntry(ref);
        const token1 = repo.tokenOf(entry);
        await repo.retainRevisions(ref, [token1]);

        await expect(
            repo.rewrite(ref, token1, async () => {
                // Intervening edit + Undo restores token1 while advancing byteRevision!
                await repo.write(ref, new TextEncoder().encode('rev-2'), { expectedDocumentRevisionToken: token1 });
                await repo.restoreRevision(ref, token1, repo.tokenOf(entry));
                expect(repo.tokenOf(entry)).toBe(token1);
                return new TextEncoder().encode('stale-rewrite-output');
            }),
        ).rejects.toMatchObject({ code: 'STALE_REVISION' });

        expect(new TextDecoder().decode(await repo.read(ref))).toBe('rev-1');
        await repo.release(ref);
    });

    it('keeps memory-store openStoreFileBlob pinned to the opened entry after writeAtomic replaces the path', async () => {
        const port = createMemoryStorePort();
        await port.writeAtomic('documents/doc/r1.pdf', new TextEncoder().encode('original'));
        const opened = await port.open('documents/doc/r1.pdf');
        await port.writeAtomic('documents/doc/r1.pdf', new TextEncoder().encode('replaced'));
        const blob = await openStoreFileBlob(opened);
        expect(blob).not.toBeNull();
        expect(await blob!.text()).toBe('original');
        await opened.close();
    });

    it('preserves committed Undo history archived after retainRevisions([]) and retries durable recovery after a failed replacement probe', async () => {
        const backing = new Map<string, Uint8Array>();
        let workerIndex = 0;
        let worker1Bus: EventTarget | null = null;
        let rejectWorker2ProbeWithQuota = true;

        const createLazyPairedWorker = () => {
            const index = ++workerIndex;
            const hostBus = new EventTarget();
            if (index === 1) {
                worker1Bus = hostBus;
            }
            let inner: Awaited<ReturnType<typeof createPairedOpfsWorker>> | null = null;
            let terminated = false;
            const queued: unknown[] = [];
            void createPairedOpfsWorker(backing).then((paired) => {
                inner = paired;
                paired.addEventListener('message', (event) => {
                    if (!terminated) {
                        hostBus.dispatchEvent(new MessageEvent('message', { data: (event as MessageEvent).data }));
                    }
                });
                if (terminated) {
                    paired.terminate();
                    return;
                }
                for (const msg of queued.splice(0)) {
                    paired.postMessage(msg);
                }
            });
            return Object.assign(hostBus, {
                terminated: false,
                postMessage(message: unknown) {
                    if (terminated) {
                        return;
                    }
                    if (
                        index === 2 &&
                        rejectWorker2ProbeWithQuota &&
                        typeof message === 'object' &&
                        message !== null &&
                        Reflect.get(message, 'op') === 'probe'
                    ) {
                        rejectWorker2ProbeWithQuota = false;
                        const id = Reflect.get(message, 'id') as number;
                        queueMicrotask(() => {
                            if (!terminated) {
                                hostBus.dispatchEvent(
                                    new MessageEvent('message', {
                                        data: { id, error: { name: 'QuotaExceededError', message: 'Temporary quota failure' } },
                                    }),
                                );
                            }
                        });
                        return;
                    }
                    if (inner) {
                        inner.postMessage(message);
                    } else {
                        queued.push(message);
                    }
                },
                terminate() {
                    terminated = true;
                    this.terminated = true;
                    inner?.terminate();
                },
            }) as unknown as Worker;
        };

        const { root } = createFakeOpfsRoot(backing);
        vi.stubGlobal('Worker', MockStoreWorker);
        vi.stubGlobal('navigator', {
            storage: { getDirectory: async () => root },
            locks: {
                request: async (_name: string, _optsOrCb: unknown, maybeCb?: (lock: object) => unknown) => {
                    const cb = typeof _optsOrCb === 'function' ? (_optsOrCb as (lock: object) => unknown) : maybeCb!;
                    return cb({ name: _name });
                },
            },
        });
        const repo = new BrowserDocumentStore(createLazyPairedWorker);
        const ref = await repo.createStoredDocument('empty-retain.pdf', new TextEncoder().encode('rev-1'), {
            mimeType: 'application/pdf',
            kind: 'working',
        });
        const entry = await repo.requireEntry(ref);
        const token1 = repo.tokenOf(entry);
        await repo.retainRevisions(ref, []);
        await repo.write(ref, new TextEncoder().encode('rev-2'), { expectedDocumentRevisionToken: token1 });

        // Fault worker #1; worker #2's probe fails with QuotaExceededError (durable unavailable transiently),
        // then subsequent read triggers a fresh durable probe on worker #3 and rebinds without pruning rev-1!
        worker1Bus!.dispatchEvent(new MessageEvent('messageerror'));
        await Promise.resolve();
        await Promise.resolve();

        expect(new TextDecoder().decode(await repo.read(ref))).toBe('rev-2');
        expect(workerIndex).toBe(3);
        await repo.restoreRevision(ref, token1, repo.tokenOf(entry));
        expect(new TextDecoder().decode(await repo.read(ref))).toBe('rev-1');
        await repo.release(ref);
    });

    it('slices the OPFS File directly in publishSourceBlob without copying bytes through worker readAt RPCs', async () => {
        const backing = new Map<string, Uint8Array>();
        const worker = await createPairedOpfsWorker(backing);
        const port = createWorkerStorePort(worker as unknown as Worker);
        const payload = new TextEncoder().encode('%PDF-1.7 direct OPFS slice payload plus trailing bytes');
        const file = await port.open('documents/direct-slice/r1.pdf');
        await file.writeAt(0, payload);
        await file.flush();

        const readAtSpy = vi.spyOn(file, 'readAt');
        const prefixLength = '%PDF-1.7 direct OPFS slice payload'.length;
        const blob = await publishSourceBlob(
            {
                path: 'documents/direct-slice/r1.pdf',
                length: prefixLength,
                file,
            },
            'application/pdf',
        );

        expect(readAtSpy).not.toHaveBeenCalled();
        expect(blob.type).toBe('application/pdf');
        expect(blob.size).toBe(prefixLength);
        // Download Blob must remain readable independently even if the live OPFS file is overwritten or deleted right after Save.
        await file.writeAt(0, new TextEncoder().encode('OVERWRITTEN BY LATER EDIT'));
        await file.close();
        await port.remove('documents/direct-slice');
        expect(new TextDecoder().decode(new Uint8Array(await blob.arrayBuffer()))).toBe('%PDF-1.7 direct OPFS slice payload');
    });
});

describe('OPFS worker import copy', () => {
    afterEach(async () => {
        await drainPairedWorkers();
        vi.unstubAllGlobals();
        vi.restoreAllMocks();
    });

    it('hashes an imported Blob in the worker as it copies it in, so the import reads nothing back', async () => {
        const backing = new Map<string, Uint8Array>();
        const worker = await createPairedOpfsWorker(backing);
        const ops: string[] = [];
        const post = worker.postMessage.bind(worker);
        worker.postMessage = (message: unknown) => {
            ops.push(String(Reflect.get(message as object, 'op')));
            post(message);
        };
        const port = createWorkerStorePort(worker as unknown as Worker);
        const bytes = Uint8Array.from({ length: 3 * 64 * 1024 + 5 }, (_, index) => (index * 7) % 251);
        const publication = { witness: async () => null, source: async () => '', publish: async () => ({ status: 'conflict' as const }) };
        const doc = await createDocument({ port, publication }, { ext: 'pdf', source: new Blob([bytes]), imported: true });

        expect(doc.state().current?.witness).toBe(
            await contentWitness(bytes.byteLength, async (offset, length) => bytes.subarray(offset, offset + length)),
        );
        expect(ops).toContain('copyIn');
        expect(ops).not.toContain('witness');
        expect(backing.get(`documents/${doc.id}/r1.pdf`)).toEqual(bytes);
        // A copy nobody asked to name hashes nothing.
        expect(await port.copyIn(new Blob([bytes]), 'unnamed/r1.pdf')).toBeUndefined();
        await doc.close();
    });
});
