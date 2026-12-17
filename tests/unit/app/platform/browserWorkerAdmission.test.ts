import { describe, expect, it, vi } from 'vitest';
import { BrowserHeavyWorkerAdmission, resolveBrowserHeavyWorkerLimit } from '@app/platform/browser-api/browserWorkerAdmission';
import {
    DESKTOP_RENDERER_HEAVY_WORK_ENVELOPE_BYTES,
    RendererHeavyWorkClient,
    type IDesktopRendererHeavyWorkBridge,
} from '@app/platform/browser-api/rendererHeavyWork';
import type { IAcquireRendererHeavyWorkResult, IRendererHeavyWorkReclaimEvent } from '@contracts/systemPlatformFeature';

describe('browserHeavyWorkerAdmission', () => {
    it('keeps the interactive reserve free and reclaims an active panel prewarm on demand', () => {
        const admission = new BrowserHeavyWorkerAdmission(() => 2);
        const releaseBatch = admission.tryAcquire('ocr', 'batch')!;
        expect(admission.tryAcquirePanelPrewarm(() => {})).toBeNull();
        releaseBatch();

        const prewarm = admission.tryAcquirePanelPrewarm(() => prewarm?.release());
        expect(prewarm?.state).toBe('active');
        expect(admission.tryAcquirePanelPrewarm(() => {})).toBeNull();
        const releaseForeground = admission.tryAcquire('search')!;
        expect(prewarm?.state).toBe('released');
        expect(admission.snapshot()).toMatchObject({ active: 1, activeResidentBytes: 0 });
        releaseForeground();
    });

    it('evicts a parked panel module when real weighted work needs its memory', async () => {
        const admission = new BrowserHeavyWorkerAdmission(() => 2);
        const drop = () => prewarm?.release();
        const prewarm = admission.tryAcquirePanelPrewarm(drop);
        prewarm?.park(64 * 1024 * 1024, drop);

        const lane = await admission.acquireLane({ category: 'panel-prewarm', estimateBytes: 512 * 1024 * 1024 });
        expect(prewarm?.state).toBe('released');
        expect(admission.snapshot()).toMatchObject({ active: 1, parkedResidentBytes: 0, parkedLanes: 0 });
        lane.release();
    });

    it('enforces the aggregate concurrency cap across OCR, scan cleanup, search, and page ops while reserving an interactive slot', async () => {
        const admission = new BrowserHeavyWorkerAdmission(() => 3);
        const gates = [
            Promise.withResolvers<string>(),
            Promise.withResolvers<string>(),
            Promise.withResolvers<string>(),
            Promise.withResolvers<string>(),
        ];
        const started: string[] = [];

        // With limit=3 and interactive reserve=1, batch tasks can hold at most 2 slots.
        const ocr1 = admission.run({ category: 'ocr', priority: 'batch' }, () => {
            started.push('ocr-1');
            return gates[0]!.promise;
        });
        const cleanup1 = admission.run({ category: 'scan-cleanup', priority: 'batch' }, () => {
            started.push('cleanup-1');
            return gates[1]!.promise;
        });
        const ocrQueued = admission.run({ category: 'ocr', priority: 'batch' }, () => {
            started.push('ocr-2');
            return gates[2]!.promise;
        });

        expect(started).toEqual(['ocr-1', 'cleanup-1']);
        expect(admission.snapshot()).toMatchObject({
            active: 2,
            activeByCategory: { ocr: 1, 'scan-cleanup': 1, search: 0, 'page-ops': 0 },
            queuedInteractive: 0,
            queuedBatch: 1,
            limit: 3,
        });

        // Interactive search claims the reserved 3rd slot immediately without waiting behind queued OCR.
        const search1 = admission.run({ category: 'search', priority: 'interactive' }, () => {
            started.push('search-1');
            return gates[3]!.promise;
        });
        expect(started).toEqual(['ocr-1', 'cleanup-1', 'search-1']);

        // A second interactive page-ops request queues ahead of the waiting batch OCR task.
        const pageOpsGate = Promise.withResolvers<string>();
        const pageOps1 = admission.run({ category: 'page-ops', priority: 'interactive' }, () => {
            started.push('page-ops-1');
            return pageOpsGate.promise;
        });
        expect(admission.snapshot()).toMatchObject({
            active: 3,
            queuedInteractive: 1,
            queuedBatch: 1,
        });

        // Releasing search-1 admits queued interactive page-ops-1 BEFORE queued batch ocr-2.
        gates[3]!.resolve('search-done');
        await expect(search1).resolves.toBe('search-done');
        await Promise.resolve();
        expect(started).toEqual(['ocr-1', 'cleanup-1', 'search-1', 'page-ops-1']);

        // Releasing cleanup-1 leaves active=2 (ocr-1 + page-ops-1), which still fills the batch ceiling (2).
        // Releasing ocr-1 drops active to 1, allowing queued batch ocr-2 to start.
        gates[1]!.resolve('cleanup-done');
        await expect(cleanup1).resolves.toBe('cleanup-done');
        expect(started).toEqual(['ocr-1', 'cleanup-1', 'search-1', 'page-ops-1']);

        gates[0]!.resolve('ocr-1-done');
        await expect(ocr1).resolves.toBe('ocr-1-done');
        await Promise.resolve();
        expect(started).toEqual(['ocr-1', 'cleanup-1', 'search-1', 'page-ops-1', 'ocr-2']);

        gates[2]!.resolve('ocr-2-done');
        pageOpsGate.resolve('page-ops-done');
        await expect(ocrQueued).resolves.toBe('ocr-2-done');
        await expect(pageOps1).resolves.toBe('page-ops-done');
        expect(admission.snapshot()).toMatchObject({
            active: 0,
            activeByCategory: { ocr: 0, 'scan-cleanup': 0, search: 0, 'page-ops': 0 },
            queuedInteractive: 0,
            queuedBatch: 0,
        });
    });

    it('evicts aborted queued requests immediately and makes release idempotent', async () => {
        const admission = new BrowserHeavyWorkerAdmission(() => 2);
        const holdRelease = await admission.acquire({ category: 'ocr', priority: 'batch' });
        const interactiveRelease = await admission.acquire({ category: 'page-ops', priority: 'interactive' });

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
            activeByCategory: { ocr: 0, 'ocr-preprocess': 0, 'scan-cleanup': 0, search: 0, 'page-ops': 1 },
        });
        interactiveRelease();
        interactiveRelease();
        expect(admission.snapshot()).toMatchObject({
            active: 0,
            activeByCategory: { ocr: 0, 'ocr-preprocess': 0, 'scan-cleanup': 0, search: 0, 'page-ops': 0 },
        });
    });

    it('enforces per-category limits without hoarding aggregate slots from unrelated categories', async () => {
        const admission = new BrowserHeavyWorkerAdmission(() => 4);
        const gates = [Promise.withResolvers<string>(), Promise.withResolvers<string>(), Promise.withResolvers<string>()];
        const started: string[] = [];

        const p1 = admission.run({ category: 'page-ops', priority: 'interactive', categoryLimit: 2 }, () => {
            started.push('page-ops-1');
            return gates[0]!.promise;
        });
        const p2 = admission.run({ category: 'page-ops', priority: 'interactive', categoryLimit: 2 }, () => {
            started.push('page-ops-2');
            return gates[1]!.promise;
        });
        const p3 = admission.run({ category: 'page-ops', priority: 'interactive', categoryLimit: 2 }, () => {
            started.push('page-ops-3');
            return gates[2]!.promise;
        });

        expect(started).toEqual(['page-ops-1', 'page-ops-2']);
        expect(admission.snapshot()).toMatchObject({
            active: 2,
            activeByCategory: { 'page-ops': 2 },
            queuedInteractive: 1,
        });

        // A queued page-ops waiter blocked only by its own categoryLimit must not block
        // an interactive search OR an unrelated batch OCR job when aggregate slots are free.
        const searchGate = Promise.withResolvers<string>();
        const search = admission.run({ category: 'search', priority: 'interactive', categoryLimit: 1 }, () => {
            started.push('search-1');
            return searchGate.promise;
        });
        const ocrGate = Promise.withResolvers<string>();
        const ocr = admission.run({ category: 'ocr', priority: 'batch' }, () => {
            started.push('ocr-1');
            return ocrGate.promise;
        });
        expect(started).toEqual(['page-ops-1', 'page-ops-2', 'search-1']);

        // With limit=4 (batch ceiling=3), once search-1 finishes (active=2), ocr-1 can claim a batch slot
        // while page-ops-3 stays queued on page-ops categoryLimit=2.
        searchGate.resolve('search-done');
        await expect(search).resolves.toBe('search-done');
        await Promise.resolve();
        expect(started).toEqual(['page-ops-1', 'page-ops-2', 'search-1', 'ocr-1']);

        // Finishing page-ops-1 admits page-ops-3 immediately.
        gates[0]!.resolve('p1');
        await expect(p1).resolves.toBe('p1');
        await Promise.resolve();
        expect(started).toEqual(['page-ops-1', 'page-ops-2', 'search-1', 'ocr-1', 'page-ops-3']);

        gates[1]!.resolve('p2');
        gates[2]!.resolve('p3');
        ocrGate.resolve('ocr-done');
        await Promise.all([p2, p3, ocr]);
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
            const first = admission.runDeferred({ category: 'scan-cleanup', priority: 'interactive' }, (release) => {
                firstRelease = release;
                return firstGate.promise;
            });

            let queuedStarted = false;
            const queued = admission.runDeferred({ category: 'scan-cleanup', priority: 'interactive' }, (release) => {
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

    it('counts ocr-preprocess separately from ocr recognition and bounds synchronous drain passes across combined threaded pools', async () => {
        const admission = new BrowserHeavyWorkerAdmission(() => 8);
        const ocrReleases = await Promise.all(Array.from({ length: 5 }, () => admission.acquire({ category: 'ocr', priority: 'batch' })));

        // Five Tesseract recognition slots must not block threaded OCR preprocessing (limit=5).
        const threadedLimit = () => {
            const { activeByCategory } = admission.snapshot();
            return activeByCategory['scan-cleanup'] + activeByCategory['ocr-preprocess'] >= 5 ? 0 : 5;
        };
        const preprocessRelease = await admission.acquire({
            category: 'ocr-preprocess',
            priority: 'batch',
            categoryLimit: threadedLimit,
        });
        expect(admission.snapshot()).toMatchObject({
            active: 6,
            activeByCategory: { ocr: 5, 'ocr-preprocess': 1 },
        });
        for (const release of ocrReleases) {
            release();
        }
        preprocessRelease();

        // Fill 5 threaded slots (4 scan-cleanup + 1 ocr-preprocess) and queue 2 more ocr-preprocess waiters.
        const held = [
            ...(await Promise.all(
                Array.from({ length: 4 }, () =>
                    admission.acquire({ category: 'scan-cleanup', priority: 'batch', categoryLimit: threadedLimit }),
                ),
            )),
            await admission.acquire({ category: 'ocr-preprocess', priority: 'batch', categoryLimit: threadedLimit }),
        ];
        const admitted: string[] = [];
        const queued1 = admission
            .acquire({ category: 'ocr-preprocess', priority: 'batch', categoryLimit: threadedLimit })
            .then((release) => {
                admitted.push('queued-1');
                return release;
            });
        const queued2 = admission
            .acquire({ category: 'ocr-preprocess', priority: 'batch', categoryLimit: threadedLimit })
            .then((release) => {
                admitted.push('queued-2');
                return release;
            });
        expect(admission.snapshot()).toMatchObject({
            active: 5,
            queuedBatch: 2,
        });

        // Releasing ONE threaded slot must admit ONLY ONE queued waiter synchronously (not both).
        held[0]!();
        const r1 = await queued1;
        await Promise.resolve();
        expect(admitted).toEqual(['queued-1']);
        expect(admission.snapshot()).toMatchObject({
            active: 5,
            activeByCategory: { 'scan-cleanup': 3, 'ocr-preprocess': 2 },
            queuedBatch: 1,
        });

        held[1]!();
        const r2 = await queued2;
        expect(admitted).toEqual(['queued-1', 'queued-2']);
        for (const release of [...held.slice(2), r1, r2]) {
            release();
        }
        expect(admission.snapshot().active).toBe(0);
    });
});

const MIB = 1024 ** 2;

describe('weighted browser worker admission', () => {
    it('shares slots with OCR and PageOps and reserves a slot and 256 MiB from batch work', async () => {
        const admission = new BrowserHeavyWorkerAdmission(() => 3);
        const ocr = await admission.acquire({ category: 'ocr', priority: 'batch' });
        const combine = await admission.acquireLane({ category: 'pdf-image-combine', priority: 'batch', estimateBytes: 900 * MIB });
        expect(combine.residentBytes).toBe(512 * MIB);

        const djvu = admission.acquireLane({ category: 'djvu', priority: 'batch', estimateBytes: 64 * MIB });
        const foregroundLane = await admission.acquireLane({ category: 'panel-prewarm', estimateBytes: 256 * MIB });
        const pageOps = admission.acquire({ category: 'page-ops', priority: 'interactive' });
        expect(admission.snapshot()).toMatchObject({
            limit: 3,
            residentBudgetBytes: 768 * MIB,
            activeResidentBytes: 768 * MIB,
            active: 3,
            activeByCategory: { ocr: 1, 'pdf-image-combine': 1, 'panel-prewarm': 1, djvu: 0, 'page-ops': 0 },
            queuedBatch: 1,
            queuedInteractive: 1,
        });

        ocr();
        const releasePageOps = await pageOps;
        expect(admission.snapshot()).toMatchObject({ active: 3, queuedBatch: 1, queuedInteractive: 0 });
        foregroundLane.release();
        // Free slots alone cannot admit another batch when the byte ceiling is full.
        releasePageOps();
        expect(admission.snapshot()).toMatchObject({ active: 1, queuedBatch: 1 });
        combine.release();
        (await djvu).release();
        expect(admission.snapshot()).toMatchObject({ active: 0, queuedBatch: 0, activeResidentBytes: 0 });
    });

    it('runs an oversized interactive request alone after reclaiming idle workers', async () => {
        const admission = new BrowserHeavyWorkerAdmission(() => 2);
        const parked = await admission.acquireLane({ category: 'panel-prewarm', estimateBytes: 64 * MIB });
        const reclaim = vi.fn(() => parked.release());
        parked.park(64 * MIB, reclaim);
        const running = await admission.acquireLane({ category: 'djvu', estimateBytes: 64 * MIB });
        const oversized = admission.acquireLane({ category: 'pdf-image-combine', estimateBytes: 600 * MIB });
        expect(admission.snapshot()).toMatchObject({ active: 1, queuedInteractive: 1 });
        running.release();
        const exclusive = await oversized;
        expect(reclaim).toHaveBeenCalledTimes(1);
        expect(admission.snapshot()).toMatchObject({ active: 1, activeResidentBytes: 600 * MIB, parkedResidentBytes: 0 });
        const next = admission.acquireLane({ category: 'panel-prewarm', estimateBytes: 1 });
        expect(admission.snapshot().queuedInteractive).toBe(1);
        exclusive.release();
        (await next).release();
    });

    it('reclaims the oldest unprotected idle lane and preserves the younger lane for warm growth', async () => {
        const admission = new BrowserHeavyWorkerAdmission(() => 2);
        const viewer = await admission.acquireLane({ category: 'djvu', estimateBytes: 128 * MIB });
        viewer.park(128 * MIB);
        const oldest = await admission.acquireLane({ category: 'panel-prewarm', estimateBytes: 64 * MIB });
        const oldestReclaim = vi.fn(() => oldest.release());
        oldest.park(64 * MIB, oldestReclaim);
        const youngest = await admission.acquireLane({ category: 'pdf-image-combine', estimateBytes: 64 * MIB });
        const youngestReclaim = vi.fn(() => youngest.release());
        youngest.park(64 * MIB, youngestReclaim);

        const foregroundLane = await admission.acquireLane({ category: 'panel-prewarm', estimateBytes: 320 * MIB });
        expect(oldestReclaim).toHaveBeenCalledTimes(1);
        expect(youngestReclaim).not.toHaveBeenCalled();
        expect(viewer.state).toBe('parked');
        expect(admission.snapshot()).toMatchObject({ activeResidentBytes: 320 * MIB, parkedResidentBytes: 192 * MIB });

        const controller = new AbortController();
        const resume = admission.acquireLane({
            category: 'pdf-image-combine',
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
        expect(await admission.acquireLane({ category: 'pdf-image-combine', estimateBytes: 80 * MIB, resume: youngest })).toBe(youngest);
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
            const parked = await admission.acquireLane({ category: 'panel-prewarm', estimateBytes: 64 * MIB });
            parked.park(64 * MIB);
            const release = await admission.acquire({ category: 'page-ops', priority: 'interactive' });
            const controller = new AbortController();
            const wait = admission.acquireLane({
                category: 'panel-prewarm',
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
            const next = await admission.acquireLane({ category: 'panel-prewarm', estimateBytes: 128 * MIB, resume: parked });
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
            expect(admission.tryAcquire('scan-cleanup')).toBeNull();
            expect(admission.snapshot()).toMatchObject({
                limit: 1,
                residentBudgetBytes: DESKTOP_RENDERER_HEAVY_WORK_ENVELOPE_BYTES,
            });

            const started: string[] = [];
            const firstStarted = Promise.withResolvers<void>();
            const secondStarted = Promise.withResolvers<void>();
            const firstGate = Promise.withResolvers<string>();
            const secondGate = Promise.withResolvers<string>();

            const firstTask = admission.run({ category: 'scan-cleanup' }, () => {
                started.push('first');
                firstStarted.resolve();
                return firstGate.promise;
            });
            const secondTask = admission.run({ category: 'page-ops' }, () => {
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

            // Finishing `first` retires only its scan-cleanup-preview workload tag and hands the same busy cycle directly to `second`.
            firstGate.resolve('first-done');
            await expect(firstTask).resolves.toBe('first-done');
            await Promise.all([secondStarted.promise, harness.waitForReleaseCount(1)]);
            expect(started).toEqual(['first', 'second']);
            expect(harness.acquireCalls).toHaveLength(1);
            expect(harness.releaseCalls).toEqual([
                {
                    cycleId: grant.cycleId,
                    leaseId: grant.leaseId,
                    retainDjvuDecoder: false,
                    workload: 'scan-cleanup-preview',
                },
            ]);

            // Finishing the last active hold tears down the desktop busy cycle.
            secondGate.resolve('second-done');
            await expect(secondTask).resolves.toBe('second-done');
            await harness.waitForReleaseCount(2);
            expect(harness.releaseCalls).toEqual([
                {
                    cycleId: grant.cycleId,
                    leaseId: grant.leaseId,
                    retainDjvuDecoder: false,
                    workload: 'scan-cleanup-preview',
                },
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
            const pending = admission.run({ category: 'scan-cleanup', signal: controller.signal }, task);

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
        const hold = await client.acquire('scan-cleanup-preview');
        expect(hold.isDesktopLeased).toBe(false);
        await hold.release();

        // Browser concurrency limit (3) and synchronous tryAcquire stay intact.
        const r1 = admission.tryAcquire('ocr', 'batch');
        const r2 = admission.tryAcquire('scan-cleanup', 'batch');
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
