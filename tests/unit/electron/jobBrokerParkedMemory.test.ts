import { describe, expect, it, vi } from 'vitest';
import { getActiveJobBrokerLease, JobBroker, mapJobBrokerRunTerminationProof } from '@electron/resources/jobBroker';
import type { IJobBrokerParkedMemory, IJobBrokerRequest } from '@electron/resources/jobBroker';

const memoryOnly = (estimatedResidentBytes: number) => ({
    estimatedResidentBytes,
    cpuTokens: 0,
    nativeProcesses: 0,
    ioWeight: 0,
});
const working = (estimatedResidentBytes: number) => ({
    ...memoryOnly(estimatedResidentBytes),
    cpuTokens: 1,
    ioWeight: 1,
});
const capacity = (estimatedResidentBytes: number) => ({
    ...working(estimatedResidentBytes),
    cpuTokens: 2,
    ioWeight: 2,
});
function request(kind: string, bytes: number, extra: Partial<IJobBrokerRequest> = {}): IJobBrokerRequest {
    return { kind, ownerId: kind, priority: 'user', memoryAdmissionTimeoutMs: null, resources: working(bytes), ...extra };
}
async function park(broker: JobBroker, bytes: number) {
    return broker.run(request('page-ops', 64), async ({ lease }) => broker.stageParkedMemory(lease, bytes));
}

const coveredSchedules = [192, 224, 256].flatMap((budget) =>
    [0, 32, 64, 80].flatMap((retained) =>
        ['success', 'throw', 'abort'].flatMap((outcome) =>
            (budget === 192 ? [false] : [false, true]).map((warm) => ({ budget, retained, outcome, warm })),
        ),
    ),
);

