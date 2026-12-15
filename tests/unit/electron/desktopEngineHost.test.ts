import { EventEmitter } from 'node:events';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import {
    createDesktopEngineHostRegistry,
    DESKTOP_ENGINE_HOST_EXIT_GRACE_MS,
    DESKTOP_ENGINE_HOST_IDLE_KEEPALIVE_MS,
    type IDesktopEngineUtilityProcess,
} from '@electron/utils/desktopEngineHostClient';
import {
    DESKTOP_ENGINE_HOST_SERVICE_NAMES,
    DesktopEngineHostDisplacedError,
    DesktopEngineHostExitError,
    DesktopEngineHostProtocolError,
    isBoundedDesktopEnginePlainData,
    type TDesktopEngineHostEvent,
    type TDesktopEngineHostRequest,
} from '@electron/utils/desktopEngineHostProtocol';

vi.mock('@electron/utils/createLogger', () => ({
    createLogger: () => ({
        debug: vi.fn(),
        info: vi.fn(),
        warn: vi.fn(),
        error: vi.fn(),
    }),
}));

class FakeUtilityChild extends EventEmitter implements IDesktopEngineUtilityProcess {
    static nextPid = 9_000;
    readonly pid = FakeUtilityChild.nextPid++;
    readonly requests: TDesktopEngineHostRequest[] = [];
    readonly ignoredEnds = new Set<number>();
    exitOnShutdown = true;
    exitOnKill = false;
    exited = false;
    killed = false;
    readonly modulePath: string;
    readonly args: string[];
    readonly options: { serviceName: string; stdio: 'ignore' };

    constructor(modulePath: string, args: string[], options: { serviceName: string; stdio: 'ignore' }) {
        super();
        this.modulePath = modulePath;
        this.args = args;
        this.options = options;
    }

    spawn() {
        if (!this.exited) {
            this.emit('spawn');
        }
    }

    postMessage(request: unknown) {
        if (this.exited) {
            return;
        }
        const typed = request as TDesktopEngineHostRequest;
        this.requests.push(typed);
        if (typed.type === 'end' && !this.ignoredEnds.has(typed.lane)) {
            this.sendEvent({ type: 'exited', lane: typed.lane, code: 0 });
        } else if (typed.type === 'shutdown' && this.exitOnShutdown) {
            this.exit(0);
        }
    }

    sendEvent(event: TDesktopEngineHostEvent) {
        this.emit('message', event);
    }

    sendRawMessage(payload: unknown) {
        this.emit('message', payload);
    }

    emitFatalError(type: string, location: string) {
        this.emit('error', type, location);
    }

    exit(code: number) {
        if (this.exited) {
            return;
        }
        this.exited = true;
        this.emit('exit', code);
    }

    kill() {
        this.killed = true;
        if (this.exitOnKill) {
            this.exit(15);
        }
        return true;
    }
}

