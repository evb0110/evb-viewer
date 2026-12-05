import {describe, expect, it, vi} from 'vitest';
import {BrowserHeavyWorkerAdmission, resolveBrowserHeavyWorkerLimit} from '@app/platform/browser-api/browserWorkerAdmission';

const FIREFOX_DESKTOP_UA = 'Mozilla/5.0 (X11; Linux x86_64; rv:136.0) Gecko/20100101 Firefox/136.0';
const SAFARI_MAC_UA =
    'Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/18.0 Safari/605.1.15';
const SAFARI_IOS_UA =
    'Mozilla/5.0 (iPhone; CPU iPhone OS 18_0 like Mac OS X) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/18.0 Mobile/15E148 Safari/604.1';
const CHROME_DESKTOP_UA = 'Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/135.0.0.0 Safari/537.36';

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
        expect(admission.snapshot()).toMatchObject({active: 1, activeResidentBytes: 0});
        releaseForeground();
    });

    it('evicts a parked panel module when real weighted work needs its memory', async () => {
        const admission = new BrowserHeavyWorkerAdmission(() => 2);
        const drop = () => prewarm?.release();
        const prewarm = admission.tryAcquirePanelPrewarm(drop);
        prewarm?.park(64 * 1024 * 1024, drop);

        const lane = await admission.acquireLane({category: 'qpdf', estimateBytes: 512 * 1024 * 1024});
        expect(prewarm?.state).toBe('released');
        expect(admission.snapshot()).toMatchObject({active: 1, parkedResidentBytes: 0, parkedLanes: 0});
        lane.release();
    });

    it('scales aggregate heavy-worker limits across Chromium, Firefox, WebKit, and constrained devices', () => {
        // Explicit low memory, mobile, or low CPU stay at 2 (1 batch + 1 interactive reserve).
        expect(resolveBrowserHeavyWorkerLimit({deviceMemory: 4, hardwareConcurrency: 16, userAgent: CHROME_DESKTOP_UA})).toBe(2);
        expect(resolveBrowserHeavyWorkerLimit({deviceMemory: 2, hardwareConcurrency: 8, userAgent: CHROME_DESKTOP_UA})).toBe(2);
        expect(resolveBrowserHeavyWorkerLimit({hardwareConcurrency: 6, userAgent: SAFARI_IOS_UA})).toBe(2);
        expect(resolveBrowserHeavyWorkerLimit({hardwareConcurrency: 2, userAgent: FIREFOX_DESKTOP_UA})).toBe(2);
        expect(resolveBrowserHeavyWorkerLimit({lowMemory: true, hardwareConcurrency: 16, userAgent: FIREFOX_DESKTOP_UA})).toBe(2);

        // WebKit desktop omits deviceMemory and caps at 6 to protect shared/linear memory (even if deviceMemory is reported).
        expect(resolveBrowserHeavyWorkerLimit({hardwareConcurrency: 16, userAgent: SAFARI_MAC_UA})).toBe(6);
        expect(resolveBrowserHeavyWorkerLimit({deviceMemory: 8, hardwareConcurrency: 12, userAgent: SAFARI_MAC_UA})).toBe(6);
        expect(resolveBrowserHeavyWorkerLimit({hardwareConcurrency: 4, userAgent: SAFARI_MAC_UA})).toBe(3);

        // Firefox desktop (deviceMemory === undefined) and Chromium (deviceMemory >= 8) scale up to 8.
        expect(resolveBrowserHeavyWorkerLimit({hardwareConcurrency: 16, userAgent: FIREFOX_DESKTOP_UA})).toBe(8);
        expect(resolveBrowserHeavyWorkerLimit({deviceMemory: 8, hardwareConcurrency: 16, userAgent: CHROME_DESKTOP_UA})).toBe(8);
        expect(resolveBrowserHeavyWorkerLimit({deviceMemory: 8, hardwareConcurrency: 6, userAgent: CHROME_DESKTOP_UA})).toBe(5);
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
        const ocr1 = admission.run({category: 'ocr', priority: 'batch'}, () => {
            started.push('ocr-1');
            return gates[0]!.promise;
        });
        const cleanup1 = admission.run({category: 'scan-cleanup', priority: 'batch'}, () => {
            started.push('cleanup-1');
            return gates[1]!.promise;
        });
        const ocrQueued = admission.run({category: 'ocr', priority: 'batch'}, () => {
            started.push('ocr-2');
            return gates[2]!.promise;
        });

        expect(started).toEqual(['ocr-1', 'cleanup-1']);
        expect(admission.snapshot()).toMatchObject({
            active: 2,
            activeByCategory: {ocr: 1, 'scan-cleanup': 1, search: 0, 'page-ops': 0},
            queuedInteractive: 0,
            queuedBatch: 1,
            limit: 3,
        });

        // Interactive search claims the reserved 3rd slot immediately without waiting behind queued OCR.
        const search1 = admission.run({category: 'search', priority: 'interactive'}, () => {
            started.push('search-1');
            return gates[3]!.promise;
        });
        expect(started).toEqual(['ocr-1', 'cleanup-1', 'search-1']);

        // A second interactive page-ops request queues ahead of the waiting batch OCR task.
        const pageOpsGate = Promise.withResolvers<string>();
        const pageOps1 = admission.run({category: 'page-ops', priority: 'interactive'}, () => {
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
            activeByCategory: {ocr: 0, 'scan-cleanup': 0, search: 0, 'page-ops': 0},
            queuedInteractive: 0,
            queuedBatch: 0,
        });
    });

    it('evicts aborted queued requests immediately and makes release idempotent', async () => {
        const admission = new BrowserHeavyWorkerAdmission(() => 2);
        const holdRelease = await admission.acquire({category: 'ocr', priority: 'batch'});
        const interactiveRelease = await admission.acquire({category: 'page-ops', priority: 'interactive'});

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
            activeByCategory: {ocr: 0, 'ocr-preprocess': 0, 'scan-cleanup': 0, search: 0, 'page-ops': 1},
        });
        interactiveRelease();
        interactiveRelease();
        expect(admission.snapshot()).toMatchObject({
            active: 0,
            activeByCategory: {ocr: 0, 'ocr-preprocess': 0, 'scan-cleanup': 0, search: 0, 'page-ops': 0},
        });
    });

    it('never dispatches a queued request that aborts in the microtask window after slot grant', async () => {
        const admission = new BrowserHeavyWorkerAdmission(() => 1);
        const holdRelease = await admission.acquire({category: 'page-ops', priority: 'interactive'});

        const controller = new AbortController();
        let started = false;
        const queued = admission.run(
            {
                category: 'search',
                priority: 'interactive',
                signal: controller.signal,
                createAbortError: () => new Error('ERR_BROWSER_SEARCH_CANCELED'),
            },
            async () => {
                started = true;
                return 'unexpected';
            },
        );

        // Release grants the slot synchronously, then abort fires in the same turn
        // before the `.then()` dispatch microtask runs.
        holdRelease();
        controller.abort();

        await expect(queued).rejects.toThrow('ERR_BROWSER_SEARCH_CANCELED');
        expect(started).toBe(false);
        expect(admission.snapshot()).toMatchObject({
            active: 0,
            queuedInteractive: 0,
            queuedBatch: 0,
        });
    });

    it('enforces per-category limits without hoarding aggregate slots from unrelated categories', async () => {
        const admission = new BrowserHeavyWorkerAdmission(() => 4);
        const gates = [Promise.withResolvers<string>(), Promise.withResolvers<string>(), Promise.withResolvers<string>()];
        const started: string[] = [];

        const p1 = admission.run({category: 'page-ops', priority: 'interactive', categoryLimit: 2}, () => {
            started.push('page-ops-1');
            return gates[0]!.promise;
        });
        const p2 = admission.run({category: 'page-ops', priority: 'interactive', categoryLimit: 2}, () => {
            started.push('page-ops-2');
            return gates[1]!.promise;
        });
        const p3 = admission.run({category: 'page-ops', priority: 'interactive', categoryLimit: 2}, () => {
            started.push('page-ops-3');
            return gates[2]!.promise;
        });

        expect(started).toEqual(['page-ops-1', 'page-ops-2']);
        expect(admission.snapshot()).toMatchObject({
            active: 2,
            activeByCategory: {'page-ops': 2},
            queuedInteractive: 1,
        });

        // A queued page-ops waiter blocked only by its own categoryLimit must not block
        // an interactive search OR an unrelated batch OCR job when aggregate slots are free.
        const searchGate = Promise.withResolvers<string>();
        const search = admission.run({category: 'search', priority: 'interactive', categoryLimit: 1}, () => {
            started.push('search-1');
            return searchGate.promise;
        });
        const ocrGate = Promise.withResolvers<string>();
        const ocr = admission.run({category: 'ocr', priority: 'batch'}, () => {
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
        Object.defineProperty(globalThis, 'window', {configurable: true, writable: true, value: fakeWindow});
        try {
            const admission = new BrowserHeavyWorkerAdmission(() => 1);
            let firstRelease: (() => void) | null = null;
            // Register an earlier pagehide listener that releases the active slot BEFORE
            // admission's own listener runs (simulating an owner pool terminating its worker first).
            fakeWindow.addEventListener('pagehide', () => {
                firstRelease?.();
            });

            const firstGate = Promise.withResolvers<string>();
            const first = admission.runDeferred({category: 'scan-cleanup', priority: 'interactive'}, (release) => {
                firstRelease = release;
                return firstGate.promise;
            });

            let queuedStarted = false;
            const queued = admission.runDeferred({category: 'scan-cleanup', priority: 'interactive'}, (release) => {
                queuedStarted = true;
                release();
                return Promise.resolve('should-not-start');
            });

            const event = new Event('pagehide');
            Object.defineProperty(event, 'persisted', {value: false});
            fakeWindow.dispatchEvent(event);

            await expect(queued).rejects.toMatchObject({code: 'BROWSER_WORKER_RESET'});
            expect(queuedStarted).toBe(false);
            expect(admission.snapshot()).toMatchObject({
                active: 0,
                queuedInteractive: 0,
                queuedBatch: 0,
            });
            firstGate.resolve('done');
            await first;
        } finally {
            Object.defineProperty(globalThis, 'window', {configurable: true, writable: true, value: previousWindow});
        }
    });

    it('counts ocr-preprocess separately from ocr recognition and bounds synchronous drain passes across combined threaded pools', async () => {
        const admission = new BrowserHeavyWorkerAdmission(() => 8);
        const ocrReleases = await Promise.all(Array.from({length: 5}, () => admission.acquire({category: 'ocr', priority: 'batch'})));

        // Five Tesseract recognition slots must not block threaded OCR preprocessing (limit=5).
        const threadedLimit = () => {
            const {activeByCategory} = admission.snapshot();
            return activeByCategory['scan-cleanup'] + activeByCategory['ocr-preprocess'] >= 5 ? 0 : 5;
        };
        const preprocessRelease = await admission.acquire({
            category: 'ocr-preprocess',
            priority: 'batch',
            categoryLimit: threadedLimit,
        });
        expect(admission.snapshot()).toMatchObject({
            active: 6,
            activeByCategory: {ocr: 5, 'ocr-preprocess': 1},
        });
        for (const release of ocrReleases) {
            release();
        }
        preprocessRelease();

        // Fill 5 threaded slots (4 scan-cleanup + 1 ocr-preprocess) and queue 2 more ocr-preprocess waiters.
        const held = [
            ...(await Promise.all(
                Array.from({length: 4}, () =>
                    admission.acquire({category: 'scan-cleanup', priority: 'batch', categoryLimit: threadedLimit}),
                ),
            )),
            await admission.acquire({category: 'ocr-preprocess', priority: 'batch', categoryLimit: threadedLimit}),
        ];
        const admitted: string[] = [];
        const queued1 = admission.acquire({category: 'ocr-preprocess', priority: 'batch', categoryLimit: threadedLimit}).then((release) => {
            admitted.push('queued-1');
            return release;
        });
        const queued2 = admission.acquire({category: 'ocr-preprocess', priority: 'batch', categoryLimit: threadedLimit}).then((release) => {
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
            activeByCategory: {'scan-cleanup': 3, 'ocr-preprocess': 2},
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
        const ocr = await admission.acquire({category: 'ocr', priority: 'batch'});
        const combine = await admission.acquireLane({category: 'pdf-image-combine', priority: 'batch', estimateBytes: 900 * MIB});
        expect(combine.residentBytes).toBe(512 * MIB);

        const djvu = admission.acquireLane({category: 'djvu', priority: 'batch', estimateBytes: 64 * MIB});
        const qpdf = await admission.acquireLane({category: 'qpdf', estimateBytes: 256 * MIB});
        const pageOps = admission.acquire({category: 'page-ops', priority: 'interactive'});
        expect(admission.snapshot()).toMatchObject({
            limit: 3,
            residentBudgetBytes: 768 * MIB,
            activeResidentBytes: 768 * MIB,
            active: 3,
            activeByCategory: {ocr: 1, 'pdf-image-combine': 1, qpdf: 1, djvu: 0, 'page-ops': 0},
            queuedBatch: 1,
            queuedInteractive: 1,
        });

        ocr();
        const releasePageOps = await pageOps;
        expect(admission.snapshot()).toMatchObject({active: 3, queuedBatch: 1, queuedInteractive: 0});
        qpdf.release();
        // Free slots alone cannot admit another batch when the byte ceiling is full.
        releasePageOps();
        expect(admission.snapshot()).toMatchObject({active: 1, queuedBatch: 1});
        combine.release();
        (await djvu).release();
        expect(admission.snapshot()).toMatchObject({active: 0, queuedBatch: 0, activeResidentBytes: 0});
    });

    it('runs an oversized interactive request alone after reclaiming idle workers', async () => {
        const admission = new BrowserHeavyWorkerAdmission(() => 2);
        const parked = await admission.acquireLane({category: 'qpdf', estimateBytes: 64 * MIB});
        const reclaim = vi.fn(() => parked.release());
        parked.park(64 * MIB, reclaim);
        const running = await admission.acquireLane({category: 'djvu', estimateBytes: 64 * MIB});
        const oversized = admission.acquireLane({category: 'pdf-image-combine', estimateBytes: 600 * MIB});
        expect(admission.snapshot()).toMatchObject({active: 1, queuedInteractive: 1});
        running.release();
        const exclusive = await oversized;
        expect(reclaim).toHaveBeenCalledTimes(1);
        expect(admission.snapshot()).toMatchObject({active: 1, activeResidentBytes: 600 * MIB, parkedResidentBytes: 0});
        const next = admission.acquireLane({category: 'qpdf', estimateBytes: 1});
        expect(admission.snapshot().queuedInteractive).toBe(1);
        exclusive.release();
        (await next).release();
    });

    it('reclaims the oldest unprotected idle lane and preserves the younger lane for warm growth', async () => {
        const admission = new BrowserHeavyWorkerAdmission(() => 2);
        const viewer = await admission.acquireLane({category: 'djvu', estimateBytes: 128 * MIB});
        viewer.park(128 * MIB);
        const oldest = await admission.acquireLane({category: 'qpdf', estimateBytes: 64 * MIB});
        const oldestReclaim = vi.fn(() => oldest.release());
        oldest.park(64 * MIB, oldestReclaim);
        const youngest = await admission.acquireLane({category: 'pdf-image-combine', estimateBytes: 64 * MIB});
        const youngestReclaim = vi.fn(() => youngest.release());
        youngest.park(64 * MIB, youngestReclaim);

        const qpdf = await admission.acquireLane({category: 'qpdf', estimateBytes: 320 * MIB});
        expect(oldestReclaim).toHaveBeenCalledTimes(1);
        expect(youngestReclaim).not.toHaveBeenCalled();
        expect(viewer.state).toBe('parked');
        expect(admission.snapshot()).toMatchObject({activeResidentBytes: 320 * MIB, parkedResidentBytes: 192 * MIB});

        const controller = new AbortController();
        const resume = admission.acquireLane({
            category: 'pdf-image-combine',
            estimateBytes: 80 * MIB,
            resume: youngest,
            signal: controller.signal,
        });
        expect(youngest.pinned).toBe(true);
        expect(youngestReclaim).not.toHaveBeenCalled();
        const canceled = expect(resume).rejects.toMatchObject({name: 'AbortError'});
        controller.abort();
        await canceled;
        expect(youngest).toMatchObject({state: 'parked', residentBytes: 64 * MIB, pinned: false});

        qpdf.release();
        expect(await admission.acquireLane({category: 'pdf-image-combine', estimateBytes: 80 * MIB, resume: youngest})).toBe(youngest);
        expect(admission.snapshot()).toMatchObject({activeResidentBytes: 80 * MIB, parkedResidentBytes: 128 * MIB});
        youngest.report(400 * MIB);
        expect(admission.snapshot().activeResidentBytes).toBe(400 * MIB);
        youngest.park(400 * MIB, youngestReclaim);
        expect(admission.snapshot()).toMatchObject({active: 0, activeResidentBytes: 0, parkedResidentBytes: 528 * MIB});
        youngest.release();
        viewer.release();
    });

    it.each(['abort', 'pagehide'])('restores a warm grant interrupted by %s before continuation', async (interrupt) => {
        const fakeWindow = new EventTarget();
        vi.stubGlobal('window', fakeWindow);
        try {
            const admission = new BrowserHeavyWorkerAdmission(() => 1);
            const parked = await admission.acquireLane({category: 'qpdf', estimateBytes: 64 * MIB});
            parked.park(64 * MIB);
            const release = await admission.acquire({category: 'page-ops', priority: 'interactive'});
            const controller = new AbortController();
            const wait = admission.acquireLane({category: 'qpdf', estimateBytes: 128 * MIB, resume: parked, signal: controller.signal});
            const rejection = expect(wait).rejects.toMatchObject(
                interrupt === 'abort' ? {name: 'AbortError'} : {code: 'BROWSER_WORKER_RESET'},
            );
            release();
            if (interrupt === 'abort') {
                controller.abort();
            } else {
                fakeWindow.dispatchEvent(new Event('pagehide'));
            }
            await rejection;
            expect(parked).toMatchObject({state: 'parked', residentBytes: 64 * MIB, pinned: false});
            expect(admission.snapshot()).toMatchObject({active: 0, queuedInteractive: 0, activeResidentBytes: 0});
            const next = await admission.acquireLane({category: 'qpdf', estimateBytes: 128 * MIB, resume: parked});
            expect(next).toBe(parked);
            expect(admission.snapshot()).toMatchObject({active: 1, parkedResidentBytes: 0, activeResidentBytes: 128 * MIB});
            next.release();
        } finally {
            vi.unstubAllGlobals();
        }
    });
});
