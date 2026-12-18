import { describe, expect, it, vi } from 'vitest';
import { BrowserHeavyWorkerAdmission, resolveBrowserHeavyWorkerLimit } from '@app/platform/browser-api/browserWorkerAdmission';
import {
    DESKTOP_RENDERER_HEAVY_WORK_ENVELOPE_BYTES,
    RendererHeavyWorkClient,
    type IDesktopRendererHeavyWorkBridge,
} from '@app/platform/browser-api/rendererHeavyWork';
import type { IAcquireRendererHeavyWorkResult, IRendererHeavyWorkReclaimEvent } from '@contracts/systemPlatformFeature';

describe('browserHeavyWorkerAdmission', () => {
    it('enforces the aggregate concurrency cap across DjVu and search while reserving an interactive slot', async () => {
        const admission = new BrowserHeavyWorkerAdmission(() => 3);
        const gates = [
            Promise.withResolvers<string>(),
            Promise.withResolvers<string>(),
            Promise.withResolvers<string>(),
            Promise.withResolvers<string>(),
        ];
        const started: string[] = [];

        // With limit=3 and interactive reserve=1, batch tasks can hold at most 2 slots.
        const djvu1 = admission.run({ category: 'djvu', priority: 'batch' }, () => {
            started.push('djvu-1');
            return gates[0]!.promise;
        });
        const djvu2 = admission.run({ category: 'djvu', priority: 'batch' }, () => {
            started.push('djvu-2');
            return gates[1]!.promise;
        });
        const djvuQueued = admission.run({ category: 'djvu', priority: 'batch' }, () => {
            started.push('djvu-3');
            return gates[2]!.promise;
        });

        expect(started).toEqual(['djvu-1', 'djvu-2']);
        expect(admission.snapshot()).toMatchObject({
            active: 2,
            activeByCategory: { djvu: 2, search: 0 },
            queuedInteractive: 0,
            queuedBatch: 1,
            limit: 3,
        });

        // Interactive search claims the reserved 3rd slot immediately without waiting behind queued batch work.
        const search1 = admission.run({ category: 'search', priority: 'interactive' }, () => {
            started.push('search-1');
            return gates[3]!.promise;
        });
        expect(started).toEqual(['djvu-1', 'djvu-2', 'search-1']);

        // A second interactive request queues ahead of the waiting batch task.
        const interactiveGate = Promise.withResolvers<string>();
        const djvuInteractive = admission.run({ category: 'djvu', priority: 'interactive' }, () => {
            started.push('djvu-interactive');
            return interactiveGate.promise;
        });
        expect(admission.snapshot()).toMatchObject({
            active: 3,
            queuedInteractive: 1,
            queuedBatch: 1,
        });

        // Releasing search-1 admits queued interactive djvu BEFORE queued batch djvu-3.
        gates[3]!.resolve('search-done');
        await expect(search1).resolves.toBe('search-done');
        await Promise.resolve();
        expect(started).toEqual(['djvu-1', 'djvu-2', 'search-1', 'djvu-interactive']);

        // Releasing djvu-2 leaves active=2 (djvu-1 + djvu-interactive), which still fills the batch ceiling (2).
        // Releasing djvu-1 drops active to 1, allowing queued batch djvu-3 to start.
        gates[1]!.resolve('djvu-2-done');
        await expect(djvu2).resolves.toBe('djvu-2-done');
        expect(started).toEqual(['djvu-1', 'djvu-2', 'search-1', 'djvu-interactive']);

        gates[0]!.resolve('djvu-1-done');
        await expect(djvu1).resolves.toBe('djvu-1-done');
        await Promise.resolve();
        expect(started).toEqual(['djvu-1', 'djvu-2', 'search-1', 'djvu-interactive', 'djvu-3']);

        gates[2]!.resolve('djvu-3-done');
        interactiveGate.resolve('djvu-interactive-done');
        await expect(djvuQueued).resolves.toBe('djvu-3-done');
        await expect(djvuInteractive).resolves.toBe('djvu-interactive-done');
        expect(admission.snapshot()).toMatchObject({
            active: 0,
            activeByCategory: { djvu: 0, search: 0 },
            queuedInteractive: 0,
            queuedBatch: 0,
        });
    });

    it('evicts aborted queued requests immediately and makes release idempotent', async () => {
        const admission = new BrowserHeavyWorkerAdmission(() => 2);
        const holdRelease = await admission.acquire({ category: 'djvu', priority: 'batch' });
        const interactiveRelease = await admission.acquire({ category: 'djvu', priority: 'interactive' });

        const controller = new AbortController();
        let ran = false;
        const canceled = admission.run(
            {
                category: 'search',
                priority: 'interactive',
                signal: controller.signal,
                createAbortError: () => new Error('ERR_BROWSER_SEARCH_CANCELED'),
            },
            async () => {
                ran = true;
                return 'never';
            },
        );

        expect(admission.snapshot().queuedInteractive).toBe(1);
        controller.abort();
        await expect(canceled).rejects.toThrow('ERR_BROWSER_SEARCH_CANCELED');
        expect(ran).toBe(false);
        expect(admission.snapshot().queuedInteractive).toBe(0);

        // Idempotent double release must not corrupt active counters.
        holdRelease();
        holdRelease();
        expect(admission.snapshot()).toMatchObject({
            active: 1,
            activeByCategory: { search: 0, djvu: 1 },
        });
        interactiveRelease();
        interactiveRelease();
        expect(admission.snapshot()).toMatchObject({
            active: 0,
            activeByCategory: { search: 0, djvu: 0 },
        });
    });

    it('enforces per-category limits without hoarding aggregate slots from unrelated categories', async () => {
        const admission = new BrowserHeavyWorkerAdmission(() => 4);
        const gates = [Promise.withResolvers<string>(), Promise.withResolvers<string>(), Promise.withResolvers<string>()];
        const started: string[] = [];

        const p1 = admission.run({ category: 'djvu', priority: 'interactive', categoryLimit: 2 }, () => {
            started.push('djvu-1');
            return gates[0]!.promise;
        });
        const p2 = admission.run({ category: 'djvu', priority: 'interactive', categoryLimit: 2 }, () => {
            started.push('djvu-2');
            return gates[1]!.promise;
        });
        const p3 = admission.run({ category: 'djvu', priority: 'interactive', categoryLimit: 2 }, () => {
            started.push('djvu-3');
            return gates[2]!.promise;
        });

        expect(started).toEqual(['djvu-1', 'djvu-2']);
        expect(admission.snapshot()).toMatchObject({
            active: 2,
            activeByCategory: { djvu: 2 },
            queuedInteractive: 1,
        });

        // A queued djvu waiter blocked only by its own categoryLimit must not block
        // an interactive search OR a batch search when aggregate slots are free.
        const searchGate = Promise.withResolvers<string>();
        const search = admission.run({ category: 'search', priority: 'interactive', categoryLimit: 1 }, () => {
            started.push('search-1');
            return searchGate.promise;
        });
        const batchSearchGate = Promise.withResolvers<string>();
        const batchSearch = admission.run({ category: 'search', priority: 'batch' }, () => {
            started.push('search-batch');
            return batchSearchGate.promise;
        });
        expect(started).toEqual(['djvu-1', 'djvu-2', 'search-1']);

        // With limit=4 (batch ceiling=3), once search-1 finishes (active=2), search-batch can claim a batch slot
        // while djvu-3 stays queued on djvu categoryLimit=2.
        searchGate.resolve('search-done');
        await expect(search).resolves.toBe('search-done');
        await Promise.resolve();
        expect(started).toEqual(['djvu-1', 'djvu-2', 'search-1', 'search-batch']);

        // Finishing djvu-1 admits djvu-3 immediately.
        gates[0]!.resolve('p1');
        await expect(p1).resolves.toBe('p1');
        await Promise.resolve();
        expect(started).toEqual(['djvu-1', 'djvu-2', 'search-1', 'search-batch', 'djvu-3']);

        gates[1]!.resolve('p2');
        gates[2]!.resolve('p3');
        batchSearchGate.resolve('batch-done');
        await Promise.all([p2, p3, batchSearch]);
        expect(admission.snapshot().active).toBe(0);
    });

    it('rejects a queued runDeferred waiter if a pagehide reset fires in the same turn as a synchronous release', async () => {
        const fakeWindow = new EventTarget();
        const previousWindow = globalThis.window;
        Object.defineProperty(globalThis, 'window', { configurable: true, writable: true, value: fakeWindow });
        try {
            const admission = new BrowserHeavyWorkerAdmission(() => 1);
            let firstRelease: (() => void) | null = null;
            // Register an earlier pagehide listener that releases the active slot BEFORE
            // admission's own listener runs (simulating an owner pool terminating its worker first).
            fakeWindow.addEventListener('pagehide', () => {
                firstRelease?.();
            });

            const firstGate = Promise.withResolvers<string>();
            const first = admission.runDeferred({ category: 'search', priority: 'interactive' }, (release) => {
                firstRelease = release;
                return firstGate.promise;
            });

            let queuedStarted = false;
            const queued = admission.runDeferred({ category: 'search', priority: 'interactive' }, (release) => {
                queuedStarted = true;
                release();
                return Promise.resolve('should-not-start');
            });

            const event = new Event('pagehide');
            Object.defineProperty(event, 'persisted', { value: false });
            fakeWindow.dispatchEvent(event);

            await expect(queued).rejects.toMatchObject({ code: 'BROWSER_WORKER_RESET' });
            expect(queuedStarted).toBe(false);
            expect(admission.snapshot()).toMatchObject({
                active: 0,
                queuedInteractive: 0,
                queuedBatch: 0,
            });
            firstGate.resolve('done');
            await first;
        } finally {
            Object.defineProperty(globalThis, 'window', { configurable: true, writable: true, value: previousWindow });
        }
    });
});

