import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import {
    BrowserWorkerBudget,
    BrowserWorkerClient,
    BrowserWorkerRequestOwner,
    BrowserWorkerResetError,
    resolveBrowserPageLanes,
} from '@app/platform/browser-api/browserWorkerClient';
import {
    canRunThreadedScanCleanupEngine,
    isSixtyFourBitBrowser,
    resolveScanCleanupEngineThreads,
    runWithScanCleanupEngineFailover,
} from '@app/platform/browser-api/scanCleanupEngineVariant';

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

describe('BrowserWorkerRequestOwner admission by worker key', () => {
    beforeEach(() => {
        FakeWorker.terminateCount = 0;
    });

    function createOwner(slots: number, budget?: BrowserWorkerBudget) {
        const started: string[] = [];
        const owner = new BrowserWorkerRequestOwner(
            () =>
                new BrowserWorkerClient<IPendingTestRequest>({
                    idleTtlMs: 60_000,
                    ...(budget ? { budget } : {}),
                    createWorker: (key) => {
                        started.push(key ?? '');
                        return new FakeWorker(key);
                    },
                    createError: (event) => new Error(event.message),
                    handleMessage: () => {},
                }),
            slots,
            budget,
        );
        let nextId = 1;
        /** Runs a request until `finish` is called, reporting the worker it ran on. */
        const hold = (key?: string, budgetReserve = 0) => {
            let finish!: () => void;
            const finished = new Promise<void>((resolve) => void (finish = resolve));
            let ranOn!: (name: string) => void;
            const worker = new Promise<string>((resolve) => void (ranOn = resolve));
            const done = owner.run(
                nextId++,
                async (client, _isAdmitted, workerKey) => {
                    ranOn((client.getWorker(workerKey) as FakeWorker).name);
                    await finished;
                },
                {
                    ...(key === undefined ? {} : { workerKey: () => key }),
                    budgetReserve,
                },
            );
            return {
                worker,
                finish: async () => {
                    finish();
                    await done;
                },
            };
        };
        return {
            owner,
            started,
            hold,
        };
    }

    it('reuses a worker of the wanted key, then starts one on an empty slot, then replaces an idle one', async () => {
        const { started, hold } = createOwner(3);
        const first = hold('threads-6');
        expect(await first.worker).toBe('threads-6');
        await first.finish();

        const batch = hold('threads-2');
        // The idle threads-6 worker is kept; an empty slot takes the new key.
        expect(await batch.worker).toBe('threads-2');
        const preview = hold('threads-6');
        expect(await preview.worker).toBe('threads-6');
        expect(started).toEqual(['threads-6', 'threads-2']);
        await preview.finish();

        const lone = hold('threads-1');
        expect(await lone.worker).toBe('threads-1');
        const other = hold('threads-3');
        // Every slot has a worker; the idle one of another key is replaced.
        expect(await other.worker).toBe('threads-3');
        expect(started).toEqual(['threads-6', 'threads-2', 'threads-1', 'threads-3']);
        expect(FakeWorker.terminateCount).toBe(1);
        await Promise.all([batch.finish(), lone.finish(), other.finish()]);
    });

    it('runs a request without a key on any running worker before starting one', async () => {
        const { started, hold } = createOwner(2);
        const keyed = hold('threads-6');
        await keyed.worker;
        await keyed.finish();
        const any = hold();
        expect(await any.worker).toBe('threads-6');
        const second = hold();
        // A worker started for any request has no key.
        expect(await second.worker).toBe('');
        expect(started).toEqual(['threads-6', '']);
        await Promise.all([any.finish(), second.finish()]);
    });

    it('ends only the idle workers when asked', async () => {
        const { owner, hold } = createOwner(2);
        const idle = hold('threads-6');
        await idle.worker;
        await idle.finish();
        const busy = hold('threads-2');
        await busy.worker;
        owner.resetIdleWorkers();
        expect(FakeWorker.terminateCount).toBe(1);
        await busy.finish();
    });

    it('keeps a warm worker alive on keepWarmOnCancel and reuses it for the next same-key request', async () => {
        vi.useFakeTimers();
        try {
            const started: FakeWorker[] = [];
            const drainedMessages: unknown[] = [];
            const owner = new BrowserWorkerRequestOwner(
                () =>
                    new BrowserWorkerClient<IPendingTestRequest>({
                        idleTtlMs: 60_000,
                        createWorker: (key) => {
                            const worker = new FakeWorker(key);
                            started.push(worker);
                            return worker;
                        },
                        createError: (event) => new Error(event.message),
                        handleMessage: () => {},
                        onDrainedMessage: (data) => drainedMessages.push(data),
                    }),
                2,
            );

            const first = owner.run(
                1,
                (client, _isAdmitted, workerKey) => {
                    client.getWorker(workerKey);
                    return new Promise<string>((_resolve, reject) => {
                        client.registerPendingRequest(1, { reject }, () => new Error('timeout'));
                    });
                },
                {
                    workerKey: () => 'threads-6',
                    keepWarmOnCancel: true,
                    drainTimeoutMs: 5_000,
                },
            );
            await vi.advanceTimersByTimeAsync(0);
            expect(started).toHaveLength(1);
            const warmWorker = started[0]!;

            owner.cancel(1, new Error('preview superseded'));
            await expect(first).rejects.toThrow('preview superseded');

            const secondStarted = Promise.withResolvers<FakeWorker>();
            const second = owner.run(
                2,
                (client, _isAdmitted, workerKey) => {
                    const worker = client.getWorker(workerKey) as FakeWorker;
                    secondStarted.resolve(worker);
                    return Promise.resolve('second-ok');
                },
                {
                    workerKey: () => 'threads-6',
                    waitForDrainingSameKey: true,
                },
            );

            // Worker is draining, NOT terminated, and no duplicate threads-6 worker was spawned.
            expect(FakeWorker.terminateCount).toBe(0);
            expect(started).toHaveLength(1);

            // Stale reply arrives: worker exits draining, callback observes drained payload, waiting request reuses it.
            warmWorker.dispatchEvent(new MessageEvent('message', { data: { id: 1, stale: true } }));
            await expect(second).resolves.toBe('second-ok');
            expect(await secondStarted.promise).toBe(warmWorker);
            expect(drainedMessages).toEqual([{ id: 1, stale: true }]);
            expect(FakeWorker.terminateCount).toBe(0);
            expect(started).toHaveLength(1);
        } finally {
            vi.useRealTimers();
        }
    });

    it('keeps a warm-cancelled worker draining across progress frames until the terminal reply arrives', async () => {
        vi.useFakeTimers();
        try {
            const started: FakeWorker[] = [];
            const drainedMessages: unknown[] = [];
            const owner = new BrowserWorkerRequestOwner(
                () =>
                    new BrowserWorkerClient<IPendingTestRequest>({
                        idleTtlMs: 60_000,
                        createWorker: (key) => {
                            const worker = new FakeWorker(key);
                            started.push(worker);
                            return worker;
                        },
                        createError: (event) => new Error(event.message),
                        handleMessage: () => {},
                        onDrainedMessage: (data) => drainedMessages.push(data),
                        isProgressMessage: (data) => typeof data === 'object' && data !== null && Reflect.get(data, 'type') === 'progress',
                    }),
                2,
            );

            const first = owner.run(
                1,
                (client, _isAdmitted, workerKey) => {
                    client.getWorker(workerKey);
                    return new Promise<string>((_resolve, reject) => {
                        client.registerPendingRequest(1, { reject }, () => new Error('timeout'));
                    });
                },
                {
                    workerKey: () => 'threads-6',
                    keepWarmOnCancel: true,
                    drainTimeoutMs: 5_000,
                },
            );
            await vi.advanceTimersByTimeAsync(0);
            const warmWorker = started[0]!;

            owner.cancel(1, new Error('superseded'));
            await expect(first).rejects.toThrow('superseded');

            let secondRan = false;
            let secondWorker: FakeWorker | null = null;
            const second = owner.run(
                2,
                (client, _isAdmitted, workerKey) => {
                    secondRan = true;
                    secondWorker = client.getWorker(workerKey) as FakeWorker;
                    return Promise.resolve('second-ok');
                },
                {
                    workerKey: () => 'threads-6',
                    waitForDrainingSameKey: true,
                },
            );

            // A progress frame carrying the cancelled request ID must NOT release the worker.
            warmWorker.dispatchEvent(
                new MessageEvent('message', {
                    data: {
                        id: 1,
                        type: 'progress',
                        stage: 4,
                    },
                }),
            );
            await vi.advanceTimersByTimeAsync(0);
            expect(secondRan).toBe(false);
            expect(drainedMessages).toEqual([]);
            expect(FakeWorker.terminateCount).toBe(0);

            // Only the terminal reply exits draining and hands the warm worker to request 2.
            warmWorker.dispatchEvent(
                new MessageEvent('message', {
                    data: {
                        id: 1,
                        ok: true,
                    },
                }),
            );
            await expect(second).resolves.toBe('second-ok');
            expect(secondRan).toBe(true);
            expect(secondWorker).toBe(warmWorker);
            expect(started).toHaveLength(1);
            expect(drainedMessages).toEqual([
                {
                    id: 1,
                    ok: true,
                },
            ]);
            expect(FakeWorker.terminateCount).toBe(0);
        } finally {
            vi.useRealTimers();
        }
    });

    it('lets uncounted single-threaded requests use a free lane while another single-threaded worker is draining', async () => {
        vi.useFakeTimers();
        try {
            const started: FakeWorker[] = [];
            const budget = new BrowserWorkerBudget(
                () => 2,
                (key) => key?.startsWith('threads') === true,
            );
            const owner = new BrowserWorkerRequestOwner(
                () =>
                    new BrowserWorkerClient<IPendingTestRequest>({
                        idleTtlMs: 60_000,
                        budget,
                        createWorker: (key) => {
                            const worker = new FakeWorker(key);
                            started.push(worker);
                            return worker;
                        },
                        createError: (event) => new Error(event.message),
                        handleMessage: () => {},
                    }),
                2,
                budget,
            );

            const analysis = owner.run(
                1,
                (client, _isAdmitted, workerKey) => {
                    client.getWorker(workerKey);
                    return new Promise<string>((_resolve, reject) => {
                        client.registerPendingRequest(1, { reject }, () => new Error('timeout'));
                    });
                },
                {
                    workerKey: () => 'single',
                    keepWarmOnCancel: true,
                    drainTimeoutMs: 5_000,
                },
            );
            await vi.advanceTimersByTimeAsync(0);
            owner.cancel(1, new Error('analysis canceled'));
            await expect(analysis).rejects.toThrow('analysis canceled');

            // Unrelated preview on single-threaded engine must start immediately on the second lane.
            const preview = owner.run(
                2,
                (client, _isAdmitted, workerKey) => {
                    client.getWorker(workerKey);
                    return Promise.resolve('preview-ok');
                },
                { workerKey: () => 'single' },
            );
            await expect(preview).resolves.toBe('preview-ok');
            expect(started).toHaveLength(2);
            expect(FakeWorker.terminateCount).toBe(0);
        } finally {
            vi.useRealTimers();
        }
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

describe('BrowserWorkerBudget across pools', () => {
    beforeEach(() => {
        FakeWorker.terminateCount = 0;
    });

    function createPool(slots: number, budget: BrowserWorkerBudget) {
        const started: string[] = [];
        const owner = new BrowserWorkerRequestOwner(
            () =>
                new BrowserWorkerClient<IPendingTestRequest>({
                    idleTtlMs: 60_000,
                    budget,
                    createWorker: (key) => {
                        started.push(key ?? '');
                        return new FakeWorker(key);
                    },
                    createError: (event) => new Error(event.message),
                    handleMessage: () => {},
                }),
            slots,
            budget,
        );
        let nextId = 1;
        const hold = (key: string, budgetReserve = 0) => {
            let finish!: () => void;
            const finished = new Promise<void>((resolve) => void (finish = resolve));
            let ranOn: string | null = null;
            const done = owner.run(
                nextId++,
                async (client, _isAdmitted, workerKey) => {
                    ranOn = (client.getWorker(workerKey) as FakeWorker).name;
                    await finished;
                },
                {
                    workerKey: () => key,
                    budgetReserve,
                },
            );
            return {
                ranOn: () => ranOn,
                finish: async () => {
                    finish();
                    await done;
                },
            };
        };
        return {
            started,
            hold,
        };
    }

    /** Lets admission run: owners admit again in a microtask after a place frees. */
    const settle = async () => {
        for (let turn = 0; turn < 10; turn += 1) {
            await Promise.resolve();
        }
    };

    it('starts no counted worker past the budget; a waiting request starts once a place frees, in any pool', async () => {
        const budget = new BrowserWorkerBudget(
            () => 2,
            (key) => key?.startsWith('threads') === true,
        );
        const cleanup = createPool(4, budget);
        const ocr = createPool(4, budget);
        const first = cleanup.hold('threads-2');
        const second = cleanup.hold('threads-2');
        const third = ocr.hold('threads-3');
        await settle();
        expect([first.ranOn(), second.ranOn(), third.ranOn()]).toEqual(['threads-2', 'threads-2', null]);
        // An uncounted worker is not held back.
        const single = ocr.hold('single');
        await settle();
        expect(single.ranOn()).toBe('single');

        // The finished request leaves an idle threaded worker: the other pool ends it and takes its place.
        await first.finish();
        await settle();
        expect(third.ranOn()).toBe('threads-3');
        expect(FakeWorker.terminateCount).toBe(1);
        expect(cleanup.started.length + ocr.started.length).toBe(4);
        await Promise.all([second.finish(), third.finish(), single.finish()]);
    });

    it('keeps a place free for an interactive request while a batch fills the rest', async () => {
        const budget = new BrowserWorkerBudget(
            () => 3,
            (key) => key?.startsWith('threads') === true,
        );
        const pool = createPool(5, budget);
        const pages = [pool.hold('threads-2', 1), pool.hold('threads-2', 1), pool.hold('threads-2', 1)];
        await settle();
        expect(pages.map((page) => page.ranOn())).toEqual(['threads-2', 'threads-2', null]);
        const preview = pool.hold('threads-6');
        await settle();
        expect(preview.ranOn()).toBe('threads-6');
        // The preview ends while the batch runs: its place stays free for the next preview.
        await preview.finish();
        await settle();
        expect(pages[2]!.ranOn()).toBeNull();
        const nextPreview = pool.hold('threads-6');
        await settle();
        expect(nextPreview.ranOn()).toBe('threads-6');
        await Promise.all([...pages.slice(0, 2), nextPreview].map((request) => request.finish()));
        await settle();
        expect(pages[2]!.ranOn()).toBe('threads-2');
        await pages[2]!.finish();
    });
});

describe('scan cleanup engine threads', () => {
    afterEach(() => {
        vi.unstubAllGlobals();
        vi.restoreAllMocks();
    });

    it('splits the cores but one among the requests a caller runs at once, from one to six threads', () => {
        // On 11 cores: a lone preview, a 4-page job, an 8-lane batch.
        expect(resolveScanCleanupEngineThreads(1, 11)).toBe(6);
        expect(resolveScanCleanupEngineThreads(4, 11)).toBe(2);
        // A batch runs at most as many pages at once as it has threaded places.
        expect(resolveScanCleanupEngineThreads(8, 11)).toBe(2);
        expect(resolveScanCleanupEngineThreads(3, 4)).toBe(1);
        expect(resolveScanCleanupEngineThreads(1, 2)).toBe(1);
        // A request that declares nothing never oversubscribes.
        expect(resolveScanCleanupEngineThreads(undefined, 11)).toBe(1);
    });

    it('runs the threaded engine only on an isolated page with shared memory, cores and memory to spare', () => {
        const capable = {
            crossOriginIsolated: true,
            hasSharedArrayBuffer: true,
            lowMemory: false,
            cores: 8,
        };
        expect(canRunThreadedScanCleanupEngine(capable)).toBe(true);
        expect(canRunThreadedScanCleanupEngine({ ...capable, crossOriginIsolated: false })).toBe(false);
        expect(canRunThreadedScanCleanupEngine({ ...capable, hasSharedArrayBuffer: false })).toBe(false);
        expect(canRunThreadedScanCleanupEngine({ ...capable, lowMemory: true })).toBe(false);
        expect(canRunThreadedScanCleanupEngine({ ...capable, cores: 1 })).toBe(false);
    });

    it('offers the threaded engine only to a browser it knows is a 64-bit build', () => {
        const firefox = (platform: string) => `Mozilla/5.0 (${platform}; rv:140.0) Gecko/20100101 Firefox/140.0`;
        // Chromium's client hint decides; its frozen user agent cannot.
        const chromeLinux = 'Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/140.0.0.0 Safari/537.36';
        expect(isSixtyFourBitBrowser({ userAgent: chromeLinux, bitness: '64' })).toBe(true);
        expect(isSixtyFourBitBrowser({ userAgent: chromeLinux, bitness: '32' })).toBe(false);
        expect(isSixtyFourBitBrowser({ userAgent: chromeLinux, bitness: null })).toBe(false);
        // A 32-bit Chrome on 64-bit Windows reports the platform's bitness and wow64.
        expect(isSixtyFourBitBrowser({ userAgent: chromeLinux, bitness: '64', wow64: true })).toBe(false);
        expect(
            isSixtyFourBitBrowser({
                userAgent:
                    'Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/18.6 Safari/605.1.15',
            }),
        ).toBe(true);
        expect(isSixtyFourBitBrowser({ userAgent: firefox('Macintosh; Intel Mac OS X 10.15') })).toBe(true);
        expect(isSixtyFourBitBrowser({ userAgent: firefox('Windows NT 10.0; Win64; x64') })).toBe(true);
        expect(isSixtyFourBitBrowser({ userAgent: firefox('X11; Linux x86_64') })).toBe(true);
        expect(isSixtyFourBitBrowser({ userAgent: firefox('X11; Linux aarch64') })).toBe(true);
        expect(isSixtyFourBitBrowser({ userAgent: firefox('Windows NT 10.0; WOW64') })).toBe(false);
        expect(isSixtyFourBitBrowser({ userAgent: firefox('Windows NT 10.0') })).toBe(false);
        expect(isSixtyFourBitBrowser({ userAgent: firefox('X11; Linux i686') })).toBe(false);
        expect(isSixtyFourBitBrowser({ userAgent: firefox('X11; Linux armv7l') })).toBe(false);
        expect(isSixtyFourBitBrowser({ userAgent: '' })).toBe(false);
        // Android Chromium/WebView returns empty bitness; navigator.platform identifies 64-bit builds.
        const androidWebView =
            'Mozilla/5.0 (Linux; Android 16; Pixel 9 Pro Build/BP1A; wv) AppleWebKit/537.36 (KHTML, like Gecko) Version/4.0 Chrome/133.0.0.0 Mobile Safari/537.36';
        expect(isSixtyFourBitBrowser({ userAgent: androidWebView, platform: 'Linux aarch64', bitness: '', wow64: false })).toBe(true);
        expect(isSixtyFourBitBrowser({ userAgent: androidWebView, platform: 'Linux x86_64', bitness: '', wow64: false })).toBe(true);
        expect(isSixtyFourBitBrowser({ userAgent: androidWebView, platform: 'Linux armv8l', bitness: '', wow64: false })).toBe(false);
        expect(isSixtyFourBitBrowser({ userAgent: androidWebView, platform: 'Linux armv7l', bitness: '', wow64: false })).toBe(false);
        // Desktop Chrome with frozen x86_64 UA and empty bitness must not trust frozen UA over platform.
        expect(isSixtyFourBitBrowser({ userAgent: chromeLinux, platform: 'Linux i686', bitness: '', wow64: false })).toBe(false);
        expect(isSixtyFourBitBrowser({ userAgent: chromeLinux, platform: '', bitness: '', wow64: false })).toBe(false);
    });

    it('scales browser page lanes by hardware RAM and CPU across phones and desktops', () => {
        const GIB = 1024 ** 3;
        const MIB = 1024 ** 2;
        const androidUa =
            'Mozilla/5.0 (Linux; Android 16; K; wv) AppleWebKit/537.36 (KHTML, like Gecko) Version/4.0 Chrome/133.0.0.0 Mobile Safari/537.36';
        const iosUa =
            'Mozilla/5.0 (iPhone; CPU iPhone OS 18_0 like Mac OS X) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/18.0 Mobile/15E148 Safari/604.1';
        const desktopUa = 'Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/135.0.0.0 Safari/537.36';

        // High-RAM multi-core phone (8-24 GB -> deviceMemory: 8, 8 cores) scales like desktop.
        expect(resolveBrowserPageLanes({ mobile: true, deviceMemory: 8, hardwareConcurrency: 8, userAgent: androidUa })).toEqual({
            producerConcurrency: 6,
            maxChunkPages: 1,
            maxInFlightPages: 12,
            maxInFlightBytes: 2 * GIB,
        });
        // Modest 4 GB device (desktop or phone) or unknown-RAM mobile (iPhone) runs 2 lanes inside a 512 MiB cap.
        expect(resolveBrowserPageLanes({ mobile: true, deviceMemory: 4, hardwareConcurrency: 8, userAgent: androidUa })).toEqual({
            producerConcurrency: 2,
            maxChunkPages: 1,
            maxInFlightPages: 4,
            maxInFlightBytes: 512 * MIB,
        });
        expect(resolveBrowserPageLanes({ mobile: false, deviceMemory: 4, hardwareConcurrency: 8, userAgent: desktopUa })).toEqual({
            producerConcurrency: 2,
            maxChunkPages: 1,
            maxInFlightPages: 4,
            maxInFlightBytes: 512 * MIB,
        });
        expect(resolveBrowserPageLanes({ mobile: true, hardwareConcurrency: 6, userAgent: iosUa })).toEqual({
            producerConcurrency: 2,
            maxChunkPages: 1,
            maxInFlightPages: 4,
            maxInFlightBytes: 512 * MIB,
        });
        // 2 GB devices (phone or desktop), <=2 cores, and explicit low performance mode stay on 1 lane.
        expect(resolveBrowserPageLanes({ mobile: true, deviceMemory: 2, hardwareConcurrency: 4, userAgent: androidUa })).toMatchObject({
            producerConcurrency: 1,
            maxInFlightPages: 2,
        });
        expect(resolveBrowserPageLanes({ mobile: false, deviceMemory: 2, hardwareConcurrency: 4, userAgent: desktopUa })).toMatchObject({
            producerConcurrency: 1,
            maxInFlightPages: 2,
        });
        expect(resolveBrowserPageLanes({ mobile: true, deviceMemory: 8, hardwareConcurrency: 2, userAgent: androidUa })).toMatchObject({
            producerConcurrency: 1,
        });
        expect(
            resolveBrowserPageLanes({
                mobile: true,
                deviceMemory: 8,
                hardwareConcurrency: 8,
                userAgent: androidUa,
                performanceMode: 'low',
            }),
        ).toMatchObject({
            producerConcurrency: 1,
        });
    });

    it('does not retry a request that failed for any other reason', async () => {
        const attempt = vi.fn(async () => {
            throw new Error('The page is damaged');
        });
        await expect(runWithScanCleanupEngineFailover('page', attempt)).rejects.toThrow('The page is damaged');
        expect(attempt).toHaveBeenCalledOnce();
    });
});
