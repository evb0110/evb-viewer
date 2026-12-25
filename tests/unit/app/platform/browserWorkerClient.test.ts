import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { BrowserWorkerClient, BrowserWorkerRequestOwner, BrowserWorkerResetError } from '@app/platform/browser-api/browserWorkerClient';

interface IPendingTestRequest {
    reject: (error: Error) => void;
    timeoutTimer?: ReturnType<typeof setTimeout> | null;
}

class FakeWorker extends EventTarget implements Worker {
    public static terminateCount = 0;
    public readonly name: string;

    public constructor(name = '') {
        super();
        this.name = name;
    }

    public onerror: ((this: AbstractWorker, event: ErrorEvent) => unknown) | null = null;
    public onmessage: ((this: Worker, event: MessageEvent) => unknown) | null = null;
    public onmessageerror: ((this: Worker, event: MessageEvent) => unknown) | null = null;

    public readonly messageHandlers: Array<(event: MessageEvent<unknown>) => void> = [];

    public override addEventListener(
        type: string,
        listener: EventListenerOrEventListenerObject | null,
        options?: boolean | AddEventListenerOptions,
    ) {
        if (type === 'message' && typeof listener === 'function') {
            this.messageHandlers.push(listener as (event: MessageEvent<unknown>) => void);
        }
        super.addEventListener(type, listener, options);
    }

    public terminate() {
        FakeWorker.terminateCount += 1;
    }

    public postMessage(_message: unknown, _options?: StructuredSerializeOptions | Transferable[]) {}
}

function createWorkerClient() {
    return new BrowserWorkerClient<IPendingTestRequest>({
        idleTtlMs: 15_000,
        requestTimeoutMs: 1_000,
        createWorker: () => new FakeWorker(),
        createError: (event) => new Error(event.message),
        handleMessage: () => {},
    });
}

describe('BrowserWorkerClient', () => {
    beforeEach(() => {
        vi.useFakeTimers();
        FakeWorker.terminateCount = 0;
    });

    afterEach(() => {
        vi.unstubAllGlobals();
        vi.useRealTimers();
    });

    it('settles every pending request once and clears request timers when the worker resets', () => {
        const client = createWorkerClient();
        client.getWorker();
        const firstReject = vi.fn();
        const secondReject = vi.fn();
        const firstRequest: IPendingTestRequest = { reject: firstReject };
        const secondRequest: IPendingTestRequest = { reject: secondReject };

        client.registerPendingRequest(1, firstRequest, () => new Error('first timed out'));
        client.registerPendingRequest(2, secondRequest, () => new Error('second timed out'));

        client.resetWorker();
        client.resetWorker(new Error('a later reset must not settle old requests'));

        expect(firstReject).toHaveBeenCalledOnce();
        expect(secondReject).toHaveBeenCalledOnce();
        expect(firstReject).toHaveBeenCalledWith(expect.any(BrowserWorkerResetError));
        expect(secondReject).toHaveBeenCalledWith(firstReject.mock.calls[0]?.[0]);
        expect(firstRequest.timeoutTimer).toBeNull();
        expect(secondRequest.timeoutTimer).toBeNull();
        expect(client.pendingRequests.size).toBe(0);
        expect(FakeWorker.terminateCount).toBe(1);
        expect(vi.getTimerCount()).toBe(0);
    });

    it('ignores a message callback from an obsolete worker generation', () => {
        const handleMessage = vi.fn();
        const client = new BrowserWorkerClient<IPendingTestRequest>({
            idleTtlMs: 15_000,
            createWorker: () => new FakeWorker(),
            createError: (event) => new Error(event.message),
            handleMessage,
        });
        const firstWorker = client.getWorker();
        if (!(firstWorker instanceof FakeWorker)) {
            throw new Error('Expected a fake worker');
        }
        const obsoleteMessageHandler = firstWorker.messageHandlers[0];
        client.resetWorker();
        const currentWorker = client.getWorker();
        if (!(currentWorker instanceof FakeWorker)) {
            throw new Error('Expected a fake worker');
        }
        const currentReject = vi.fn();
        client.registerPendingRequest(1, { reject: currentReject }, () => new Error('timed out'));

        obsoleteMessageHandler?.(new MessageEvent('message', { data: { id: 1 } }));
        expect(handleMessage).not.toHaveBeenCalled();

        currentWorker.dispatchEvent(new MessageEvent('message', { data: { id: 1 } }));
        expect(handleMessage).toHaveBeenCalledOnce();

        client.cancelPendingRequest(1, new Error('cleanup'));
    });
});

