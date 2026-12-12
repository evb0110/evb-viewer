import { EventEmitter } from 'node:events';
import { describe, expect, it, vi } from 'vitest';
import { RendererHeavyWorkClient, type IDesktopRendererHeavyWorkBridge } from '@app/platform/browser-api/rendererHeavyWork';
import type { IHostResourceProfileSnapshot } from '@contracts/hostResourceProfile';
import type { IRendererHeavyWorkReclaimEvent } from '@contracts/systemPlatformFeature';
import {
    JobBroker,
    MAIN_JOB_BROKER_INTERACTIVE_RESERVE,
    MAIN_JOB_BROKER_MAX_INTERACTIVE_JOB_RESOURCES,
    getActiveJobBrokerLease,
    resolveMainJobBrokerCapacity,
} from '@electron/resources/jobBroker';
import {
    RENDERER_HEAVY_WORK_PARKED_DJVU_BYTES,
    RENDERER_HEAVY_WORK_RESOURCES,
    RendererHeavyWorkController,
    type IRendererHeavyWorkFrame,
    type IRendererHeavyWorkSender,
} from '@electron/resources/rendererHeavyWork';

const MIB = 1024 * 1024;
const GIB = 1024 * MIB;

const LOW_HOST_PROFILE: IHostResourceProfileSnapshot = {
    logicalCpus: 2,
    totalRamBytes: 4 * GIB,
    safeMode: false,
    detectedTier: 'low',
    performanceMode: 'auto',
    tier: 'low',
};

interface IFakeSender extends IRendererHeavyWorkSender {
    destroyed: boolean;
    mainFrame: IRendererHeavyWorkFrame;
    readonly sent: Array<{ channel: string; payload: unknown }>;
    emitNavigation(isInPlace: boolean, isMainFrame: boolean): void;
    emitNavigationCommit(): void;
    emitNavigationFail(isMainFrame?: boolean): void;
    emitStopLoading(): void;
    emitCrash(): void;
    emitDestroy(): void;
}

function createFakeSender(id: number): IFakeSender {
    const emitter = new EventEmitter();
    const sent: Array<{ channel: string; payload: unknown }> = [];
    const sender: IFakeSender = {
        id,
        destroyed: false,
        mainFrame: { processId: id * 10, routingId: 1, frameTreeNodeId: id * 100, url: 'evb-viewer://app/' },
        sent,
        isDestroyed() {
            return sender.destroyed;
        },
        send(channel, payload) {
            sent.push({ channel, payload });
        },
        on(event, listener) {
            emitter.on(String(event), listener as (...args: unknown[]) => void);
            return sender as unknown as Electron.WebContents;
        },
        removeListener(event, listener) {
            emitter.removeListener(String(event), listener as (...args: unknown[]) => void);
            return sender as unknown as Electron.WebContents;
        },
        emitNavigation(isInPlace: boolean, isMainFrame: boolean) {
            emitter.emit('did-start-navigation', {}, 'evb-viewer://app/next', isInPlace, isMainFrame);
        },
        emitNavigationCommit() {
            emitter.emit('did-navigate', {}, 'evb-viewer://app/next', 200, 'OK');
        },
        emitNavigationFail(isMainFrame = true) {
            emitter.emit('did-fail-load', {}, -3, 'ERR_ABORTED', 'evb-viewer://app/next', isMainFrame);
        },
        emitStopLoading() {
            emitter.emit('did-stop-loading');
        },
        emitCrash() {
            emitter.emit('render-process-gone', {}, { reason: 'crashed' });
        },
        emitDestroy() {
            sender.destroyed = true;
            emitter.emit('destroyed');
        },
    };
    return sender;
}

async function flushMicrotasks(ticks = 6) {
    for (let index = 0; index < ticks; index += 1) {
        await Promise.resolve();
    }
}

function createLowHostBroker() {
    return new JobBroker(resolveMainJobBrokerCapacity(LOW_HOST_PROFILE), {
        maxInteractiveJobResources: MAIN_JOB_BROKER_MAX_INTERACTIVE_JOB_RESOURCES,
        interactiveReserve: MAIN_JOB_BROKER_INTERACTIVE_RESERVE,
    });
}