const MIB = 1024 ** 2;

describe('weighted browser worker admission', () => {
    it('shares slots with search and reserves a slot and 256 MiB from batch work', async () => {
        const admission = new BrowserHeavyWorkerAdmission(() => 3);
        const searchBatch = await admission.acquire({ category: 'search', priority: 'batch' });
        const djvuLarge = await admission.acquireLane({ category: 'djvu', priority: 'batch', estimateBytes: 900 * MIB });
        expect(djvuLarge.residentBytes).toBe(512 * MIB);

        const djvu = admission.acquireLane({ category: 'djvu', priority: 'batch', estimateBytes: 64 * MIB });
        const foregroundLane = await admission.acquireLane({ category: 'djvu', estimateBytes: 256 * MIB });
        const searchInteractive = admission.acquire({ category: 'search', priority: 'interactive' });
        expect(admission.snapshot()).toMatchObject({
            limit: 3,
            residentBudgetBytes: 768 * MIB,
            activeResidentBytes: 768 * MIB,
            active: 3,
            activeByCategory: { search: 1, djvu: 2 },
            queuedBatch: 1,
            queuedInteractive: 1,
        });

        searchBatch();
        const releaseSearch = await searchInteractive;
        expect(admission.snapshot()).toMatchObject({ active: 3, queuedBatch: 1, queuedInteractive: 0 });
        foregroundLane.release();
        // Free slots alone cannot admit another batch when the byte ceiling is full.
        releaseSearch();
        expect(admission.snapshot()).toMatchObject({ active: 1, queuedBatch: 1 });
        djvuLarge.release();
        (await djvu).release();
        expect(admission.snapshot()).toMatchObject({ active: 0, queuedBatch: 0, activeResidentBytes: 0 });
    });

    it('runs an oversized interactive request alone after reclaiming idle workers', async () => {
        const admission = new BrowserHeavyWorkerAdmission(() => 2);
        const parked = await admission.acquireLane({ category: 'djvu', estimateBytes: 64 * MIB });
        const reclaim = vi.fn(() => parked.release());
        parked.park(64 * MIB, reclaim);
        const running = await admission.acquireLane({ category: 'djvu', estimateBytes: 64 * MIB });
        const oversized = admission.acquireLane({ category: 'djvu', estimateBytes: 600 * MIB });
        expect(admission.snapshot()).toMatchObject({ active: 1, queuedInteractive: 1 });
        running.release();
        const exclusive = await oversized;
        expect(reclaim).toHaveBeenCalledTimes(1);
        expect(admission.snapshot()).toMatchObject({ active: 1, activeResidentBytes: 600 * MIB, parkedResidentBytes: 0 });
        const next = admission.acquireLane({ category: 'djvu', estimateBytes: 1 });
        expect(admission.snapshot().queuedInteractive).toBe(1);
        exclusive.release();
        (await next).release();
    });

    it('reclaims the oldest unprotected idle lane and preserves the younger lane for warm growth', async () => {
        const admission = new BrowserHeavyWorkerAdmission(() => 2);
        const viewer = await admission.acquireLane({ category: 'djvu', estimateBytes: 128 * MIB });
        viewer.park(128 * MIB);
        const oldest = await admission.acquireLane({ category: 'djvu', estimateBytes: 64 * MIB });
        const oldestReclaim = vi.fn(() => oldest.release());
        oldest.park(64 * MIB, oldestReclaim);
        const youngest = await admission.acquireLane({ category: 'djvu', estimateBytes: 64 * MIB });
        const youngestReclaim = vi.fn(() => youngest.release());
        youngest.park(64 * MIB, youngestReclaim);

        const foregroundLane = await admission.acquireLane({ category: 'djvu', estimateBytes: 320 * MIB });
        expect(oldestReclaim).toHaveBeenCalledTimes(1);
        expect(youngestReclaim).not.toHaveBeenCalled();
        expect(viewer.state).toBe('parked');
        expect(admission.snapshot()).toMatchObject({ activeResidentBytes: 320 * MIB, parkedResidentBytes: 192 * MIB });

        const controller = new AbortController();
        const resume = admission.acquireLane({
            category: 'djvu',
            estimateBytes: 80 * MIB,
            resume: youngest,
            signal: controller.signal,
        });
        expect(youngest.pinned).toBe(true);
        expect(youngestReclaim).not.toHaveBeenCalled();
        const canceled = expect(resume).rejects.toMatchObject({ name: 'AbortError' });
        controller.abort();
        await canceled;
        expect(youngest).toMatchObject({ state: 'parked', residentBytes: 64 * MIB, pinned: false });

        foregroundLane.release();
        expect(await admission.acquireLane({ category: 'djvu', estimateBytes: 80 * MIB, resume: youngest })).toBe(youngest);
        expect(admission.snapshot()).toMatchObject({ activeResidentBytes: 80 * MIB, parkedResidentBytes: 128 * MIB });
        youngest.report(400 * MIB);
        expect(admission.snapshot().activeResidentBytes).toBe(400 * MIB);
        youngest.park(400 * MIB, youngestReclaim);
        expect(admission.snapshot()).toMatchObject({ active: 0, activeResidentBytes: 0, parkedResidentBytes: 528 * MIB });
        youngest.release();
        viewer.release();
    });

    it.each(['abort', 'pagehide'])('restores a warm grant interrupted by %s before continuation', async (interrupt) => {
        const fakeWindow = new EventTarget();
        vi.stubGlobal('window', fakeWindow);
        try {
            const admission = new BrowserHeavyWorkerAdmission(() => 1);
            const parked = await admission.acquireLane({ category: 'djvu', estimateBytes: 64 * MIB });
            parked.park(64 * MIB);
            const release = await admission.acquire({ category: 'search', priority: 'interactive' });
            const controller = new AbortController();
            const wait = admission.acquireLane({
                category: 'djvu',
                estimateBytes: 128 * MIB,
                resume: parked,
                signal: controller.signal,
            });
            const rejection = expect(wait).rejects.toMatchObject(
                interrupt === 'abort' ? { name: 'AbortError' } : { code: 'BROWSER_WORKER_RESET' },
            );
            release();
            if (interrupt === 'abort') {
                controller.abort();
            } else {
                fakeWindow.dispatchEvent(new Event('pagehide'));
            }
            await rejection;
            expect(parked).toMatchObject({ state: 'parked', residentBytes: 64 * MIB, pinned: false });
            expect(admission.snapshot()).toMatchObject({ active: 0, queuedInteractive: 0, activeResidentBytes: 0 });
            const next = await admission.acquireLane({ category: 'djvu', estimateBytes: 128 * MIB, resume: parked });
            expect(next).toBe(parked);
            expect(admission.snapshot()).toMatchObject({ active: 1, parkedResidentBytes: 0, activeResidentBytes: 128 * MIB });
            next.release();
        } finally {
            vi.unstubAllGlobals();
        }
    });
});