describe('BrowserWorkerRequestOwner', () => {
    beforeEach(() => {
        vi.useFakeTimers();
        FakeWorker.terminateCount = 0;
    });

    afterEach(() => {
        vi.clearAllTimers();
        vi.useRealTimers();
    });

    it('reuses a running idle worker before starting a new one', async () => {
        const started: FakeWorker[] = [];
        const owner = new BrowserWorkerRequestOwner(
            () =>
                new BrowserWorkerClient<IPendingTestRequest>({
                    idleTtlMs: 60_000,
                    createWorker: () => {
                        const worker = new FakeWorker(`w${started.length}`);
                        started.push(worker);
                        return worker;
                    },
                    createError: (event) => new Error(event.message),
                    handleMessage: () => {},
                }),
            2,
        );

        const firstWorker = await owner.run(1, async (client) => (client.getWorker() as FakeWorker).name);
        expect(firstWorker).toBe('w0');

        const releaseFirst = Promise.withResolvers<void>();
        let reusedWorker = '';
        const running = owner.run(2, async (client) => {
            reusedWorker = (client.getWorker() as FakeWorker).name;
            await releaseFirst.promise;
        });
        const concurrentWorker = await owner.run(3, async (client) => (client.getWorker() as FakeWorker).name);
        releaseFirst.resolve();
        await running;

        expect(reusedWorker).toBe('w0');
        expect(concurrentWorker).toBe('w1');
        expect(started).toHaveLength(2);
    });

    it('routes requests with an affinityKey to the idle worker that last served that key', async () => {
        const workers: FakeWorker[] = [];
        const owner = new BrowserWorkerRequestOwner(
            () =>
                new BrowserWorkerClient<IPendingTestRequest>({
                    idleTtlMs: 60_000,
                    createWorker: () => {
                        const worker = new FakeWorker(`w${workers.length}`);
                        workers.push(worker);
                        return worker;
                    },
                    createError: (event) => new Error(event.message),
                    handleMessage: () => {},
                }),
            2,
        );

        const releaseA = Promise.withResolvers<void>();
        const releaseB = Promise.withResolvers<void>();
        let workerA = '';
        let workerB = '';
        const runA = owner.run(
            1,
            async (client) => {
                workerA = (client.getWorker() as FakeWorker).name;
                await releaseA.promise;
            },
            { affinityKey: 'doc-a' },
        );
        const runB = owner.run(
            2,
            async (client) => {
                workerB = (client.getWorker() as FakeWorker).name;
                await releaseB.promise;
            },
            { affinityKey: 'doc-b' },
        );
        await Promise.resolve();
        releaseA.resolve();
        releaseB.resolve();
        await Promise.all([runA, runB]);

        expect(workerA).not.toBe(workerB);
        const followB = await owner.run(3, async (client) => (client.getWorker() as FakeWorker).name, { affinityKey: 'doc-b' });
        const followA = await owner.run(4, async (client) => (client.getWorker() as FakeWorker).name, { affinityKey: 'doc-a' });
        expect(followB).toBe(workerB);
        expect(followA).toBe(workerA);
    });

    it('rejects a hard-canceled pre-post request immediately, unblocks waiting siblings, and prevents late posts', async () => {
        const posted: Array<{ id: number; label: string }> = [];
        class RecordingWorker extends FakeWorker {
            public override postMessage(message: unknown) {
                posted.push(message as { id: number; label: string });
            }
        }
        const owner = new BrowserWorkerRequestOwner(
            () =>
                new BrowserWorkerClient<IPendingTestRequest>({
                    idleTtlMs: 60_000,
                    createWorker: () => new RecordingWorker(),
                    createError: (event) => new Error(event.message),
                    handleMessage: () => {},
                }),
            1,
        );

        const heldYield = Promise.withResolvers<void>();
        let aEntered = false;
        let aAdmittedAfterYield: boolean | null = null;
        const requestA = owner.run(1, async (client, isAdmitted) => {
            aEntered = true;
            await heldYield.promise;
            aAdmittedAfterYield = isAdmitted();
            if (!aAdmittedAfterYield) {
                return 'stale-a';
            }
            const worker = client.getWorker();
            client.registerPendingRequest(1, { reject: () => {} }, () => new Error('timeout'));
            worker.postMessage({ id: 1, label: 'A' });
            return 'posted-a';
        });

        let bStarted = false;
        const requestB = owner.run(2, async (client) => {
            bStarted = true;
            const worker = client.getWorker();
            worker.postMessage({ id: 2, label: 'B' });
            return 'sibling-ok';
        });

        expect(aEntered).toBe(true);
        expect(bStarted).toBe(false);

        owner.cancel(1, new Error('hard canceled during yield'));
        await expect(requestA).rejects.toThrow('hard canceled during yield');
        await expect(requestB).resolves.toBe('sibling-ok');
        expect(bStarted).toBe(true);
        expect(posted).toEqual([{ id: 2, label: 'B' }]);

        heldYield.resolve();
        await Promise.resolve();
        await Promise.resolve();
        expect(aAdmittedAfterYield).toBe(false);
        expect(posted).toEqual([{ id: 2, label: 'B' }]);
    });

    it('terminates the worker on hard cancel of an already-posted request and unblocks waiting siblings', async () => {
        const started: FakeWorker[] = [];
        const owner = new BrowserWorkerRequestOwner(
            () =>
                new BrowserWorkerClient<IPendingTestRequest>({
                    idleTtlMs: 60_000,
                    createWorker: () => {
                        const worker = new FakeWorker();
                        started.push(worker);
                        return worker;
                    },
                    createError: (event) => new Error(event.message),
                    handleMessage: () => {},
                }),
            1,
        );

        const requestA = owner.run(1, (client) => {
            client.getWorker();
            return new Promise<string>((_resolve, reject) => {
                client.registerPendingRequest(1, { reject }, () => new Error('timeout'));
            });
        });

        let bWorker: FakeWorker | null = null;
        const requestB = owner.run(2, async (client) => {
            bWorker = client.getWorker() as FakeWorker;
            return 'b-ok';
        });

        expect(started).toHaveLength(1);
        owner.cancel(1, new Error('hard cancel in-flight'));
        await expect(requestA).rejects.toThrow('hard cancel in-flight');
        await expect(requestB).resolves.toBe('b-ok');
        expect(FakeWorker.terminateCount).toBe(1);
        expect(started).toHaveLength(2);
        expect(bWorker).toBe(started[1]);
    });
});