describe('desktopEngineHostClient', () => {
    const children: FakeUtilityChild[] = [];

    function createRegistry() {
        return createDesktopEngineHostRegistry({
            hostPath: '/app/dist-electron/desktop-engine-host.js',
            fork(modulePath, args, options) {
                const child = new FakeUtilityChild(modulePath, args, options);
                children.push(child);
                return child;
            },
        });
    }

    beforeEach(() => {
        vi.useFakeTimers();
        children.length = 0;
        FakeUtilityChild.nextPid = 9_000;
    });

    afterEach(() => {
        vi.clearAllTimers();
        vi.useRealTimers();
    });

    it('queues start and run in FIFO order before spawn and exits gracefully after 30s idle keepalive', async () => {
        const registry = createRegistry();
        const lane = registry.openLane('djvu', {
            kind: 'djvu',
            workerData: { engineDir: '/app/wasm' },
        });
        const replies: Array<{ message: unknown; requestId?: number | undefined }> = [];
        lane.on('message', (message, meta) => {
            replies.push({ message, requestId: meta.requestId });
        });

        lane.postMessage({ op: 'doc-info', path: '/work/a.djvu' }, { requestId: 7 });

        expect(children).toHaveLength(1);
        const child = children[0]!;
        expect(child.modulePath).toBe('/app/dist-electron/desktop-engine-host.js');
        expect(child.args).toEqual(['djvu']);
        expect(child.options).toEqual({
            serviceName: DESKTOP_ENGINE_HOST_SERVICE_NAMES.djvu,
            stdio: 'ignore',
        });
        expect(child.requests).toEqual([]);

        child.spawn();
        expect(child.requests.map((request) => request.type)).toEqual(['start', 'run']);
        expect(child.requests[0]).toEqual({
            type: 'start',
            lane: lane.id,
            start: {
                kind: 'djvu',
                workerData: { engineDir: '/app/wasm' },
            },
        });
        expect(child.requests[1]).toEqual({
            type: 'run',
            lane: lane.id,
            requestId: 7,
            message: { op: 'doc-info', path: '/work/a.djvu' },
        });

        child.sendEvent({ type: 'ready', lane: lane.id, details: { sha256: 'a'.repeat(64) } });
        await expect(lane.ready).resolves.toEqual({ details: { sha256: 'a'.repeat(64) } });

        child.sendEvent({ type: 'reply', lane: lane.id, requestId: 7, message: { pages: 12 } });
        expect(replies).toEqual([{ message: { pages: 12 }, requestId: 7 }]);

        await expect(lane.terminate()).resolves.toBe(0);
        await expect(lane.exitProof).resolves.toBe(0);
        expect(child.exited).toBe(false);

        vi.advanceTimersByTime(DESKTOP_ENGINE_HOST_IDLE_KEEPALIVE_MS - 1);
        expect(child.requests.some((request) => request.type === 'shutdown')).toBe(false);
        expect(child.exited).toBe(false);

        vi.advanceTimersByTime(1);
        expect(child.requests.at(-1)).toEqual({ type: 'shutdown' });
        expect(child.exited).toBe(true);
        expect(child.killed).toBe(false);
    });

    it('fails family A with DESKTOP_ENGINE_HOST_EXITED while family B completes and respawns A only after exit proof', async () => {
        const registry = createRegistry();
        const laneA = registry.openLane('page-ops', { kind: 'pdf-page-ops', workerData: { kind: 'page-ops' } });
        const laneB = registry.openLane('qpdf', { kind: 'pdf-qpdf', workerData: { kind: 'qpdf', mjsPath: '/app/evb-qpdf.mjs' } });

        expect(children).toHaveLength(2);
        const childA1 = children[0]!;
        const childB1 = children[1]!;
        expect(childA1.args).toEqual(['page-ops']);
        expect(childA1.options.serviceName).toBe(DESKTOP_ENGINE_HOST_SERVICE_NAMES['page-ops']);
        expect(childB1.args).toEqual(['qpdf']);
        expect(childB1.options.serviceName).toBe(DESKTOP_ENGINE_HOST_SERVICE_NAMES.qpdf);

        childA1.spawn();
        childB1.spawn();
        childA1.sendEvent({ type: 'ready', lane: laneA.id });
        childB1.sendEvent({ type: 'ready', lane: laneB.id });
        await Promise.all([laneA.ready, laneB.ready]);

        const laneAErrors: Error[] = [];
        const laneBReplies: unknown[] = [];
        laneA.on('error', (error) => laneAErrors.push(error));
        laneB.on('message', (message) => laneBReplies.push(message));

        laneA.postMessage({ id: 1, op: 'rotate' }, { requestId: 1 });
        laneB.postMessage({ id: 1, op: 'rewrite' }, { requestId: 1 });

        childA1.emitFatalError('FatalError', 'v8::OOM');
        childA1.exit(134);

        await expect(laneA.exitProof).resolves.toBe(134);
        expect(laneAErrors).toHaveLength(1);
        expect(laneAErrors[0]).toBeInstanceOf(DesktopEngineHostExitError);
        expect(laneA.failure).toBe(laneAErrors[0]);
        expect(laneAErrors[0]).toMatchObject({
            code: 'DESKTOP_ENGINE_HOST_EXITED',
            family: 'page-ops',
            generation: 1,
            pid: childA1.pid,
            exitCode: 134,
            diagnostic: 'FatalError at v8::OOM',
        });

        // Family B is unaffected and completes normally.
        childB1.sendEvent({ type: 'reply', lane: laneB.id, requestId: 1, message: { ok: true } });
        expect(laneBReplies).toEqual([{ ok: true }]);
        await expect(laneB.terminate()).resolves.toBe(0);

        // Respawn generation 2 of family A, then hold its exit to verify successor waits for exit proof.
        const laneA2 = registry.openLane('page-ops', { kind: 'pdf-page-ops', workerData: { kind: 'page-ops' } });
        expect(children).toHaveLength(3);
        const childA2 = children[2]!;
        childA2.exitOnShutdown = false;
        childA2.spawn();
        childA2.sendEvent({ type: 'ready', lane: laneA2.id });
        await laneA2.ready;

        registry.getController('page-ops').beginShutdown();
        expect(childA2.requests.at(-1)).toEqual({ type: 'shutdown' });
        expect(childA2.exited).toBe(false);

        const abortedWaiter = new AbortController();
        const laneA3Aborted = registry.openLane(
            'page-ops',
            { kind: 'pdf-page-ops', workerData: { kind: 'page-ops' } },
            { signal: abortedWaiter.signal },
        );
        const laneA3 = registry.openLane('page-ops', { kind: 'pdf-page-ops', workerData: { kind: 'page-ops' } });
        laneA3.postMessage({ id: 2, op: 'probe' }, { requestId: 2 });

        // Successor must not fork while predecessor exit is still unproven.
        expect(children).toHaveLength(3);

        abortedWaiter.abort(new Error('caller canceled while waiting'));
        await expect(laneA3Aborted.ready).rejects.toThrow('caller canceled while waiting');
        await expect(laneA3Aborted.exitProof).resolves.toBe(1);

        // Predecessor exit proves process death and unblocks generation 3 for the live waiter only.
        childA2.exit(0);
        expect(children).toHaveLength(4);
        const childA3 = children[3]!;
        childA3.spawn();
        expect(childA3.requests.map((request) => request.type)).toEqual(['start', 'run']);
        expect(childA3.requests[0]).toMatchObject({ type: 'start', lane: laneA3.id });
        childA3.sendEvent({ type: 'ready', lane: laneA3.id });
        await expect(laneA3.ready).resolves.toEqual({});

        await registry.shutdown();
    });

    it('contains attributable malformed frames to one lane, displaces siblings on 5s wedged kill, and ignores late events', async () => {
        const registry = createRegistry();
        const lane0 = registry.openLane('page-ops', { kind: 'pdf-page-ops' });
        const lane1 = registry.openLane('page-ops', { kind: 'pdf-text', workerData: { pdfPath: '/work/doc.pdf' } });
        const child1 = children[0]!;
        child1.spawn();
        child1.sendEvent({ type: 'ready', lane: lane0.id });
        child1.sendEvent({ type: 'ready', lane: lane1.id });
        await Promise.all([lane0.ready, lane1.ready]);

        const lane0Errors: Error[] = [];
        const lane1Errors: Error[] = [];
        const lane1Replies: unknown[] = [];
        lane0.on('error', (error) => lane0Errors.push(error));
        lane1.on('error', (error) => lane1Errors.push(error));
        lane1.on('message', (message) => lane1Replies.push(message));

        // Attributable malformed frame (forbidden typed array payload) fails and ends only lane0.
        child1.sendRawMessage({
            type: 'reply',
            lane: lane0.id,
            message: new Uint8Array([1, 2, 3]),
        });

        expect(lane0Errors).toHaveLength(1);
        expect(lane0Errors[0]).toBeInstanceOf(DesktopEngineHostProtocolError);
        expect(lane0Errors[0]).toMatchObject({
            code: 'DESKTOP_ENGINE_HOST_PROTOCOL',
            family: 'page-ops',
            generation: 1,
            lane: lane0.id,
        });
        expect(child1.requests).toContainEqual({ type: 'end', lane: lane0.id });
        expect(child1.killed).toBe(false);
        await expect(lane0.exitProof).resolves.toBe(0);

        child1.sendEvent({ type: 'reply', lane: lane1.id, message: { type: 'result', ok: true } });
        expect(lane1Replies).toEqual([{ type: 'result', ok: true }]);
        expect(lane1Errors).toEqual([]);

        // Wedged lane2 ignores `end` past 5s grace, killing child1 and displacing sibling lane1.
        const lane2 = registry.openLane('page-ops', { kind: 'pdf-page-ops' });
        child1.sendEvent({ type: 'ready', lane: lane2.id });
        await lane2.ready;
        child1.ignoredEnds.add(lane2.id);

        let lane1ExitSettled = false;
        let lane2ExitSettled = false;
        void lane1.exitProof.then(() => {
            lane1ExitSettled = true;
        });
        void lane2.exitProof.then(() => {
            lane2ExitSettled = true;
        });

        void lane2.terminate();
        vi.advanceTimersByTime(DESKTOP_ENGINE_HOST_EXIT_GRACE_MS - 1);
        expect(child1.killed).toBe(false);
        expect(lane1Errors).toEqual([]);

        vi.advanceTimersByTime(1);
        expect(child1.killed).toBe(true);
        expect(lane1Errors).toHaveLength(1);
        expect(lane1Errors[0]).toBeInstanceOf(DesktopEngineHostDisplacedError);
        expect(lane1Errors[0]).toMatchObject({
            code: 'DESKTOP_ENGINE_HOST_DISPLACED',
            family: 'page-ops',
            generation: 1,
        });
        expect(lane2.failure).toBeUndefined();

        // Calling kill() alone does not prove exit until the process emits `exit`.
        await Promise.resolve();
        expect(lane1ExitSettled).toBe(false);
        expect(lane2ExitSettled).toBe(false);

        child1.exit(15);
        await expect(lane1.exitProof).resolves.toBe(15);
        await expect(lane2.exitProof).resolves.toBe(15);

        // Generation 2 starts cleanly and ignores any late events from retired child1.
        const lane3 = registry.openLane('page-ops', { kind: 'pdf-page-ops' });
        expect(children).toHaveLength(2);
        const child2 = children[1]!;
        child2.spawn();
        child2.sendEvent({ type: 'ready', lane: lane3.id });
        await lane3.ready;

        const lane3Errors: Error[] = [];
        const lane3Replies: unknown[] = [];
        lane3.on('error', (error) => lane3Errors.push(error));
        lane3.on('message', (message) => lane3Replies.push(message));

        child1.sendRawMessage({ type: 'reply', lane: lane3.id, message: { stale: true } });
        child1.sendRawMessage({ type: 'exited', lane: lane3.id, code: 99 });
        child1.sendRawMessage('corrupt-late-frame');

        expect(lane3.exited).toBe(false);
        expect(lane3Errors).toEqual([]);
        expect(lane3Replies).toEqual([]);
        expect(child2.killed).toBe(false);

        child2.sendEvent({ type: 'reply', lane: lane3.id, message: { fresh: true } });
        expect(lane3Replies).toEqual([{ fresh: true }]);

        await registry.shutdown();
    });

    it('accepts flat finite numeric arrays up to 120,000 elements while enforcing structural and total bounds (D4)', () => {
        const reorder100k = Array.from({ length: 100_000 }, (_, index) => index + 1);
        expect(isBoundedDesktopEnginePlainData({ id: 1, request: { kind: 'reorderPages', pageOrder: reorder100k } })).toBe(true);

        const overSingleArrayCap = Array.from({ length: 120_001 }, (_, index) => index);
        expect(isBoundedDesktopEnginePlainData({ pageOrder: overSingleArrayCap })).toBe(false);

        const overTotalNumericCap = {
            a: Array.from({ length: 100_000 }, (_, index) => index),
            b: Array.from({ length: 100_000 }, (_, index) => index),
            c: Array.from({ length: 50_000 }, (_, index) => index),
        };
        expect(isBoundedDesktopEnginePlainData(overTotalNumericCap)).toBe(false);

        const overStructuralStringCap = Array.from({ length: 20_001 }, () => 'x');
        expect(isBoundedDesktopEnginePlainData({ items: overStructuralStringCap })).toBe(false);
    });

    it('shortens empty host keepalive on 2 GiB (5s) and 4 GiB (10s) while keeping >4 GiB at 30s', async () => {
        const GIB = 1024 ** 3;
        for (const [totalRamBytes, expectedTtlMs] of [
            [2 * GIB, 5_000],
            [4 * GIB, 10_000],
            [8 * GIB, 10_000],
            [16 * GIB, 30_000],
        ] as const) {
            children.length = 0;
            const registry = createDesktopEngineHostRegistry({
                hostPath: '/app/dist-electron/desktop-engine-host.js',
                getTotalRamBytes: () => totalRamBytes,
                fork(modulePath, args, options) {
                    const child = new FakeUtilityChild(modulePath, args, options);
                    children.push(child);
                    return child;
                },
            });
            const lane = registry.openLane('djvu', { kind: 'djvu' });
            const child = children[0]!;
            child.spawn();
            child.sendEvent({ type: 'ready', lane: lane.id });
            await lane.ready;
            await lane.terminate();

            vi.advanceTimersByTime(expectedTtlMs - 1);
            expect(child.exited).toBe(false);
            vi.advanceTimersByTime(1);
            expect(child.exited).toBe(true);
            await registry.shutdown();
        }
    });

    it('enforces cross-family idle cap (1 healthy, 0 under pressure) on <=4 GiB without touching busy, pinned, or live PageOps sessions', async () => {
        const GIB = 1024 ** 3;
        let pressure: 'none' | 'moderate' | 'critical' = 'none';
        const registry = createDesktopEngineHostRegistry({
            hostPath: '/app/dist-electron/desktop-engine-host.js',
            getTotalRamBytes: () => 4 * GIB,
            getMemoryPressureLevel: () => pressure,
            onMemoryPressureChange: () => () => undefined,
            fork(modulePath, args, options) {
                const child = new FakeUtilityChild(modulePath, args, options);
                children.push(child);
                return child;
            },
        });

        // Open djvu at t=0 and finish it -> 1 idle family retained when healthy.
        const djvuLane = registry.openLane('djvu', { kind: 'djvu' });
        const djvuChild = children[0]!;
        djvuChild.spawn();
        djvuChild.sendEvent({ type: 'ready', lane: djvuLane.id });
        await djvuLane.ready;
        await djvuLane.terminate();
        expect(djvuChild.exited).toBe(false);

        // Open search at t=1000 and finish it -> exceeds healthy cap (1), so older djvu exits immediately.
        vi.advanceTimersByTime(1_000);
        const searchLane = registry.openLane('search', { kind: 'pdf-search' });
        const searchChild = children[1]!;
        searchChild.spawn();
        searchChild.sendEvent({ type: 'ready', lane: searchLane.id });
        await searchLane.ready;
        await searchLane.terminate();
        expect(djvuChild.exited).toBe(true);
        expect(searchChild.exited).toBe(false);

        // Register protected PageOps (live session) and pinned QPDF lanes: must survive moderate & critical pressure.
        const pageOpsLane = registry.openLane('page-ops', { kind: 'pdf-page-ops' });
        const pageOpsChild = children[2]!;
        pageOpsChild.spawn();
        pageOpsChild.sendEvent({ type: 'ready', lane: pageOpsLane.id });
        await pageOpsLane.ready;
        const pageOpsReclaim = vi.fn();
        registry.registerFamilyIdleLanePolicy('page-ops', {
            hasProtectedLanes: () => true,
            hasReclaimableIdleLanes: () => false,
            reclaimIdleLanes: pageOpsReclaim,
        });

        const qpdfLane = registry.openLane('qpdf', { kind: 'pdf-qpdf' });
        const qpdfChild = children[3]!;
        qpdfChild.spawn();
        qpdfChild.sendEvent({ type: 'ready', lane: qpdfLane.id });
        await qpdfLane.ready;
        let qpdfPinned = true;
        const qpdfReclaim = vi.fn(() => {
            if (!qpdfPinned) {
                void qpdfLane.terminate();
            }
        });
        registry.registerFamilyIdleLanePolicy('qpdf', {
            hasProtectedLanes: () => qpdfPinned,
            hasReclaimableIdleLanes: () => !qpdfPinned,
            reclaimIdleLanes: qpdfReclaim,
        });

        // Under moderate pressure: cap drops to 0 -> idle search host closes; protected page-ops and pinned qpdf stay alive.
        pressure = 'moderate';
        registry.applyMemoryPressure('moderate');
        expect(searchChild.exited).toBe(true);
        expect(pageOpsChild.exited).toBe(false);
        expect(qpdfChild.exited).toBe(false);
        expect(pageOpsReclaim).not.toHaveBeenCalled();
        expect(qpdfReclaim).not.toHaveBeenCalled();

        // Once QPDF is no longer pinned under critical pressure, its idle lane and host reclaim immediately.
        qpdfPinned = false;
        pressure = 'critical';
        registry.applyMemoryPressure('critical');
        expect(qpdfReclaim).toHaveBeenCalledOnce();
        await qpdfLane.exitProof;
        expect(qpdfChild.exited).toBe(true);
        expect(pageOpsChild.exited).toBe(false);

        await registry.shutdown();
    });

    it('holds an empty host past its keepalive and closes it on release after remaining keepalive or immediately once elapsed', async () => {
        const GIB = 1024 ** 3;
        const registry = createDesktopEngineHostRegistry({
            hostPath: '/app/dist-electron/desktop-engine-host.js',
            getTotalRamBytes: () => 4 * GIB,
            getMemoryPressureLevel: () => 'none',
            onMemoryPressureChange: () => () => undefined,
            fork(modulePath, args, options) {
                const child = new FakeUtilityChild(modulePath, args, options);
                children.push(child);
                return child;
            },
        });
        const controller = registry.getController('scan-cleanup');

        // Case 1: release before the 10s keepalive elapses closes after the exact remaining delay from lastActivityAt.
        const releaseBeforeExpiry = registry.holdFamilyKeepalive('scan-cleanup');
        const lane1 = registry.openLane('scan-cleanup', { kind: 'scan-cleanup-serial' });
        const child1 = children[0]!;
        child1.spawn();
        child1.sendEvent({ type: 'ready', lane: lane1.id });
        await lane1.ready;
        await lane1.terminate();
        expect(controller.getIdleSnapshot().keepaliveHoldCount).toBe(1);

        vi.advanceTimersByTime(4_000);
        expect(child1.exited).toBe(false);
        releaseBeforeExpiry();
        expect(controller.getIdleSnapshot().keepaliveHoldCount).toBe(0);
        expect(child1.exited).toBe(false);

        vi.advanceTimersByTime(5_999);
        expect(child1.exited).toBe(false);
        vi.advanceTimersByTime(1);
        expect(child1.exited).toBe(true);

        // Case 2: held empty host survives past keepalive, then closes immediately on release once elapsed.
        const releaseAfterExpiry = registry.holdFamilyKeepalive('scan-cleanup');
        const lane2 = registry.openLane('scan-cleanup', { kind: 'scan-cleanup-serial' });
        const child2 = children[1]!;
        child2.spawn();
        child2.sendEvent({ type: 'ready', lane: lane2.id });
        await lane2.ready;
        await lane2.terminate();

        vi.advanceTimersByTime(25_000);
        expect(child2.exited).toBe(false);
        expect(child2.requests.some((request) => request.type === 'shutdown')).toBe(false);

        releaseAfterExpiry();
        expect(child2.requests.at(-1)).toEqual({ type: 'shutdown' });
        expect(child2.exited).toBe(true);

        // Case 3: acquiring a hold on an already-empty host cancels its armed idle timer until released.
        const lane3 = registry.openLane('scan-cleanup', { kind: 'scan-cleanup-serial' });
        const child3 = children[2]!;
        child3.spawn();
        child3.sendEvent({ type: 'ready', lane: lane3.id });
        await lane3.ready;
        await lane3.terminate();

        vi.advanceTimersByTime(6_000);
        const releaseLateHold = registry.holdFamilyKeepalive('scan-cleanup');
        vi.advanceTimersByTime(10_000);
        expect(child3.exited).toBe(false);

        releaseLateHold();
        expect(child3.exited).toBe(true);

        await registry.shutdown();
    });

    it('ref-counts overlapping keepalive holds and makes each disposer idempotent', async () => {
        const registry = createRegistry();
        const controller = registry.getController('scan-cleanup');
        const releaseFirst = registry.holdFamilyKeepalive('scan-cleanup');
        const releaseSecond = registry.holdFamilyKeepalive('scan-cleanup');

        const lane = registry.openLane('scan-cleanup', { kind: 'scan-cleanup-serial' });
        const child = children[0]!;
        child.spawn();
        child.sendEvent({ type: 'ready', lane: lane.id });
        await lane.ready;
        await lane.terminate();

        expect(controller.getIdleSnapshot().keepaliveHoldCount).toBe(2);
        vi.advanceTimersByTime(DESKTOP_ENGINE_HOST_IDLE_KEEPALIVE_MS + 5_000);
        expect(child.exited).toBe(false);

        // Releasing the first hold twice must not release the second hold.
        releaseFirst();
        releaseFirst();
        expect(controller.getIdleSnapshot().keepaliveHoldCount).toBe(1);
        expect(child.exited).toBe(false);

        vi.advanceTimersByTime(DESKTOP_ENGINE_HOST_IDLE_KEEPALIVE_MS);
        expect(child.exited).toBe(false);

        releaseSecond();
        releaseSecond();
        expect(controller.getIdleSnapshot().keepaliveHoldCount).toBe(0);
        expect(child.exited).toBe(true);

        await registry.shutdown();
    });

    it('still closes a held empty host on closeIfIdle, constrained idle-family cap, memory pressure, and beginShutdown', async () => {
        const GIB = 1024 ** 3;
        let pressure: 'none' | 'moderate' | 'critical' = 'none';
        const registry = createDesktopEngineHostRegistry({
            hostPath: '/app/dist-electron/desktop-engine-host.js',
            getTotalRamBytes: () => 4 * GIB,
            getMemoryPressureLevel: () => pressure,
            onMemoryPressureChange: () => () => undefined,
            fork(modulePath, args, options) {
                const child = new FakeUtilityChild(modulePath, args, options);
                children.push(child);
                return child;
            },
        });
        const scanCleanupController = registry.getController('scan-cleanup');
        const releaseHold = registry.holdFamilyKeepalive('scan-cleanup');

        // 1. closeIfIdle closes a held empty host immediately.
        const lane1 = registry.openLane('scan-cleanup', { kind: 'scan-cleanup-serial' });
        const child1 = children[0]!;
        child1.spawn();
        child1.sendEvent({ type: 'ready', lane: lane1.id });
        await lane1.ready;
        await lane1.terminate();
        expect(scanCleanupController.closeIfIdle()).toBe(true);
        expect(child1.exited).toBe(true);

        // 2. Healthy 1-idle-family cap on 4 GiB closes an older held empty host when another family becomes idle.
        const lane2 = registry.openLane('scan-cleanup', { kind: 'scan-cleanup-serial' });
        const child2 = children[1]!;
        child2.spawn();
        child2.sendEvent({ type: 'ready', lane: lane2.id });
        await lane2.ready;
        await lane2.terminate();
        vi.advanceTimersByTime(15_000);
        expect(child2.exited).toBe(false);

        const djvuLane = registry.openLane('djvu', { kind: 'djvu' });
        const djvuChild = children[2]!;
        djvuChild.spawn();
        djvuChild.sendEvent({ type: 'ready', lane: djvuLane.id });
        await djvuLane.ready;
        await djvuLane.terminate();
        expect(child2.exited).toBe(true);
        expect(djvuChild.exited).toBe(false);

        // 3. Memory pressure drops idle cap to 0 and closes a held empty host immediately.
        vi.advanceTimersByTime(1_000);
        const lane3 = registry.openLane('scan-cleanup', { kind: 'scan-cleanup-serial' });
        const child3 = children[3]!;
        child3.spawn();
        child3.sendEvent({ type: 'ready', lane: lane3.id });
        await lane3.ready;
        await lane3.terminate();
        expect(djvuChild.exited).toBe(true);
        expect(child3.exited).toBe(false);

        pressure = 'moderate';
        registry.applyMemoryPressure('moderate');
        expect(child3.exited).toBe(true);

        // 4. Becoming empty while already under memory pressure still notifies onHostBecameIdle and closes immediately.
        const lane4 = registry.openLane('scan-cleanup', { kind: 'scan-cleanup-serial' });
        const child4 = children[4]!;
        child4.spawn();
        child4.sendEvent({ type: 'ready', lane: lane4.id });
        await lane4.ready;
        await lane4.terminate();
        expect(child4.exited).toBe(true);

        // 5. beginShutdown ignores active holds and closes the host immediately.
        pressure = 'none';
        registry.applyMemoryPressure('none');
        const lane5 = registry.openLane('scan-cleanup', { kind: 'scan-cleanup-serial' });
        const child5 = children[5]!;
        child5.spawn();
        child5.sendEvent({ type: 'ready', lane: lane5.id });
        await lane5.ready;
        await lane5.terminate();
        expect(child5.exited).toBe(false);

        scanCleanupController.beginShutdown();
        expect(child5.requests.at(-1)).toEqual({ type: 'shutdown' });
        expect(child5.exited).toBe(true);

        releaseHold();
        expect(scanCleanupController.getIdleSnapshot().keepaliveHoldCount).toBe(0);
        await registry.shutdown();
    });

    it('enforces a 2-idle-family cap on 8 GiB hosts including warm-idle scan-cleanup lanes and leaves >8 GiB uncapped', async () => {
        const GIB = 1024 ** 3;
        const registry8g = createDesktopEngineHostRegistry({
            hostPath: '/app/dist-electron/desktop-engine-host.js',
            getTotalRamBytes: () => 8 * GIB,
            getMemoryPressureLevel: () => 'none',
            onMemoryPressureChange: () => () => undefined,
            fork(modulePath, args, options) {
                const child = new FakeUtilityChild(modulePath, args, options);
                children.push(child);
                return child;
            },
        });

        // 1. Warm-idle scan-cleanup host (1st idle family).
        const scanLane = registry8g.openLane('scan-cleanup', { kind: 'scan-cleanup-serial' });
        const scanChild = children[0]!;
        scanChild.spawn();
        scanChild.sendEvent({ type: 'ready', lane: scanLane.id });
        await scanLane.ready;
        const scanReclaim = vi.fn(() => {
            void scanLane.terminate();
        });
        registry8g.registerFamilyIdleLanePolicy('scan-cleanup', {
            hasProtectedLanes: () => false,
            hasReclaimableIdleLanes: () => !scanLane.exited,
            reclaimIdleLanes: scanReclaim,
        });
        registry8g.notifyFamilyLaneIdle('scan-cleanup');
        expect(scanChild.exited).toBe(false);

        // 2. Empty djvu host (2nd idle family) -> both stay alive under the 2-family cap.
        vi.advanceTimersByTime(1_000);
        const djvuLane = registry8g.openLane('djvu', { kind: 'djvu' });
        const djvuChild = children[1]!;
        djvuChild.spawn();
        djvuChild.sendEvent({ type: 'ready', lane: djvuLane.id });
        await djvuLane.ready;
        await djvuLane.terminate();
        expect(scanChild.exited).toBe(false);
        expect(djvuChild.exited).toBe(false);

        // 3. Empty page-ops host (3rd idle family) -> evicts the oldest idle family (scan-cleanup warm pool).
        vi.advanceTimersByTime(1_000);
        const pageOpsLane = registry8g.openLane('page-ops', { kind: 'pdf-page-ops' });
        const pageOpsChild = children[2]!;
        pageOpsChild.spawn();
        pageOpsChild.sendEvent({ type: 'ready', lane: pageOpsLane.id });
        await pageOpsLane.ready;
        await pageOpsLane.terminate();
        expect(scanReclaim).toHaveBeenCalledOnce();
        await scanLane.exitProof;
        expect(scanChild.exited).toBe(true);
        expect(djvuChild.exited).toBe(false);
        expect(pageOpsChild.exited).toBe(false);

        await registry8g.shutdown();

        // 16 GiB hosts remain uncapped across idle families.
        children.length = 0;
        const registry16g = createDesktopEngineHostRegistry({
            hostPath: '/app/dist-electron/desktop-engine-host.js',
            getTotalRamBytes: () => 16 * GIB,
            getMemoryPressureLevel: () => 'none',
            onMemoryPressureChange: () => () => undefined,
            fork(modulePath, args, options) {
                const child = new FakeUtilityChild(modulePath, args, options);
                children.push(child);
                return child;
            },
        });
        for (const [family, kind] of [
            ['djvu', 'djvu'],
            ['page-ops', 'pdf-page-ops'],
            ['search', 'pdf-search'],
        ] as const) {
            const lane = registry16g.openLane(family, { kind });
            const child = children.at(-1)!;
            child.spawn();
            child.sendEvent({ type: 'ready', lane: lane.id });
            await lane.ready;
            await lane.terminate();
        }
        expect(children.every((child) => !child.exited)).toBe(true);
        await registry16g.shutdown();
    });
});