describe('JobBroker lane memory', () => {
    it.each(coveredSchedules)(
        'charges one covered PageOps leaf (capacity $budget, retained $retained, $outcome, warm $warm)',
        async ({ budget, retained, outcome, warm }) => {
            const broker = new JobBroker(capacity(budget));
            const controller = new AbortController();
            const failure = new Error(outcome);
            const parentRequest = request('scan-cleanup', 192, { signal: controller.signal });
            // Keep the small warm lane within the spare capacity while the parent enters.
            const parked = warm ? await park(broker, budget - 192) : undefined;
            const finishedLeaf = Promise.withResolvers<void>();
            const finishParent = Promise.withResolvers<void>();
            const bulkController = new AbortController();
            let attachment: IJobBrokerParkedMemory | undefined;
            let bulk: Promise<unknown> | undefined;
            const parent = broker.run(parentRequest, async (context) => {
                bulk = broker.acquire(request('batch', 96, { priority: 'background', signal: bulkController.signal }));
                const lease = getActiveJobBrokerLease(
                    mapJobBrokerRunTerminationProof(context, (proof) => proof),
                    broker,
                );
                expect(lease).toBe(context.lease);
                attachment = broker.attachLaneMemory(lease!, {
                    laneId: 'page-ops',
                    coveredBudgetBytes: 64,
                    bytes: retained,
                    ...(parked?.live ? { parked } : {}),
                });
                expect(broker.getSnapshot()).toMatchObject({
                    active: retained > 64 ? 2 : 1,
                    queued: 1,
                    used: working(retained > 64 ? 208 : 192),
                    parked: { standaloneBytes: 0, attachedBytes: retained },
                });
                expect(attachment.overBudget).toBe(retained > 64);
                finishedLeaf.resolve();
                await finishParent.promise;
                if (outcome === 'abort') {
                    controller.abort(failure);
                    controller.signal.throwIfAborted();
                }
                if (outcome === 'throw') {
                    throw failure;
                }
            });
            const parentAssertion = outcome === 'success' ? expect(parent).resolves.toBeUndefined() : expect(parent).rejects.toBe(failure);
            await Promise.race([finishedLeaf.promise, parent]);
            const bulkCanceled = expect(bulk).rejects.toMatchObject({ name: 'AbortError' });
            bulkController.abort();
            await bulkCanceled;
            finishParent.resolve();
            await parentAssertion;
            expect(broker.getSnapshot()).toMatchObject({
                used: memoryOnly(retained),
                queued: 0,
                parked: { standaloneBytes: retained, attachedBytes: 0 },
            });
            expect(attachment).toMatchObject({ live: retained > 0, attached: false });
            attachment!.release();
            expect(broker.getSnapshot()).toMatchObject({ active: 0, used: memoryOnly(0) });
        },
    );

    it('exchanges idle qpdf and PageOps lanes between running parents without a second grant', async () => {
        const broker = new JobBroker(capacity(384));
        const [first, second] = await Promise.all([broker.acquire(request('scan-cleanup', 192)), broker.acquire(request('preview', 192))]);
        const page = broker.attachLaneMemory(first, { laneId: 'page-ops', coveredBudgetBytes: 64, bytes: 64 });
        const qpdf = broker.attachLaneMemory(second, { laneId: 'qpdf', coveredBudgetBytes: 64, bytes: 48 });
        // Two owners are still live while each takes the other's idle lane.
        expect(broker.attachLaneMemory(first, { laneId: 'qpdf', coveredBudgetBytes: 112, bytes: 48, parked: qpdf })).toBe(qpdf);
        expect(broker.attachLaneMemory(second, { laneId: 'page-ops', coveredBudgetBytes: 64, bytes: 64, parked: page })).toBe(page);
        expect(broker.attachLaneMemory(first, { laneId: 'qpdf', coveredBudgetBytes: 64, bytes: 64 })).toBe(qpdf);
        expect(broker.getSnapshot()).toMatchObject({ active: 2, used: capacity(384), parked: { tokens: 2, attachedBytes: 128 } });
        expect(() => broker.attachLaneMemory(first, { laneId: 'other', coveredBudgetBytes: 193, bytes: 1 })).toThrow(RangeError);

        first.release();
        expect(qpdf).toMatchObject({ live: true, attached: false });
        expect(page.attached).toBe(true);
        expect(broker.getSnapshot()).toMatchObject({ used: working(256), parked: { standaloneBytes: 64, attachedBytes: 64 } });
        page.release();
        expect(broker.getSnapshot().used).toEqual(working(256));
        second.release();
        qpdf.release();
        expect(broker.getSnapshot()).toMatchObject({ active: 0, used: memoryOnly(0) });
    });

    it.each([true, false])('holds staged and attached memory through delayed exit proof %s', async (proven) => {
        const broker = new JobBroker(capacity(192));
        const exit = Promise.withResolvers<boolean>();
        const { lease, staged, attached } = await broker.run(request('scan-cleanup', 192), async (context) => {
            context.onTerminationProof(exit.promise);
            return {
                lease: context.lease,
                staged: broker.stageParkedMemory(context.lease, 32),
                attached: broker.attachLaneMemory(context.lease, { laneId: 'page-ops', coveredBudgetBytes: 64, bytes: 48 }),
            };
        });
        expect(staged.live).toBe(false);
        expect(attached.attached).toBe(true);
        expect(broker.getSnapshot().used).toEqual(working(192));
        expect(() => broker.stageParkedMemory(lease, 1)).toThrow(TypeError);

        exit.resolve(proven);
        await exit.promise;
        await Promise.resolve();
        expect(staged.live).toBe(proven);
        expect(attached.attached).toBe(!proven);
        expect(broker.getSnapshot().used).toEqual(proven ? memoryOnly(80) : working(192));
        if (!proven) {
            // Only confirmed worker exit lets the owner drop the staged/attached bytes.
            staged.release();
            attached.release();
            lease.release();
        } else {
            staged.release();
            attached.release();
        }
        expect(broker.getSnapshot()).toMatchObject({ active: 0, used: memoryOnly(0) });
    });

    it.each([48, 64, 80])('admits a warm estimate of %i with only 16 bytes of live headroom', async (estimate) => {
        let availableBytes = 256;
        const broker = new JobBroker(capacity(128), {
            readSystemMemoryInfo: () => ({ availableBytes, freeBytes: availableBytes, totalBytes: 256 }),
            liveMemoryReserveBytes: 0,
            memoryPressurePollIntervalMs: 0,
        });
        const parked = await broker.run(request('qpdf', 64), async ({ lease }) => {
            availableBytes = 16;
            return broker.stageParkedMemory(lease, 64);
        });
        expect(broker.getSnapshot().used).toEqual(memoryOnly(64));
        const lease = await broker.acquire(request('qpdf', estimate, { resumeParked: parked }));
        expect(lease.resources).toEqual(working(estimate === 80 ? 80 : 64));
        expect(parked.live).toBe(false);
        expect(broker.getSnapshot()).toMatchObject({ active: 1, used: lease.resources, parked: { tokens: 0 } });
        lease.release();
    });

    it('preserves the warm charge when a granted run aborts before work starts', async () => {
        const broker = new JobBroker(capacity(128));
        const parked = await park(broker, 64);
        const controller = new AbortController();
        const work = vi.fn(async () => undefined);
        const resumed = broker.run(request('page-ops', 96, { resumeParked: parked, signal: controller.signal }), work);
        controller.abort(new Error('canceled after grant'));

        await expect(resumed).rejects.toThrow('canceled after grant');
        expect(work).not.toHaveBeenCalled();
        expect(broker.getSnapshot()).toMatchObject({ used: memoryOnly(64), parked: { standaloneBytes: 64 } });
        expect(parked.release()).toBe(true);
        expect(broker.getSnapshot().active).toBe(0);
    });

    it('classifies a warm interactive request by its full demand when preserving the static reserve', async () => {
        const broker = new JobBroker(capacity(192), { interactiveReserve: working(64) });
        const parked = await park(broker, 128);
        const bulk = await broker.acquire(request('running-batch', 64));
        const resumed = broker.acquire(request('page-ops', 160, { admissionClass: 'interactive', resumeParked: parked }));
        expect(broker.getSnapshot()).toMatchObject({ queued: 1, usedBulk: working(192) });
        const small = await broker.acquire(request('visible-page', 32, { admissionClass: 'interactive' }));
        small.release();
        bulk.release();
        const warm = await resumed;
        expect(warm.resources).toEqual(working(160));
        expect(broker.getSnapshot()).toMatchObject({ queued: 0, usedBulk: { ...working(160), cpuTokens: 0 } });
        warm.release();
    });

    it('bounds unrelated leaf escape by new live allocations and available process capacity', async () => {
        let availableBytes = 384;
        const broker = new JobBroker(working(192), {
            readSystemMemoryInfo: () => ({ availableBytes, freeBytes: availableBytes, totalBytes: 512 }),
            liveMemoryReserveBytes: 0,
            memoryPressurePollIntervalMs: 0,
        });
        const parent = await broker.acquire(request('scan-cleanup', 192));
        const parked = broker.attachLaneMemory(parent, { laneId: 'page-ops', coveredBudgetBytes: 64, bytes: 64 });

        const externalLeaf = request('external-process', 64, {
            admissionClass: 'leaf',
            resources: { ...working(64), nativeProcesses: 1 },
        });
        await expect(broker.acquire(externalLeaf)).rejects.toThrow('exceeds broker capacity');
        availableBytes = 63;
        const next = broker.acquire(request('unrelated-wasm', 64, { admissionClass: 'leaf' }));
        expect(broker.getSnapshot()).toMatchObject({ active: 1, queued: 1, used: working(192) });
        availableBytes = 64;
        broker.recheck();
        const leaf = await next;
        expect(broker.getSnapshot()).toMatchObject({ active: 2, queued: 0, used: capacity(256) });
        leaf.release();
        parent.release();
        // The PageOps lane still owns its 64 resident bytes after the parent ends.
        expect(broker.getSnapshot().used).toEqual(memoryOnly(64));
        parked.release();
    });

    it.each(['abort', 'exit'])('keeps a queued resume pinned until lane %s', async (end) => {
        const broker = new JobBroker(capacity(128));
        const parked = await park(broker, 64);
        const blocker = await broker.acquire(request('other-work', 64));
        const reclaim = vi.fn(() => {
            if (!parked.pinned) {
                parked.release();
            }
        });
        const unregister = broker.registerMemoryReclaimer(reclaim);
        const controller = new AbortController();
        const waiting = broker.acquire(request('page-ops', 96, { resumeParked: parked, signal: controller.signal }));
        expect(parked).toMatchObject({ pinned: true, live: true });
        expect(reclaim).toHaveBeenCalled();
        unregister();

        if (end === 'abort') {
            const canceled = expect(waiting).rejects.toMatchObject({ name: 'AbortError' });
            controller.abort();
            await canceled;
            expect(parked).toMatchObject({ pinned: false, live: true });
            expect(broker.getSnapshot().used).toEqual(working(128));
            parked.release();
            blocker.release();
        } else {
            expect(parked.release()).toBe(true);
            expect(broker.getSnapshot()).toMatchObject({ queued: 1, used: working(64) });
            blocker.release();
            const cold = await waiting;
            expect(cold.resources).toEqual(working(96));
            expect(parked).toMatchObject({ pinned: false, live: false });
            cold.release();
        }
        expect(broker.getSnapshot()).toMatchObject({ active: 0, queued: 0, used: memoryOnly(0) });
    });

    it('rejects foreign, attached and consumed tokens before queueing', async () => {
        const broker = new JobBroker(capacity(192));
        const otherBroker = new JobBroker(capacity(192));
        const parked = await park(broker, 64);
        await expect(otherBroker.acquire(request('page-ops', 64, { resumeParked: parked }))).rejects.toThrow(TypeError);
        const parent = await broker.acquire(request('scan-cleanup', 128));
        broker.attachLaneMemory(parent, { laneId: 'page-ops', coveredBudgetBytes: 64, bytes: 64, parked });
        await expect(broker.acquire(request('page-ops', 64, { resumeParked: parked }))).rejects.toThrow(TypeError);
        parent.release();
        const warm = await broker.acquire(request('page-ops', 64, { resumeParked: parked }));
        await expect(broker.acquire(request('page-ops', 64, { resumeParked: parked }))).rejects.toThrow(TypeError);
        expect(broker.getSnapshot().queued).toBe(0);
        warm.release();
    });

    it('admits an interactive request while a batch deadline expires behind hung eviction', async () => {
        vi.useFakeTimers();
        try {
            const broker = new JobBroker(capacity(192), { interactiveReserve: working(64) });
            const parked = await park(broker, 64);
            const bulk = await broker.acquire(request('running-batch', 128));
            let exitReported = false;
            const reclaim = vi.fn(() => {
                if (exitReported) {
                    parked.release();
                }
            });
            const unregister = broker.registerMemoryReclaimer(reclaim);
            const deadline = new AbortController();
            const timer = setTimeout(() => deadline.abort(new DOMException('batch deadline', 'TimeoutError')), 10);
            const waiting = broker.acquire(request('queued-batch', 64, { priority: 'background', signal: deadline.signal }));
            const expires = expect(waiting).rejects.toThrow('batch deadline');
            expect(reclaim).toHaveBeenCalled();
            expect(parked.live).toBe(true);
            const interactive = await broker.acquire(request('visible-page', 64, { admissionClass: 'interactive' }));
            expect(broker.getSnapshot()).toMatchObject({ queued: 1, used: { ...capacity(256), ioWeight: 2 }, usedBulk: working(192) });
            await vi.advanceTimersByTimeAsync(10);
            await expires;
            clearTimeout(timer);
            interactive.release();

            const replacement = broker.acquire(request('next-batch', 64));
            expect(broker.getSnapshot()).toMatchObject({ queued: 1, used: working(192) });
            exitReported = true;
            // No OS memory reader. The synchronous reclaimer must wake selection itself.
            broker.recheck();
            const admitted = await replacement;
            expect(parked.live).toBe(false);
            expect(broker.getSnapshot()).toMatchObject({ queued: 0, used: capacity(192) });
            admitted.release();
            bulk.release();
            unregister();
            expect(broker.getSnapshot()).toMatchObject({ active: 0, used: memoryOnly(0) });
        } finally {
            vi.useRealTimers();
        }
    });
});