function createControlledDesktopBridge() {
    let generation = 0;
    const reclaimListeners = new Set<(event: IRendererHeavyWorkReclaimEvent) => void>();
    const pendingGrants: Array<{
        cycleId: string;
        workload: string;
        signal: AbortSignal | undefined;
        resolve: (result: IAcquireRendererHeavyWorkResult) => void;
        reject: (error: Error) => void;
    }> = [];
    const releaseCalls: Array<{ cycleId: string; leaseId?: string | undefined; retainDjvuDecoder: boolean; workload?: string }> = [];
    const acquireCalls: Array<{ cycleId: string; workload: string }> = [];
    const releaseWaiters: Array<{ targetCount: number; resolve: () => void }> = [];

    const notifyReleaseWaiters = () => {
        for (let index = releaseWaiters.length - 1; index >= 0; index -= 1) {
            if (releaseCalls.length >= releaseWaiters[index]!.targetCount) {
                releaseWaiters[index]!.resolve();
                releaseWaiters.splice(index, 1);
            }
        }
    };

    const bridge: IDesktopRendererHeavyWorkBridge = {
        acquireRendererHeavyWork: vi.fn((request, options) => {
            acquireCalls.push({ cycleId: request.cycleId, workload: request.workload });
            return new Promise<IAcquireRendererHeavyWorkResult>((resolve, reject) => {
                const signal = options?.signal;
                if (signal?.aborted) {
                    reject(new DOMException('IPC invoke aborted', 'AbortError'));
                    return;
                }
                const onAbort = () => {
                    reject(new DOMException('IPC invoke aborted', 'AbortError'));
                };
                signal?.addEventListener('abort', onAbort, { once: true });
                pendingGrants.push({
                    cycleId: request.cycleId,
                    workload: request.workload,
                    signal,
                    resolve: (result) => {
                        signal?.removeEventListener('abort', onAbort);
                        resolve(result);
                    },
                    reject: (error) => {
                        signal?.removeEventListener('abort', onAbort);
                        reject(error);
                    },
                });
            });
        }),
        releaseRendererHeavyWork: vi.fn(async (request) => {
            releaseCalls.push({ ...request });
            notifyReleaseWaiters();
            return true;
        }),
        onRendererHeavyWorkReclaim: vi.fn((callback) => {
            reclaimListeners.add(callback);
            return () => {
                reclaimListeners.delete(callback);
            };
        }),
    };

    return {
        bridge,
        acquireCalls,
        releaseCalls,
        pendingGrants,
        waitForReleaseCount(targetCount: number): Promise<void> {
            if (releaseCalls.length >= targetCount) {
                return Promise.resolve();
            }
            return new Promise<void>((resolve) => {
                releaseWaiters.push({ targetCount, resolve });
            });
        },
        notifyReleaseWaiters,
        grantNext() {
            const next = pendingGrants.shift();
            if (!next) {
                throw new Error('No pending acquire to grant');
            }
            generation += 1;
            const result: IAcquireRendererHeavyWorkResult = {
                cycleId: next.cycleId,
                leaseId: `lease-${generation}`,
                generation,
            };
            next.resolve(result);
            return result;
        },
        emitReclaim(event: IRendererHeavyWorkReclaimEvent) {
            for (const listener of [...reclaimListeners]) {
                listener(event);
            }
        },
    };
}