describe('RendererHeavyWorkController', () => {
    it('acquires and releases one coarse window lease, exposes active brokerRun, and reports synchronous workload view', async () => {
        const broker = createLowHostBroker();
        const controller = new RendererHeavyWorkController({ broker });
        const sender = createFakeSender(1);

        try {
            expect(controller.hasActiveWork()).toBe(false);
            expect(controller.hasActiveWork('scan-cleanup-preview')).toBe(false);

            const grant = await controller.acquire(
                sender,
                { cycleId: 'cycle-1', workload: 'scan-cleanup-preview' },
                { senderFrame: sender.mainFrame },
            );
            expect(grant.cycleId).toBe('cycle-1');
            expect(grant.generation).toBe(1);
            expect(controller.hasActiveWork()).toBe(true);
            expect(controller.hasActiveWork('scan-cleanup-preview')).toBe(true);
            expect(controller.hasActiveWork('djvu-decode')).toBe(false);
            expect(broker.getSnapshot()).toMatchObject({
                active: 1,
                queued: 0,
                used: RENDERER_HEAVY_WORK_RESOURCES,
            });

            const activeRun = controller.getActiveRunContext(sender, {
                leaseId: grant.leaseId,
                generation: grant.generation,
                senderFrame: sender.mainFrame,
            });
            expect(activeRun).not.toBeNull();
            expect(activeRun!.isCurrent()).toBe(true);
            expect(getActiveJobBrokerLease(activeRun!.brokerRun, broker)).toBe(activeRun!.brokerRun.lease);
            expect(controller.getActiveRunContext(sender, { leaseId: 'wrong-lease' })).toBeNull();

            // Duplicate acquire on the same cycle returns the same lease and merges workloads.
            const duplicate = await controller.acquire(
                sender,
                { cycleId: 'cycle-1', workload: 'djvu-decode' },
                { senderFrame: sender.mainFrame },
            );
            expect(duplicate).toEqual(grant);
            expect(controller.hasActiveWork('djvu-decode')).toBe(true);

            await expect(
                controller.release(
                    sender,
                    { cycleId: 'cycle-1', leaseId: grant.leaseId, retainDjvuDecoder: false },
                    { senderFrame: sender.mainFrame },
                ),
            ).resolves.toBe(true);
            expect(activeRun!.isCurrent()).toBe(false);
            expect(activeRun!.signal.aborted).toBe(true);
            expect(controller.hasActiveWork()).toBe(false);
            expect(broker.getSnapshot()).toMatchObject({
                active: 0,
                queued: 0,
                used: { cpuTokens: 0, estimatedResidentBytes: 0, nativeProcesses: 0, ioWeight: 0 },
            });

            // Stale / repeated release is a no-op.
            await expect(
                controller.release(
                    sender,
                    { cycleId: 'cycle-1', leaseId: grant.leaseId, retainDjvuDecoder: false },
                    { senderFrame: sender.mainFrame },
                ),
            ).resolves.toBe(false);
        } finally {
            controller.dispose();
        }
    });

    it('shares a pending acquire for the same cycle and evicts from broker queue only when all waiters abort', async () => {
        const broker = createLowHostBroker();
        const controller = new RendererHeavyWorkController({ broker });
        const sender = createFakeSender(2);

        try {
            // Fill the full 2 GiB bulk memory budget so the 512 MiB heavy interactive request queues.
            const blocker = await broker.acquire({
                ownerId: 'conversion-1',
                kind: 'scan-cleanup-conversion',
                priority: 'user',
                memoryAdmissionTimeoutMs: null,
                resources: { cpuTokens: 1, estimatedResidentBytes: 2 * GIB, nativeProcesses: 1, ioWeight: 1 },
            });

            const abort1 = new AbortController();
            const abort2 = new AbortController();
            const first = controller.acquire(
                sender,
                { cycleId: 'cycle-shared', workload: 'djvu-decode' },
                { senderFrame: sender.mainFrame, signal: abort1.signal },
            );
            const second = controller.acquire(
                sender,
                { cycleId: 'cycle-shared', workload: 'scan-cleanup-preview' },
                { senderFrame: sender.mainFrame, signal: abort2.signal },
            );

            expect(broker.getSnapshot().queued).toBe(1);
            expect(controller.hasActiveWork('scan-cleanup-preview')).toBe(true);

            // Aborting only one waiter keeps the queued broker request alive for the sibling waiter.
            abort1.abort();
            await expect(first).rejects.toMatchObject({ name: 'AbortError' });
            expect(broker.getSnapshot().queued).toBe(1);

            blocker.release();
            const grant = await second;
            expect(grant.cycleId).toBe('cycle-shared');
            expect(broker.getSnapshot()).toMatchObject({ active: 1, queued: 0 });
            await controller.release(
                sender,
                { cycleId: grant.cycleId, leaseId: grant.leaseId, retainDjvuDecoder: false },
                { senderFrame: sender.mainFrame },
            );

            // Now queue a single waiter and cancel it while queued (no leaseId needed).
            const blocker2 = await broker.acquire({
                ownerId: 'conversion-2',
                kind: 'scan-cleanup-conversion',
                priority: 'user',
                memoryAdmissionTimeoutMs: null,
                resources: { cpuTokens: 1, estimatedResidentBytes: 2 * GIB, nativeProcesses: 1, ioWeight: 1 },
            });
            const abort3 = new AbortController();
            const canceled = controller.acquire(
                sender,
                { cycleId: 'cycle-cancel', workload: 'scan-cleanup-preview' },
                { senderFrame: sender.mainFrame, signal: abort3.signal },
            );
            expect(broker.getSnapshot().queued).toBe(1);
            abort3.abort();
            await expect(canceled).rejects.toMatchObject({ name: 'AbortError' });
            expect(broker.getSnapshot().queued).toBe(0);
            expect(controller.hasActiveWork()).toBe(false);
            blocker2.release();
        } finally {
            controller.dispose();
        }
    });

    it('slides idle retained DjVu decoder to parked memory, resumes atomically, and reclaims under global memory pressure', async () => {
        const broker = createLowHostBroker();
        const reclaimEvents: IRendererHeavyWorkReclaimEvent[] = [];
        const controller = new RendererHeavyWorkController({
            broker,
            sendReclaimEvent: (_sender, event) => {
                reclaimEvents.push(event);
            },
        });
        const sender = createFakeSender(3);

        try {
            const first = await controller.acquire(
                sender,
                { cycleId: 'cycle-djvu-1', workload: 'djvu-decode' },
                { senderFrame: sender.mainFrame },
            );
            await controller.release(
                sender,
                { cycleId: first.cycleId, leaseId: first.leaseId, retainDjvuDecoder: true },
                { senderFrame: sender.mainFrame },
            );

            expect(controller.hasActiveWork()).toBe(false);
            expect(controller.getSnapshot()).toMatchObject({ activeWindows: 0, parkedWindows: 1 });
            expect(broker.getSnapshot()).toMatchObject({
                used: {
                    cpuTokens: 0,
                    estimatedResidentBytes: RENDERER_HEAVY_WORK_PARKED_DJVU_BYTES,
                    nativeProcesses: 0,
                    ioWeight: 0,
                },
                parked: { tokens: 1, standaloneBytes: RENDERER_HEAVY_WORK_PARKED_DJVU_BYTES },
            });

            // Resume atomically from parked into the next busy cycle.
            const second = await controller.acquire(
                sender,
                { cycleId: 'cycle-djvu-2', workload: 'djvu-decode' },
                { senderFrame: sender.mainFrame },
            );
            expect(second.generation).toBeGreaterThan(first.generation);
            expect(broker.getSnapshot()).toMatchObject({
                used: RENDERER_HEAVY_WORK_RESOURCES,
                parked: { tokens: 0, standaloneBytes: 0 },
            });

            // Slide back to parked again.
            await controller.release(
                sender,
                { cycleId: second.cycleId, leaseId: second.leaseId, retainDjvuDecoder: true },
                { senderFrame: sender.mainFrame },
            );
            expect(broker.getSnapshot().parked.standaloneBytes).toBe(RENDERER_HEAVY_WORK_PARKED_DJVU_BYTES);

            // Queue a 2 GiB native job: it cannot fit alongside 256 MiB parked, so broker triggers memory reclaimer.
            const waitingBulk = broker.acquire({
                ownerId: 'export-1',
                kind: 'export',
                priority: 'user',
                memoryAdmissionTimeoutMs: null,
                resources: { cpuTokens: 1, estimatedResidentBytes: 2 * GIB, nativeProcesses: 1, ioWeight: 1 },
            });
            expect(reclaimEvents).toEqual([
                {
                    cycleId: second.cycleId,
                    leaseId: second.leaseId,
                    generation: second.generation,
                },
            ]);
            // Parked charge stays held until the renderer acknowledges termination with retainDjvuDecoder: false.
            expect(broker.getSnapshot()).toMatchObject({
                queued: 1,
                parked: { tokens: 1, standaloneBytes: RENDERER_HEAVY_WORK_PARKED_DJVU_BYTES },
            });

            // Stale release for the superseded first cycle is a no-op.
            await expect(
                controller.release(
                    sender,
                    { cycleId: first.cycleId, leaseId: first.leaseId, retainDjvuDecoder: false },
                    { senderFrame: sender.mainFrame },
                ),
            ).resolves.toBe(false);

            // Matching acknowledgment releases the parked charge and immediately admits the waiting bulk job.
            await expect(
                controller.release(
                    sender,
                    { cycleId: second.cycleId, leaseId: second.leaseId, retainDjvuDecoder: false },
                    { senderFrame: sender.mainFrame },
                ),
            ).resolves.toBe(true);
            const bulkLease = await waitingBulk;
            expect(broker.getSnapshot().parked).toEqual({ tokens: 0, standaloneBytes: 0, attachedBytes: 0 });
            bulkLease.release();
            expect(broker.getSnapshot().active).toBe(0);
        } finally {
            controller.dispose();
        }
    });

    it('fences on cross-document main-frame navigation, crash, and destroy, while ignoring subframe and same-document navigation', async () => {
        const broker = createLowHostBroker();
        const controller = new RendererHeavyWorkController({ broker });
        const sender = createFakeSender(4);

        try {
            const grant = await controller.acquire(
                sender,
                { cycleId: 'cycle-nav', workload: 'scan-cleanup-preview' },
                { senderFrame: sender.mainFrame },
            );
            const activeRun = controller.getActiveRunContext(sender, {
                leaseId: grant.leaseId,
                senderFrame: sender.mainFrame,
            })!;

            // Subframe navigation and same-document (in-place) navigation never release the lease.
            sender.emitNavigation(false, false);
            sender.emitNavigation(true, true);
            expect(activeRun.isCurrent()).toBe(true);
            expect(broker.getSnapshot().active).toBe(1);

            // Cross-document main-frame navigation start fences new work and aborts native children,
            // while keeping the broker charge intact until navigation actually commits.
            sender.emitNavigation(false, true);
            await flushMicrotasks();
            expect(activeRun.isCurrent()).toBe(false);
            expect(activeRun.signal.aborted).toBe(true);
            expect(controller.getActiveRunContext(sender, { leaseId: grant.leaseId })).toBeNull();
            expect(broker.getSnapshot().active).toBe(1);
            await expect(
                controller.acquire(sender, { cycleId: 'cycle-during-nav', workload: 'djvu-decode' }, { senderFrame: sender.mainFrame }),
            ).rejects.toMatchObject({ name: 'AbortError' });

            // Committing the navigation releases the old document's broker charge.
            sender.emitNavigationCommit();
            await flushMicrotasks();
            expect(broker.getSnapshot().active).toBe(0);

            // Late release from the pre-reload generation is a no-op.
            await expect(
                controller.release(
                    sender,
                    { cycleId: grant.cycleId, leaseId: grant.leaseId, retainDjvuDecoder: true },
                    { senderFrame: sender.mainFrame },
                ),
            ).resolves.toBe(false);

            // Surviving or reloaded document can acquire fresh work on the new epoch.
            const reloaded = await controller.acquire(
                sender,
                { cycleId: 'cycle-after-reload', workload: 'djvu-decode' },
                { senderFrame: sender.mainFrame },
            );
            await controller.release(
                sender,
                { cycleId: reloaded.cycleId, leaseId: reloaded.leaseId, retainDjvuDecoder: true },
                { senderFrame: sender.mainFrame },
            );
            expect(broker.getSnapshot().parked.standaloneBytes).toBe(RENDERER_HEAVY_WORK_PARKED_DJVU_BYTES);

            // Render-process crash releases parked memory too.
            sender.emitCrash();
            expect(broker.getSnapshot()).toMatchObject({ active: 0, parked: { tokens: 0, standaloneBytes: 0 } });

            // Window destroy releases active lease immediately.
            const beforeDestroy = await controller.acquire(
                sender,
                { cycleId: 'cycle-destroy', workload: 'renderer-heavy' },
                { senderFrame: sender.mainFrame },
            );
            expect(beforeDestroy.generation).toBeGreaterThan(reloaded.generation);
            sender.emitDestroy();
            await flushMicrotasks();
            expect(broker.getSnapshot().active).toBe(0);

            // Destroyed sender or subframe / null senderFrame cannot acquire.
            await expect(controller.acquire(sender, { cycleId: 'after-destroy', workload: 'renderer-heavy' })).rejects.toThrow('destroyed');

            const healthy = createFakeSender(5);
            const subframe: IRendererHeavyWorkFrame = { processId: 50, routingId: 99, url: 'evb-viewer://app/sub' };
            await expect(
                controller.acquire(healthy, { cycleId: 'subframe-call', workload: 'renderer-heavy' }, { senderFrame: subframe }),
            ).rejects.toThrow('top-level main frame');
            await expect(
                controller.acquire(healthy, { cycleId: 'null-frame-call', workload: 'renderer-heavy' }, { senderFrame: null }),
            ).rejects.toThrow('unavailable');
        } finally {
            controller.dispose();
        }
    });

    it('keeps native child termination-proof charge independent after window destroy or release', async () => {
        const broker = createLowHostBroker();
        const controller = new RendererHeavyWorkController({ broker });
        const sender = createFakeSender(6);

        try {
            const grant = await controller.acquire(
                sender,
                { cycleId: 'cycle-native-child', workload: 'scan-cleanup-preview' },
                { senderFrame: sender.mainFrame },
            );
            const activeRun = controller.getActiveRunContext(sender, {
                leaseId: grant.leaseId,
                senderFrame: sender.mainFrame,
            })!;
            const nativeChildExit = Promise.withResolvers<boolean>();
            activeRun.brokerRun.onTerminationProof(nativeChildExit.promise);

            // Destroying the window retires renderer state immediately, while broker retains the
            // working charge until the native child proves gone.
            sender.emitDestroy();
            await Promise.resolve();
            expect(controller.hasActiveWork()).toBe(false);
            expect(broker.getSnapshot()).toMatchObject({
                active: 1,
                used: RENDERER_HEAVY_WORK_RESOURCES,
            });

            nativeChildExit.resolve(true);
            await nativeChildExit.promise;
            await flushMicrotasks();
            expect(broker.getSnapshot()).toMatchObject({
                active: 0,
                used: { cpuTokens: 0, estimatedResidentBytes: 0, nativeProcesses: 0, ioWeight: 0 },
            });
        } finally {
            controller.dispose();
        }
    });

    it('prevents oversubscription at 2c/4 GiB across two windows and a concurrent native conversion', async () => {
        const broker = createLowHostBroker();
        const controller = new RendererHeavyWorkController({ broker });
        const windowA = createFakeSender(10);
        const windowB = createFakeSender(11);

        try {
            // Native conversion holds the 1 bulk CPU + 1 bulk native process + 1 GiB memory + 2 I/O.
            const conversion = await broker.acquire({
                ownerId: 'scan-cleanup:conversion',
                kind: 'scan-cleanup-conversion',
                priority: 'user',
                memoryAdmissionTimeoutMs: null,
                resources: { cpuTokens: 1, estimatedResidentBytes: 1 * GIB, nativeProcesses: 1, ioWeight: 2 },
            });

            // Window A bursts into the single heavy-interactive CPU/process slot while staying within bulk memory/I/O.
            const grantA = await controller.acquire(
                windowA,
                { cycleId: 'win-a-1', workload: 'scan-cleanup-preview' },
                { senderFrame: windowA.mainFrame },
            );
            expect(broker.getSnapshot()).toMatchObject({
                active: 2,
                queued: 0,
                used: {
                    cpuTokens: 2,
                    estimatedResidentBytes: 1 * GIB + 512 * MIB,
                    nativeProcesses: 2,
                    ioWeight: 3,
                },
            });

            // Window B must queue behind the single heavy-interactive burst limit so the second
            // lightweight interactive slot stays free and CPU/memory never oversubscribe.
            const grantBPromise = controller.acquire(
                windowB,
                { cycleId: 'win-b-1', workload: 'djvu-decode' },
                { senderFrame: windowB.mainFrame },
            );
            await Promise.resolve();
            expect(broker.getSnapshot().queued).toBe(1);
            expect(controller.getSnapshot().pendingClaims).toBe(1);

            // A lightweight interactive open can still run in the remaining interactive reserve slot!
            const quickOpen = await broker.acquire({
                ownerId: 'open:12',
                kind: 'pdf-open',
                priority: 'visible',
                admissionClass: 'interactive',
                memoryAdmissionTimeoutMs: null,
                resources: { cpuTokens: 1, estimatedResidentBytes: 128 * MIB, nativeProcesses: 1, ioWeight: 1 },
            });
            quickOpen.release();

            // Releasing Window A immediately admits Window B while conversion continues.
            await controller.release(
                windowA,
                { cycleId: grantA.cycleId, leaseId: grantA.leaseId, retainDjvuDecoder: false },
                { senderFrame: windowA.mainFrame },
            );
            const grantB = await grantBPromise;
            expect(grantB.cycleId).toBe('win-b-1');
            expect(broker.getSnapshot()).toMatchObject({ active: 2, queued: 0 });

            await controller.release(
                windowB,
                { cycleId: grantB.cycleId, leaseId: grantB.leaseId, retainDjvuDecoder: false },
                { senderFrame: windowB.mainFrame },
            );
            conversion.release();
            expect(broker.getSnapshot()).toMatchObject({ active: 0, queued: 0 });
        } finally {
            controller.dispose();
        }
    });

    it('releases an orphaned lease when renderer aborts after main grant before IPC reply arrives', async () => {
        const broker = createLowHostBroker();
        const controller = new RendererHeavyWorkController({ broker });
        const sender = createFakeSender(20);
        const replyGate = Promise.withResolvers<void>();
        const bridge: IDesktopRendererHeavyWorkBridge = {
            acquireRendererHeavyWork: async (request, options) => {
                // Main finishes granting before the IPC reply reaches the renderer.
                const granted = await controller.acquire(sender, request, { senderFrame: sender.mainFrame });
                return new Promise((resolve, reject) => {
                    const onAbort = () => reject(new DOMException('IPC invoke aborted', 'AbortError'));
                    if (options?.signal?.aborted) {
                        onAbort();
                        return;
                    }
                    options?.signal?.addEventListener('abort', onAbort, { once: true });
                    void replyGate.promise.then(() => {
                        options?.signal?.removeEventListener('abort', onAbort);
                        resolve(granted);
                    });
                });
            },
            releaseRendererHeavyWork: (request) => controller.release(sender, request, { senderFrame: sender.mainFrame }),
        };
        const client = new RendererHeavyWorkClient(() => bridge);

        try {
            const abortController = new AbortController();
            const firstAcquire = client.acquire('djvu-decode', { signal: abortController.signal });
            await flushMicrotasks();
            // Main already granted the lease even though the renderer has not received the reply yet.
            expect(broker.getSnapshot().active).toBe(1);

            abortController.abort();
            await expect(firstAcquire).rejects.toMatchObject({ name: 'AbortError' });
            await flushMicrotasks();

            // Best-effort cycleId release without leaseId must have freed the orphaned lease.
            expect(broker.getSnapshot()).toMatchObject({ active: 0, queued: 0 });
            expect(controller.hasActiveWork()).toBe(false);

            // Subsequent work in the same window must acquire cleanly without queueing forever.
            replyGate.resolve();
            const nextHold = await client.acquire('scan-cleanup-preview');
            expect(broker.getSnapshot()).toMatchObject({ active: 1, queued: 0 });

            // A mismatched cycleId without leaseId must never release a different active cycle.
            await expect(
                controller.release(sender, { cycleId: 'unrelated-cycle', retainDjvuDecoder: false }, { senderFrame: sender.mainFrame }),
            ).resolves.toBe(false);
            expect(broker.getSnapshot().active).toBe(1);

            await nextHold.release();
            expect(broker.getSnapshot()).toMatchObject({ active: 0, queued: 0 });
        } finally {
            client.reset();
            controller.dispose();
        }
    });

    it('never strands parked DjVu memory when a queued native job triggers immediate reclaim during idle release', async () => {
        const broker = createLowHostBroker();
        const reclaimListeners = new Set<(event: IRendererHeavyWorkReclaimEvent) => void>();
        const controller = new RendererHeavyWorkController({
            broker,
            sendReclaimEvent: (_sender, event) => {
                for (const listener of [...reclaimListeners]) {
                    listener(event);
                }
            },
        });
        const sender = createFakeSender(21);
        const bridge: IDesktopRendererHeavyWorkBridge = {
            acquireRendererHeavyWork: (request, options) =>
                controller.acquire(sender, request, { senderFrame: sender.mainFrame, signal: options?.signal }),
            releaseRendererHeavyWork: (request) => controller.release(sender, request, { senderFrame: sender.mainFrame }),
            onRendererHeavyWorkReclaim: (callback) => {
                reclaimListeners.add(callback);
                return () => {
                    reclaimListeners.delete(callback);
                };
            },
        };
        const client = new RendererHeavyWorkClient(() => bridge);

        try {
            const terminated = vi.fn();
            let unregister = () => {};
            unregister = client.registerRetainedDjvuDecoder({
                terminate() {
                    terminated();
                    unregister();
                },
            });

            const hold = await client.acquire('djvu-decode');
            // Queue a 2 GiB native job BEFORE the renderer releases with retainDjvuDecoder: true.
            const waitingNative = broker.acquire({
                ownerId: 'scan-cleanup:conversion',
                kind: 'scan-cleanup-conversion',
                priority: 'user',
                memoryAdmissionTimeoutMs: null,
                resources: { cpuTokens: 1, estimatedResidentBytes: 2 * GIB, nativeProcesses: 1, ioWeight: 1 },
            });
            expect(broker.getSnapshot().queued).toBe(1);

            // Idle release parks 256 MiB while native work is already waiting; deferred reclaim
            // must reach the renderer after the release reply and free all 256 MiB immediately.
            await hold.release();
            const nativeLease = await waitingNative;

            expect(terminated).toHaveBeenCalledOnce();
            expect(broker.getSnapshot().parked).toEqual({ tokens: 0, standaloneBytes: 0, attachedBytes: 0 });
            expect(client.getSnapshot().parkedLease).toBeNull();
            nativeLease.release();
            expect(broker.getSnapshot()).toMatchObject({ active: 0, queued: 0 });
        } finally {
            client.reset();
            controller.dispose();
        }
    });

    it('keeps active and parked charges intact when navigation is canceled and blocks fresh work until old work retires', async () => {
        const broker = createLowHostBroker();
        const controller = new RendererHeavyWorkController({ broker });
        const sender = createFakeSender(22);

        try {
            const activeGrant = await controller.acquire(
                sender,
                { cycleId: 'cycle-nav-cancel-active', workload: 'djvu-decode' },
                { senderFrame: sender.mainFrame },
            );
            const activeRun = controller.getActiveRunContext(sender, {
                leaseId: activeGrant.leaseId,
                senderFrame: sender.mainFrame,
            })!;

            // Start navigation -> fences new acquires & aborts native children, but preserves active broker charge.
            sender.emitNavigation(false, true);
            expect(activeRun.isCurrent()).toBe(false);
            expect(activeRun.signal.aborted).toBe(true);
            expect(broker.getSnapshot().active).toBe(1);

            // Cancel navigation -> surviving document still holds its broker charge and cannot acquire a second lease yet.
            sender.emitNavigationFail(true);
            await flushMicrotasks();
            expect(broker.getSnapshot().active).toBe(1);
            await expect(
                controller.acquire(sender, { cycleId: 'cycle-before-retire', workload: 'djvu-decode' }, { senderFrame: sender.mainFrame }),
            ).rejects.toMatchObject({ name: 'AbortError' });

            // Once the surviving document explicitly releases its fenced work, fresh work is allowed again.
            await expect(
                controller.release(
                    sender,
                    { cycleId: activeGrant.cycleId, leaseId: activeGrant.leaseId, retainDjvuDecoder: false },
                    { senderFrame: sender.mainFrame },
                ),
            ).resolves.toBe(true);
            expect(broker.getSnapshot().active).toBe(0);

            const secondGrant = await controller.acquire(
                sender,
                { cycleId: 'cycle-nav-cancel-parked', workload: 'djvu-decode' },
                { senderFrame: sender.mainFrame },
            );
            await controller.release(
                sender,
                { cycleId: secondGrant.cycleId, leaseId: secondGrant.leaseId, retainDjvuDecoder: true },
                { senderFrame: sender.mainFrame },
            );
            expect(broker.getSnapshot().parked.standaloneBytes).toBe(RENDERER_HEAVY_WORK_PARKED_DJVU_BYTES);

            // Navigation start + cancel via did-stop-loading preserves the parked 256 MiB charge.
            sender.emitNavigation(false, true);
            expect(broker.getSnapshot().parked.standaloneBytes).toBe(RENDERER_HEAVY_WORK_PARKED_DJVU_BYTES);
            await expect(
                controller.acquire(sender, { cycleId: 'cycle-fenced-parked', workload: 'djvu-decode' }, { senderFrame: sender.mainFrame }),
            ).rejects.toMatchObject({ name: 'AbortError' });

            sender.emitStopLoading();
            expect(broker.getSnapshot().parked.standaloneBytes).toBe(RENDERER_HEAVY_WORK_PARKED_DJVU_BYTES);

            // Committing a subsequent navigation drops the parked charge immediately.
            sender.emitNavigation(false, true);
            sender.emitNavigationCommit();
            expect(broker.getSnapshot().parked).toEqual({ tokens: 0, standaloneBytes: 0, attachedBytes: 0 });
        } finally {
            controller.dispose();
        }
    });

    it('reconciles parked DjVu memory across pending native termination proofs without leaking on next acquire or dispose', async () => {
        const broker = createLowHostBroker();
        const controller = new RendererHeavyWorkController({ broker });
        const sender = createFakeSender(23);

        try {
            // Occupy 1.5 GiB of the 2 GiB bulk memory budget so cycle-2 MUST resume cycle-1's
            // parked 256 MiB token rather than double-charging 256 MiB + 512 MiB.
            const siblingBulk = await broker.acquire({
                ownerId: 'other-work',
                kind: 'export',
                priority: 'user',
                memoryAdmissionTimeoutMs: null,
                resources: { cpuTokens: 1, estimatedResidentBytes: 1536 * MIB, nativeProcesses: 1, ioWeight: 1 },
            });

            const first = await controller.acquire(
                sender,
                { cycleId: 'cycle-proof-1', workload: 'scan-cleanup-preview' },
                { senderFrame: sender.mainFrame },
            );
            const activeRun = controller.getActiveRunContext(sender, {
                leaseId: first.leaseId,
                senderFrame: sender.mainFrame,
            })!;
            const nativeChildExit = Promise.withResolvers<boolean>();
            activeRun.brokerRun.onTerminationProof(nativeChildExit.promise);

            // Release cycle-1 with retainDjvuDecoder: true while native child proof is still pending.
            await controller.release(
                sender,
                { cycleId: first.cycleId, leaseId: first.leaseId, retainDjvuDecoder: true },
                { senderFrame: sender.mainFrame },
            );

            // Start cycle-2 before the native termination proof resolves.
            const secondPromise = controller.acquire(
                sender,
                { cycleId: 'cycle-proof-2', workload: 'djvu-decode' },
                { senderFrame: sender.mainFrame },
            );
            await flushMicrotasks();

            // Resolve native termination proof: cycle-1's staged token becomes standalone and cycle-2
            // immediately resumes it without leaving any orphaned 256 MiB token behind.
            nativeChildExit.resolve(true);
            const second = await secondPromise;
            expect(second.cycleId).toBe('cycle-proof-2');
            expect(broker.getSnapshot().parked).toEqual({ tokens: 0, standaloneBytes: 0, attachedBytes: 0 });

            // Releasing cycle-2 with retainDjvuDecoder: true must leave exactly ONE 256 MiB parked token.
            await controller.release(
                sender,
                { cycleId: second.cycleId, leaseId: second.leaseId, retainDjvuDecoder: true },
                { senderFrame: sender.mainFrame },
            );
            expect(broker.getSnapshot().parked).toEqual({
                tokens: 1,
                standaloneBytes: RENDERER_HEAVY_WORK_PARKED_DJVU_BYTES,
                attachedBytes: 0,
            });

            // Disposing controller must release every parked byte cleanly.
            controller.dispose();
            siblingBulk.release();
            expect(broker.getSnapshot()).toMatchObject({
                active: 0,
                queued: 0,
                used: { cpuTokens: 0, estimatedResidentBytes: 0, nativeProcesses: 0, ioWeight: 0 },
                parked: { tokens: 0, standaloneBytes: 0, attachedBytes: 0 },
            });
        } finally {
            controller.dispose();
        }

        // Also verify controller disposal while a staged parked token is still waiting on a pending proof.
        const controller2 = new RendererHeavyWorkController({ broker });
        const sender2 = createFakeSender(24);
        try {
            const grant = await controller2.acquire(
                sender2,
                { cycleId: 'cycle-proof-dispose', workload: 'scan-cleanup-preview' },
                { senderFrame: sender2.mainFrame },
            );
            const activeRun = controller2.getActiveRunContext(sender2, {
                leaseId: grant.leaseId,
                senderFrame: sender2.mainFrame,
            })!;
            const exitProof = Promise.withResolvers<boolean>();
            activeRun.brokerRun.onTerminationProof(exitProof.promise);
            await controller2.release(
                sender2,
                { cycleId: grant.cycleId, leaseId: grant.leaseId, retainDjvuDecoder: true },
                { senderFrame: sender2.mainFrame },
            );

            controller2.dispose();
            exitProof.resolve(true);
            await exitProof.promise;
            await flushMicrotasks();
            expect(broker.getSnapshot()).toMatchObject({
                active: 0,
                used: { cpuTokens: 0, estimatedResidentBytes: 0, nativeProcesses: 0, ioWeight: 0 },
                parked: { tokens: 0, standaloneBytes: 0, attachedBytes: 0 },
            });
        } finally {
            controller2.dispose();
        }
    });

    it('releases the main grant when the last waiter aborts after currentCycle assignment and before hold ownership', async () => {
        const broker = createLowHostBroker();
        const controller = new RendererHeavyWorkController({ broker });
        const sender = createFakeSender(25);
        const releaseObserved = Promise.withResolvers<void>();
        const releaseSpy = vi.fn((request) =>
            controller.release(sender, request, { senderFrame: sender.mainFrame }).finally(() => {
                releaseObserved.resolve();
            }),
        );
        const grantReady = Promise.withResolvers<{ cycleId: string; leaseId: string; generation: number }>();
        const rawGrant = Promise.withResolvers<{ cycleId: string; leaseId: string; generation: number }>();
        const bridge: IDesktopRendererHeavyWorkBridge = {
            acquireRendererHeavyWork: (request) => {
                void controller.acquire(sender, request, { senderFrame: sender.mainFrame }).then((granted) => {
                    grantReady.resolve(granted);
                });
                return rawGrant.promise;
            },
            releaseRendererHeavyWork: releaseSpy,
        };
        const client = new RendererHeavyWorkClient(() => bridge);

        try {
            const abortController = new AbortController();
            const acquirePromise = client.acquire('scan-cleanup-preview', { signal: abortController.signal });

            // Wait for main to grant, then release the IPC reply promise and abort on the
            // exact microtask after startPendingAcquire assigns currentCycle and before
            // joinPendingAcquire's fulfillment callback takes a hold.
            const granted = await grantReady.promise;
            const postAssignAbort = rawGrant.promise
                .then(() => undefined)
                .then(() => {
                    const snap = client.getSnapshot();
                    expect(snap.activeLease).not.toBeNull();
                    expect(snap.activeHolds).toBe(0);
                    abortController.abort();
                });
            rawGrant.resolve(granted);
            await postAssignAbort;

            await expect(acquirePromise).rejects.toMatchObject({ name: 'AbortError' });
            await releaseObserved.promise;
            await vi.waitFor(() => expect(client.getSnapshot().pendingRelease).toBe(false));

            expect(releaseSpy).toHaveBeenCalledTimes(1);
            expect(client.getSnapshot()).toMatchObject({ activeHolds: 0, activeLease: null, pendingRelease: false });
            expect(broker.getSnapshot()).toMatchObject({ active: 0, queued: 0 });
            expect(controller.hasActiveWork()).toBe(false);
        } finally {
            client.reset();
            controller.dispose();
        }
    });

    it('buffers parked DjVu reclaim during an in-flight acquire and evicts plus acknowledges when that acquire cancels before grant', async () => {
        const broker = createLowHostBroker();
        const reclaimListeners = new Set<(event: IRendererHeavyWorkReclaimEvent) => void>();
        const controller = new RendererHeavyWorkController({
            broker,
            sendReclaimEvent: (_sender, event) => {
                for (const listener of [...reclaimListeners]) {
                    listener(event);
                }
            },
        });
        const sender = createFakeSender(26);
        let gateNextAcquire = false;
        const acquireGate = Promise.withResolvers<void>();
        const releaseRequests: Array<{ cycleId: string; leaseId?: string | undefined; retainDjvuDecoder: boolean }> = [];
        const bridge: IDesktopRendererHeavyWorkBridge = {
            acquireRendererHeavyWork: async (request, options) => {
                if (gateNextAcquire) {
                    await new Promise<void>((resolve, reject) => {
                        const onAbort = () => reject(new DOMException('IPC invoke aborted', 'AbortError'));
                        if (options?.signal?.aborted) {
                            onAbort();
                            return;
                        }
                        options?.signal?.addEventListener('abort', onAbort, { once: true });
                        void acquireGate.promise.then(() => {
                            options?.signal?.removeEventListener('abort', onAbort);
                            resolve();
                        });
                    });
                }
                return controller.acquire(sender, request, { senderFrame: sender.mainFrame, signal: options?.signal });
            },
            releaseRendererHeavyWork: (request) => {
                releaseRequests.push(request);
                return controller.release(sender, request, { senderFrame: sender.mainFrame });
            },
            onRendererHeavyWorkReclaim: (callback) => {
                reclaimListeners.add(callback);
                return () => {
                    reclaimListeners.delete(callback);
                };
            },
        };
        const client = new RendererHeavyWorkClient(() => bridge);

        try {
            const terminated = vi.fn();
            let unregister = () => {};
            unregister = client.registerRetainedDjvuDecoder({
                terminate() {
                    terminated();
                    unregister();
                },
            });

            // Park 256 MiB for DjVu cycle 1.
            const djvuHold = await client.acquire('djvu-decode');
            await djvuHold.release();
            expect(broker.getSnapshot().parked.standaloneBytes).toBe(RENDERER_HEAVY_WORK_PARKED_DJVU_BYTES);
            const parkedCycleId = client.getSnapshot().parkedLease!.cycleId;

            // Start a preview acquire that is still in flight to main (pendingAcquire !== null).
            gateNextAcquire = true;
            const previewAbort = new AbortController();
            const pendingPreview = client.acquire('scan-cleanup-preview', { signal: previewAbort.signal });
            await Promise.resolve();
            expect(client.getSnapshot().pendingAcquire).toBe(true);

            // Main experiences memory pressure before receiving the preview acquire and emits reclaim.
            const waitingBulk = broker.acquire({
                ownerId: 'bulk-pressure',
                kind: 'scan-cleanup-conversion',
                priority: 'user',
                memoryAdmissionTimeoutMs: null,
                resources: { cpuTokens: 1, estimatedResidentBytes: 2 * GIB, nativeProcesses: 1, ioWeight: 1 },
            });
            expect(broker.getSnapshot().queued).toBe(1);
            // Reclaim was buffered while pendingAcquire is in flight (not yet evicted).
            expect(terminated).not.toHaveBeenCalled();

            // Cancel the pending preview acquire before main grants it: buffered reclaim must now evict + ack.
            previewAbort.abort();
            await expect(pendingPreview).rejects.toMatchObject({ name: 'AbortError' });
            const bulkLease = await waitingBulk;
            await flushMicrotasks();

            expect(terminated).toHaveBeenCalledOnce();
            expect(releaseRequests.some((req) => req.cycleId === parkedCycleId && req.retainDjvuDecoder === false)).toBe(true);
            expect(broker.getSnapshot().parked).toEqual({ tokens: 0, standaloneBytes: 0, attachedBytes: 0 });
            expect(client.getSnapshot().parkedLease).toBeNull();
            bulkLease.release();
        } finally {
            acquireGate.resolve();
            client.reset();
            controller.dispose();
        }
    });

    it('clears scan-cleanup-preview workload immediately on preview hold release while DjVu keeps the shared lease, and on navigation fence', async () => {
        const broker = createLowHostBroker();
        const controller = new RendererHeavyWorkController({ broker });
        const sender = createFakeSender(27);
        const bridge: IDesktopRendererHeavyWorkBridge = {
            acquireRendererHeavyWork: (request, options) =>
                controller.acquire(sender, request, { senderFrame: sender.mainFrame, signal: options?.signal }),
            releaseRendererHeavyWork: (request) => controller.release(sender, request, { senderFrame: sender.mainFrame }),
        };
        const client = new RendererHeavyWorkClient(() => bridge);

        try {
            // Case 1: DjVu holds the shared cycle; preview joins and then finishes while DjVu remains active.
            const djvuHold = await client.acquire('djvu-decode');
            expect(controller.hasActiveWork('djvu-decode')).toBe(true);
            expect(controller.hasActiveWork('scan-cleanup-preview')).toBe(false);

            const previewHold = await client.acquire('scan-cleanup-preview');
            await flushMicrotasks();
            expect(controller.hasActiveWork('scan-cleanup-preview')).toBe(true);

            await previewHold.release();
            expect(controller.hasActiveWork('scan-cleanup-preview')).toBe(false);
            expect(controller.hasActiveWork('djvu-decode')).toBe(true);
            expect(controller.hasActiveWork()).toBe(true);
            expect(broker.getSnapshot().active).toBe(1);

            // Re-acquiring preview on the same shared cycle re-marks it active, and releasing clears it again.
            const secondPreviewHold = await client.acquire('scan-cleanup-preview');
            await flushMicrotasks();
            expect(controller.hasActiveWork('scan-cleanup-preview')).toBe(true);
            await secondPreviewHold.release();
            expect(controller.hasActiveWork('scan-cleanup-preview')).toBe(false);
            await djvuHold.release();
            expect(broker.getSnapshot().active).toBe(0);

            // Case 2: Preview starts the cycle first, DjVu joins second, then preview finishes first.
            const firstPreview = await client.acquire('scan-cleanup-preview');
            const secondDjvu = await client.acquire('djvu-decode');
            expect(controller.hasActiveWork('scan-cleanup-preview')).toBe(true);
            await firstPreview.release();
            expect(controller.hasActiveWork('scan-cleanup-preview')).toBe(false);
            expect(broker.getSnapshot().active).toBe(1);
            await secondDjvu.release();
            expect(broker.getSnapshot().active).toBe(0);

            // Case 3: Navigation-fenced preview cycle clears hasActiveWork('scan-cleanup-preview') immediately
            // even while the broker retains the window lease until commit.
            const fencedPreview = await client.acquire('scan-cleanup-preview');
            expect(controller.hasActiveWork('scan-cleanup-preview')).toBe(true);
            sender.emitNavigation(false, true);
            expect(broker.getSnapshot().active).toBe(1);
            expect(controller.hasActiveWork('scan-cleanup-preview')).toBe(false);
            expect(controller.hasActiveWork()).toBe(false);
            sender.emitNavigationCommit();
            await fencedPreview.release();
            expect(broker.getSnapshot().active).toBe(0);
        } finally {
            client.reset();
            controller.dispose();
        }
    });

    it('clears scan-cleanup-preview immediately when a queued preview aborts while a shared DjVu acquire is still pending broker grant', async () => {
        const broker = createLowHostBroker();
        const controller = new RendererHeavyWorkController({ broker });
        const sender = createFakeSender(28);
        let forwardSignal = true;
        const bridge: IDesktopRendererHeavyWorkBridge = {
            acquireRendererHeavyWork: (request, options) =>
                controller.acquire(sender, request, {
                    senderFrame: sender.mainFrame,
                    ...(forwardSignal ? { signal: options?.signal } : {}),
                }),
            releaseRendererHeavyWork: (request) => controller.release(sender, request, { senderFrame: sender.mainFrame }),
        };
        const client = new RendererHeavyWorkClient(() => bridge);

        const blocker = await broker.acquire({
            ownerId: 'conversion-blocker',
            kind: 'scan-cleanup-conversion',
            priority: 'user',
            memoryAdmissionTimeoutMs: null,
            resources: { cpuTokens: 1, estimatedResidentBytes: 2 * GIB, nativeProcesses: 1, ioWeight: 1 },
        });

        try {
            // 1. DjVu starts queued acquire (broker grant held pending by blocker).
            const djvuPromise = client.acquire('djvu-decode');
            await flushMicrotasks();
            expect(broker.getSnapshot()).toMatchObject({ active: 1, queued: 1 });
            expect(controller.hasActiveWork('djvu-decode')).toBe(true);
            expect(controller.hasActiveWork('scan-cleanup-preview')).toBe(false);

            // 2. Preview joins the pending DjVu cycle -> main immediately reports scan-cleanup-preview active.
            const previewAbort = new AbortController();
            const previewPromise = client.acquire('scan-cleanup-preview', { signal: previewAbort.signal });
            await flushMicrotasks();
            expect(controller.hasActiveWork('scan-cleanup-preview')).toBe(true);

            // 3. Preview aborts while DjVu is STILL waiting for broker grant ->
            //    scan-cleanup-preview clears immediately BEFORE DjVu is granted.
            previewAbort.abort();
            await expect(previewPromise).rejects.toMatchObject({ name: 'AbortError' });
            await flushMicrotasks();
            expect(controller.hasActiveWork('scan-cleanup-preview')).toBe(false);
            expect(controller.hasActiveWork('djvu-decode')).toBe(true);
            expect(broker.getSnapshot()).toMatchObject({ active: 1, queued: 1 });

            // 4. Even on a transport that drops acquire signal forwarding, workload retirement is not
            //    blocked behind the pending acquire reply and still clears scan-cleanup-preview before grant.
            forwardSignal = false;
            const previewAbort2 = new AbortController();
            const previewPromise2 = client.acquire('scan-cleanup-preview', { signal: previewAbort2.signal });
            await flushMicrotasks();
            expect(controller.hasActiveWork('scan-cleanup-preview')).toBe(true);
            previewAbort2.abort();
            await expect(previewPromise2).rejects.toMatchObject({ name: 'AbortError' });
            await flushMicrotasks();
            expect(controller.hasActiveWork('scan-cleanup-preview')).toBe(false);
            forwardSignal = true;

            // 5. Grant DjVu -> scan-cleanup-preview stays cleared while DjVu holds the lease.
            blocker.release();
            const djvuHold = await djvuPromise;
            expect(controller.hasActiveWork('scan-cleanup-preview')).toBe(false);
            expect(controller.hasActiveWork('djvu-decode')).toBe(true);
            expect(broker.getSnapshot()).toMatchObject({ active: 1, queued: 0 });

            await djvuHold.release();
            expect(broker.getSnapshot()).toMatchObject({ active: 0, queued: 0 });
            expect(controller.hasActiveWork()).toBe(false);
        } finally {
            blocker.release();
            client.reset();
            controller.dispose();
        }
    });

    it('keeps the replacement main frame registered in window state when the main frame swaps without a navigation event', async () => {
        const broker = createLowHostBroker();
        const controller = new RendererHeavyWorkController({ broker });
        const sender = createFakeSender(29);

        try {
            const frame1 = sender.mainFrame!;
            const firstGrant = await controller.acquire(
                sender,
                { cycleId: 'cycle-frame-1', workload: 'scan-cleanup-preview' },
                { senderFrame: frame1 },
            );
            const firstRun = controller.getActiveRunContext(sender, { leaseId: firstGrant.leaseId, senderFrame: frame1 });
            expect(firstRun?.isCurrent()).toBe(true);

            // Swap mainFrame without emitting a navigation event while frame1 holds the only active claim.
            const frame2 = { frameTreeNodeId: 2, processId: 201, routingId: 29, url: 'evb-viewer://app/replacement' };
            (sender as { mainFrame: typeof frame2 }).mainFrame = frame2;

            const secondGrant = await controller.acquire(
                sender,
                { cycleId: 'cycle-frame-2', workload: 'scan-cleanup-preview' },
                { senderFrame: frame2 },
            );
            expect(firstRun?.isCurrent()).toBe(false);

            // Replacement frame's lease MUST remain registered so lookup succeeds and release returns true.
            const secondRun = controller.getActiveRunContext(sender, {
                leaseId: secondGrant.leaseId,
                generation: secondGrant.generation,
                senderFrame: frame2,
            });
            expect(secondRun).not.toBeNull();
            expect(secondRun?.isCurrent()).toBe(true);
            await expect(
                controller.release(
                    sender,
                    { cycleId: secondGrant.cycleId, leaseId: secondGrant.leaseId, retainDjvuDecoder: false },
                    { senderFrame: frame2 },
                ),
            ).resolves.toBe(true);
            expect(broker.getSnapshot().active).toBe(0);
        } finally {
            controller.dispose();
        }
    });

    it('keeps unproven-termination memory charged without blocking unrelated future work in the same window via perOwnerLimit', async () => {
        // Multi-slot broker with spare capacity so the only thing that could block unrelated
        // future work in the same window is perOwnerLimit: 1 on a retained unproven lease.
        const broker = new JobBroker(
            {
                cpuTokens: 2,
                estimatedResidentBytes: 2 * GIB,
                nativeProcesses: 2,
                ioWeight: 2,
            },
            {
                maxInteractiveJobResources: MAIN_JOB_BROKER_MAX_INTERACTIVE_JOB_RESOURCES,
                interactiveReserve: MAIN_JOB_BROKER_INTERACTIVE_RESERVE,
            },
        );
        const controller = new RendererHeavyWorkController({ broker });
        const sender = createFakeSender(30);

        try {
            const firstGrant = await controller.acquire(
                sender,
                { cycleId: 'cycle-unproven-preview', workload: 'scan-cleanup-preview' },
                { senderFrame: sender.mainFrame },
            );
            const firstRun = controller.getActiveRunContext(sender, {
                leaseId: firstGrant.leaseId,
                generation: firstGrant.generation,
                senderFrame: sender.mainFrame,
            })!;
            const unprovenProof = Promise.withResolvers<boolean>();
            firstRun.brokerRun.onTerminationProof(unprovenProof.promise);

            // Release the preview while its native probe cannot prove termination -> proof resolves false.
            const releasePromise = controller.release(
                sender,
                { cycleId: firstGrant.cycleId, leaseId: firstGrant.leaseId, retainDjvuDecoder: false },
                { senderFrame: sender.mainFrame },
            );
            unprovenProof.resolve(false);
            await expect(releasePromise).resolves.toBe(true);

            // Broker retains the leaked 512 MiB charge from the unproven probe.
            expect(broker.getSnapshot()).toMatchObject({
                active: 1,
                used: { estimatedResidentBytes: RENDERER_HEAVY_WORK_RESOURCES.estimatedResidentBytes },
            });

            // Subsequent unrelated work in the SAME window (even after reload) must still admit
            // whenever spare broker capacity exists, while preserving the leaked charge.
            sender.emitNavigation(false, true);
            sender.emitNavigationCommit();
            const djvuGrant = await controller.acquire(
                sender,
                { cycleId: 'cycle-djvu-after-unproven', workload: 'djvu-decode' },
                { senderFrame: sender.mainFrame },
            );
            expect(djvuGrant.leaseId).not.toBe(firstGrant.leaseId);
            expect(broker.getSnapshot()).toMatchObject({
                active: 2,
                used: { estimatedResidentBytes: 2 * RENDERER_HEAVY_WORK_RESOURCES.estimatedResidentBytes },
            });
            await expect(
                controller.release(
                    sender,
                    { cycleId: djvuGrant.cycleId, leaseId: djvuGrant.leaseId, retainDjvuDecoder: false },
                    { senderFrame: sender.mainFrame },
                ),
            ).resolves.toBe(true);
            expect(broker.getSnapshot()).toMatchObject({
                active: 1,
                used: { estimatedResidentBytes: RENDERER_HEAVY_WORK_RESOURCES.estimatedResidentBytes },
            });
        } finally {
            controller.dispose();
        }
    });

    it('prevents new acquires from joining a navigation-fenced cycle, releases old parked cycle when last DjVu closes during failed acquire, and rejects acquire after dispose', async () => {
        const broker = createLowHostBroker();
        const reclaimListeners = new Set<(event: IRendererHeavyWorkReclaimEvent) => void>();
        const controller = new RendererHeavyWorkController({
            broker,
            sendReclaimEvent: (_sender, event) => {
                for (const listener of [...reclaimListeners]) {
                    listener(event);
                }
            },
        });
        const sender = createFakeSender(31);
        let failNextAcquire = false;
        const failGate = Promise.withResolvers<void>();
        const releaseCalls: Array<{ cycleId: string; leaseId?: string | undefined; retainDjvuDecoder: boolean }> = [];
        const bridge: IDesktopRendererHeavyWorkBridge = {
            acquireRendererHeavyWork: async (request, options) => {
                if (failNextAcquire) {
                    failNextAcquire = false;
                    await failGate.promise;
                    throw new Error('Transport timeout stripped across contextBridge');
                }
                return controller.acquire(sender, request, { senderFrame: sender.mainFrame, signal: options?.signal });
            },
            releaseRendererHeavyWork: (request) => {
                releaseCalls.push({ ...request });
                return controller.release(sender, request, { senderFrame: sender.mainFrame });
            },
            onRendererHeavyWorkReclaim: (callback) => {
                reclaimListeners.add(callback);
                return () => {
                    reclaimListeners.delete(callback);
                };
            },
        };
        const client = new RendererHeavyWorkClient(() => bridge);

        try {
            // 1. Navigation-fenced active cycle cannot be joined by a new acquire; new acquire waits until
            //    existing hold retires the fenced cycle, then gets a fresh cycle.
            const firstHold = await client.acquire('djvu-decode');
            sender.emitNavigation(false, true);
            sender.emitNavigationFail(true);

            const nextHoldPromise = client.acquire('scan-cleanup-preview');
            await Promise.resolve();
            expect(client.getSnapshot().activeHolds).toBe(1);
            await firstHold.release();
            const nextHold = await nextHoldPromise;
            expect(nextHold.cycleId).not.toBe(firstHold.cycleId);
            await nextHold.release();

            // 2. Last retained DjVu decoder closes while a subsequent acquire fails without local abort ->
            //    old parked cycle is released too instead of remaining stranded.
            const unregister = client.registerRetainedDjvuDecoder({ terminate: () => undefined });
            const djvuHold = await client.acquire('djvu-decode');
            await djvuHold.release();
            expect(client.getSnapshot().parkedLease).not.toBeNull();
            expect(broker.getSnapshot().parked.tokens).toBe(1);

            failNextAcquire = true;
            const failedAcquire = client.acquire('scan-cleanup-preview');
            unregister();
            failGate.resolve();
            await expect(failedAcquire).rejects.toThrow('Transport timeout stripped across contextBridge');
            await vi.waitFor(() => expect(broker.getSnapshot().parked.tokens).toBe(0));
            expect(client.getSnapshot().parkedLease).toBeNull();

            // 3. Disposing the controller rejects acquire() without creating window state.
            controller.dispose();
            await expect(
                controller.acquire(sender, { cycleId: 'cycle-after-dispose', workload: 'djvu-decode' }, { senderFrame: sender.mainFrame }),
            ).rejects.toMatchObject({ name: 'AbortError' });
            expect(controller.getSnapshot()).toEqual({
                activeWindows: 0,
                pendingClaims: 0,
                parkedWindows: 0,
                activeWorkloads: [],
            });
        } finally {
            client.reset();
            controller.dispose();
        }
    });
});