describe('desktop renderer heavy work lease integration', () => {
    it('acquires the desktop window lease before starting work, serializes to one 512 MiB lane, and releases at idle', async () => {
        const harness = createControlledDesktopBridge();
        const client = new RendererHeavyWorkClient(() => harness.bridge);
        const admission = new BrowserHeavyWorkerAdmission(() => 4, { desktopLease: client });

        try {
            // Synchronous tryAcquire must refuse while the window holds no desktop lease.
            expect(admission.tryAcquire('djvu')).toBeNull();
            expect(admission.snapshot()).toMatchObject({
                limit: 1,
                residentBudgetBytes: DESKTOP_RENDERER_HEAVY_WORK_ENVELOPE_BYTES,
            });

            const started: string[] = [];
            const firstStarted = Promise.withResolvers<void>();
            const secondStarted = Promise.withResolvers<void>();
            const firstGate = Promise.withResolvers<string>();
            const secondGate = Promise.withResolvers<string>();

            const firstTask = admission.run({ category: 'djvu' }, () => {
                started.push('first');
                firstStarted.resolve();
                return firstGate.promise;
            });
            const secondTask = admission.run({ category: 'search' }, () => {
                started.push('second');
                secondStarted.resolve();
                return secondGate.promise;
            });

            // Both callers share ONE pending main acquire, and neither runs before main grants.
            expect(harness.acquireCalls).toHaveLength(1);
            expect(started).toEqual([]);

            const grant = harness.grantNext();
            await firstStarted.promise;

            // Serialized to 1 active heavy lane: only `first` starts while `second` queues locally.
            expect(started).toEqual(['first']);
            expect(admission.snapshot()).toMatchObject({ active: 1, queuedInteractive: 1 });
            expect(harness.releaseCalls).toHaveLength(0);

            // Finishing `first` hands the same busy cycle directly to `second`.
            firstGate.resolve('first-done');
            await expect(firstTask).resolves.toBe('first-done');
            await secondStarted.promise;
            expect(started).toEqual(['first', 'second']);
            expect(harness.acquireCalls).toHaveLength(1);
            expect(harness.releaseCalls).toHaveLength(0);

            // Finishing the last active hold tears down the desktop busy cycle.
            secondGate.resolve('second-done');
            await expect(secondTask).resolves.toBe('second-done');
            await harness.waitForReleaseCount(1);
            expect(harness.releaseCalls).toEqual([
                {
                    cycleId: grant.cycleId,
                    leaseId: grant.leaseId,
                    retainDjvuDecoder: false,
                },
            ]);
            expect(admission.snapshot()).toMatchObject({ active: 0, queuedInteractive: 0 });
        } finally {
            client.reset();
        }
    });

    it('cancels a queued main acquisition when the caller aborts before grant', async () => {
        const harness = createControlledDesktopBridge();
        const client = new RendererHeavyWorkClient(() => harness.bridge);
        const admission = new BrowserHeavyWorkerAdmission(() => 4, { desktopLease: client });

        try {
            const controller = new AbortController();
            const task = vi.fn(async () => 'never');
            const pending = admission.run({ category: 'djvu', signal: controller.signal }, task);

            expect(harness.pendingGrants).toHaveLength(1);
            expect(harness.pendingGrants[0]!.signal?.aborted).toBe(false);

            controller.abort();
            await expect(pending).rejects.toMatchObject({ name: 'AbortError' });
            await harness.waitForReleaseCount(1);
            expect(harness.pendingGrants[0]!.signal?.aborted).toBe(true);
            expect(task).not.toHaveBeenCalled();
            // Renderer sends a best-effort cycleId cleanup release without leaseId in case
            // main granted the lease just before preload's abort race discarded the reply.
            expect(harness.releaseCalls).toEqual([
                {
                    cycleId: harness.acquireCalls[0]!.cycleId,
                    retainDjvuDecoder: false,
                },
            ]);
        } finally {
            client.reset();
        }
    });

    it('honors a reclaim event delivered synchronously while idle release is still in flight', async () => {
        const harness = createControlledDesktopBridge();
        const releaseGate = Promise.withResolvers<boolean>();
        let callIndex = 0;
        harness.bridge.releaseRendererHeavyWork = vi.fn(async (request) => {
            harness.releaseCalls.push({ ...request });
            harness.notifyReleaseWaiters();
            callIndex += 1;
            if (callIndex === 1 && request.retainDjvuDecoder && request.leaseId) {
                // Emit reclaim BEFORE the idle release IPC reply resolves.
                harness.emitReclaim({
                    cycleId: request.cycleId,
                    leaseId: request.leaseId,
                    generation: 1,
                });
                return releaseGate.promise;
            }
            return true;
        });
        const client = new RendererHeavyWorkClient(() => harness.bridge);

        try {
            const terminated = vi.fn();
            let unregister = () => {};
            unregister = client.registerRetainedDjvuDecoder({
                terminate() {
                    terminated();
                    unregister();
                },
            });

            const acquirePromise = client.acquire('djvu-decode');
            const grant = harness.grantNext();
            const hold = await acquirePromise;

            const releasePromise = hold.release();
            releaseGate.resolve(true);
            await releasePromise;
            await harness.waitForReleaseCount(2);

            expect(terminated).toHaveBeenCalledOnce();
            expect(harness.releaseCalls).toEqual([
                { cycleId: grant.cycleId, leaseId: grant.leaseId, retainDjvuDecoder: true },
                { cycleId: grant.cycleId, leaseId: grant.leaseId, retainDjvuDecoder: false },
            ]);
            expect(client.getSnapshot().parkedLease).toBeNull();
        } finally {
            client.reset();
        }
    });

    it('preserves prior parked lease on abort-before-grant and tracks parked cycle on abort-after-grant with retained DjVu', async () => {
        const harness = createControlledDesktopBridge();
        let abortReleaseResult = false;
        harness.bridge.releaseRendererHeavyWork = vi.fn(async (request) => {
            harness.releaseCalls.push({ ...request });
            harness.notifyReleaseWaiters();
            return request.leaseId === undefined ? abortReleaseResult : true;
        });
        const client = new RendererHeavyWorkClient(() => harness.bridge);

        try {
            const terminated = vi.fn();
            let unregister = () => {};
            unregister = client.registerRetainedDjvuDecoder({
                terminate() {
                    terminated();
                    unregister();
                },
            });

            // Establish a parked cycle c1.
            const firstAcquire = client.acquire('djvu-decode');
            const firstGrant = harness.grantNext();
            const firstHold = await firstAcquire;
            await firstHold.release();
            expect(client.getSnapshot().parkedLease).toEqual(firstGrant);

            // Abort c2 before main grants (main returns false) -> c1 remains parked intact.
            abortReleaseResult = false;
            const c2Abort = new AbortController();
            const c2Acquire = client.acquire('djvu-decode', { signal: c2Abort.signal });
            c2Abort.abort();
            await expect(c2Acquire).rejects.toMatchObject({ name: 'AbortError' });
            await harness.waitForReleaseCount(2);
            await vi.waitFor(() => expect(client.getSnapshot().pendingRelease).toBe(false));
            expect(client.getSnapshot().parkedLease).toEqual(firstGrant);

            // Abort c3 after main granted and parked c3 (main returns true) -> c3 tracks parked
            // cycle without leaseId and honors subsequent reclaim with main's leaseId.
            abortReleaseResult = true;
            const c3Abort = new AbortController();
            const c3Acquire = client.acquire('djvu-decode', { signal: c3Abort.signal });
            const c3CycleId = harness.acquireCalls.at(-1)!.cycleId;
            c3Abort.abort();
            await expect(c3Acquire).rejects.toMatchObject({ name: 'AbortError' });
            await harness.waitForReleaseCount(3);
            await vi.waitFor(() =>
                expect(client.getSnapshot().parkedLease).toEqual({
                    cycleId: c3CycleId,
                    leaseId: null,
                    generation: null,
                }),
            );

            harness.emitReclaim({ cycleId: c3CycleId, leaseId: 'lease-raced-3', generation: 3 });
            await harness.waitForReleaseCount(4);
            expect(terminated).toHaveBeenCalledOnce();
            expect(harness.releaseCalls.at(-1)).toEqual({
                cycleId: c3CycleId,
                leaseId: 'lease-raced-3',
                retainDjvuDecoder: false,
            });
            expect(client.getSnapshot().parkedLease).toBeNull();
        } finally {
            client.reset();
        }
    });

    it('parks retained DjVu decoders on idle, evicts and acknowledges on reclaim, and ignores stale reclaim after resume', async () => {
        const harness = createControlledDesktopBridge();
        const client = new RendererHeavyWorkClient(() => harness.bridge);

        try {
            const terminated = vi.fn();
            let unregister = () => {};
            unregister = client.registerRetainedDjvuDecoder({
                terminate() {
                    terminated();
                    unregister();
                },
            });

            const firstAcquire = client.acquire('djvu-decode');
            const firstGrant = harness.grantNext();
            const firstHold = await firstAcquire;
            await firstHold.release();

            expect(harness.releaseCalls).toEqual([{ cycleId: firstGrant.cycleId, leaseId: firstGrant.leaseId, retainDjvuDecoder: true }]);
            expect(client.getSnapshot().parkedLease).toEqual(firstGrant);

            // Reclaim event terminates the idle DjVu decoder and sends retainDjvuDecoder: false on the same cycle.
            harness.emitReclaim(firstGrant);
            await Promise.resolve();
            expect(terminated).toHaveBeenCalledOnce();
            expect(harness.releaseCalls).toEqual([
                { cycleId: firstGrant.cycleId, leaseId: firstGrant.leaseId, retainDjvuDecoder: true },
                { cycleId: firstGrant.cycleId, leaseId: firstGrant.leaseId, retainDjvuDecoder: false },
            ]);
            expect(client.getSnapshot().parkedLease).toBeNull();

            // Re-register a decoder, resume into a new cycle, and verify a stale reclaim for the old generation is ignored.
            const terminated2 = vi.fn();
            const unregister2 = client.registerRetainedDjvuDecoder({ terminate: terminated2 });
            const secondAcquire = client.acquire('djvu-decode');
            const secondGrant = harness.grantNext();
            const secondHold = await secondAcquire;
            await secondHold.release();

            harness.emitReclaim(firstGrant);
            expect(terminated2).not.toHaveBeenCalled();

            // Closing the idle decoder locally also acknowledges retainDjvuDecoder: false on the active parked cycle.
            unregister2();
            await Promise.resolve();
            expect(harness.releaseCalls.at(-1)).toEqual({
                cycleId: secondGrant.cycleId,
                leaseId: secondGrant.leaseId,
                retainDjvuDecoder: false,
            });
        } finally {
            client.reset();
        }
    });

    it('passes through with zero overhead and full browser concurrency when no desktop bridge is present', async () => {
        const client = new RendererHeavyWorkClient(() => null);
        const admission = new BrowserHeavyWorkerAdmission(() => 3, { desktopLease: client });

        expect(client.isEnabled()).toBe(false);
        const hold = await client.acquire('djvu-decode');
        expect(hold.isDesktopLeased).toBe(false);
        await hold.release();

        // Browser concurrency limit (3) and synchronous tryAcquire stay intact.
        const r1 = admission.tryAcquire('djvu', 'batch');
        const r2 = admission.tryAcquire('djvu', 'batch');
        const r3 = admission.tryAcquire('search', 'interactive');
        expect(r1).not.toBeNull();
        expect(r2).not.toBeNull();
        expect(r3).not.toBeNull();
        expect(admission.snapshot()).toMatchObject({ active: 3, limit: 3, residentBudgetBytes: 768 * MIB });
        r1!();
        r2!();
        r3!();
    });

    it('resolves heavy-worker limits by RAM and CPU across phones and desktops', () => {
        const androidUa =
            'Mozilla/5.0 (Linux; Android 16; K; wv) AppleWebKit/537.36 (KHTML, like Gecko) Version/4.0 Chrome/133.0.0.0 Mobile Safari/537.36';
        const iosUa =
            'Mozilla/5.0 (iPhone; CPU iPhone OS 18_0 like Mac OS X) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/18.0 Mobile/15E148 Safari/604.1';
        const desktopUa = 'Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/135.0.0.0 Safari/537.36';

        // High-RAM multi-core phones (8-24 GB -> deviceMemory: 8) scale like desktop Chromium.
        expect(resolveBrowserHeavyWorkerLimit({ mobile: true, deviceMemory: 8, hardwareConcurrency: 8, userAgent: androidUa })).toBe(7);
        expect(resolveBrowserHeavyWorkerLimit({ mobile: true, deviceMemory: 8, hardwareConcurrency: 6, userAgent: androidUa })).toBe(5);
        expect(resolveBrowserHeavyWorkerLimit({ mobile: false, deviceMemory: 8, hardwareConcurrency: 8, userAgent: desktopUa })).toBe(7);
        // Modest 4 GB devices (desktop or phone) and unknown-RAM multi-core mobile (iPhone) get 3 (2 batch + 1 interactive).
        expect(resolveBrowserHeavyWorkerLimit({ mobile: true, deviceMemory: 4, hardwareConcurrency: 8, userAgent: androidUa })).toBe(3);
        expect(resolveBrowserHeavyWorkerLimit({ mobile: false, deviceMemory: 4, hardwareConcurrency: 8, userAgent: desktopUa })).toBe(3);
        expect(resolveBrowserHeavyWorkerLimit({ mobile: true, hardwareConcurrency: 6, userAgent: iosUa })).toBe(3);
        // 2 GB devices, <=2 cores, and explicit lowMemory stay at 2 (1 batch + 1 interactive).
        expect(resolveBrowserHeavyWorkerLimit({ mobile: true, deviceMemory: 2, hardwareConcurrency: 4, userAgent: androidUa })).toBe(2);
        expect(resolveBrowserHeavyWorkerLimit({ mobile: false, deviceMemory: 2, hardwareConcurrency: 4, userAgent: desktopUa })).toBe(2);
        expect(resolveBrowserHeavyWorkerLimit({ mobile: true, deviceMemory: 8, hardwareConcurrency: 2, userAgent: androidUa })).toBe(2);
        expect(
            resolveBrowserHeavyWorkerLimit({
                mobile: true,
                deviceMemory: 8,
                hardwareConcurrency: 8,
                userAgent: androidUa,
                lowMemory: true,
            }),
        ).toBe(2);
    });
});
