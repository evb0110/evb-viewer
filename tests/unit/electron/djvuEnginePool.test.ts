import { createHash } from 'node:crypto';
import { EventEmitter, once } from 'node:events';
import { existsSync, lstatSync, writeFileSync } from 'node:fs';
import { mkdtemp, readFile, rm } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import { join, resolve } from 'node:path';
import { readDesktopWasmPins } from '../../../scripts/desktopWasmManifest.mjs';
import esbuild from 'esbuild';
import { afterAll, afterEach, beforeAll, beforeEach, describe, expect, it, vi } from 'vitest';
import type { IWasmLinearMemorySample } from '@contracts/wasmLinearMemory';
import type {
    IDesktopEngineLane,
    IDesktopEngineLaneReadyInfo,
    IDesktopEngineUtilityProcess,
    IOpenDesktopEngineLaneOptions,
} from '@electron/utils/desktopEngineHostClient';
import {
    isBoundedDesktopEnginePlainData,
    type IDesktopEngineLaneStartDescriptor,
    type TDesktopEngineHostRequest,
} from '@electron/utils/desktopEngineHostProtocol';

interface IFakeLaneControl {
    lane: FakeDjvuLane;
    start: IDesktopEngineLaneStartDescriptor;
    posted: unknown[];
    canceled: unknown[];
    exited: boolean;
    terminateCalled: boolean;
    terminateDeferred: PromiseWithResolvers<number>;
    readyDeferred: PromiseWithResolvers<IDesktopEngineLaneReadyInfo>;
    markReady: (details?: Record<string, unknown>) => void;
    failReady: (error: Error) => void;
    emitExit: (code?: number) => void;
    emitError: (error: Error) => void;
    replyOk: (id: number, result: unknown, heapBytes?: number, memory?: IWasmLinearMemorySample) => void;
    replyStaged: (id: number, stagedPath: string, payload: unknown, heapBytes?: number) => void;
}

const EMPTY_WASM = Buffer.from([0, 97, 115, 109, 1, 0, 0, 0]);
const EMPTY_WASM_SHA256 = createHash('sha256').update(EMPTY_WASM).digest('hex');

const laneControls = vi.hoisted(() => ({
    spawned: [] as IFakeLaneControl[],
    autoReady: true,
    autoExitOnTerminate: true,
    readOverride: null as (() => Promise<Buffer>) | null,
    mkdtempOverride: null as ((prefix: string) => Promise<string>) | null,
    lstatOverride: null as ((path: string, options?: unknown) => Promise<unknown>) | null,
    statOverride: null as ((path: string, options?: unknown) => Promise<unknown>) | null,
    nextLaneId: 1,
    hostProfile: {
        logicalCpus: 2,
        totalRamBytes: 4 * 1024 * 1024 * 1024,
        safeMode: false,
        detectedTier: 'low' as 'low' | 'medium' | 'high',
        performanceMode: 'auto' as const,
        tier: 'low' as 'low' | 'medium' | 'high',
    },
}));

class FakeDjvuLane extends EventEmitter implements IDesktopEngineLane {
    public readonly id = laneControls.nextLaneId++;
    public readonly family = 'djvu' as const;
    public readonly kind = 'djvu' as const;
    public failure: Error | undefined;
    public exited = false;
    public readonly control: IFakeLaneControl;
    private readonly exitDeferred = Promise.withResolvers<number>();
    private readonly readyDeferred = Promise.withResolvers<IDesktopEngineLaneReadyInfo>();

    public constructor(start: IDesktopEngineLaneStartDescriptor, options?: IOpenDesktopEngineLaneOptions) {
        super();
        void this.readyDeferred.promise.catch(() => undefined);
        const terminateDeferred = Promise.withResolvers<number>();
        void terminateDeferred.promise.catch(() => undefined);
        const control: IFakeLaneControl = {
            lane: this,
            start,
            posted: [],
            canceled: [],
            exited: false,
            terminateCalled: false,
            terminateDeferred,
            readyDeferred: this.readyDeferred,
            markReady: (details?: Record<string, unknown>) => {
                this.readyDeferred.resolve(details ? { details } : {});
            },
            failReady: (error: Error) => {
                this.failure ??= error;
                this.readyDeferred.reject(error);
            },
            emitExit: (code = 0) => {
                if (this.exited) {
                    return;
                }
                this.exited = true;
                control.exited = true;
                this.exitDeferred.resolve(code);
                this.emit('exit', code);
            },
            emitError: (error: Error) => {
                this.failure ??= error;
                this.emit('error', error);
            },
            replyOk: (id: number, result: unknown, heapBytes = 1024, memory?: IWasmLinearMemorySample) => {
                this.emit('message', { id, ok: true, heapBytes, result, memory }, { requestId: id });
            },
            replyStaged: (id: number, stagedPath: string, payload: unknown, heapBytes = 1024) => {
                const bytes = Buffer.from(JSON.stringify(payload), 'utf8');
                writeFileSync(stagedPath, bytes);
                const st = lstatSync(stagedPath, { bigint: true });
                this.emit(
                    'message',
                    {
                        id,
                        ok: true,
                        heapBytes,
                        stagedResult: {
                            path: stagedPath,
                            bytes: bytes.byteLength,
                            identity: {
                                dev: st.dev.toString(),
                                ino: st.ino.toString(),
                                size: st.size.toString(),
                                mtimeNs: st.mtimeNs.toString(),
                            },
                        },
                    },
                    { requestId: id },
                );
            },
        };
        this.control = control;
        laneControls.spawned.push(control);
        if (options?.signal?.aborted) {
            this.readyDeferred.reject(options.signal.reason ?? new DOMException('Aborted', 'AbortError'));
        } else if (laneControls.autoReady) {
            this.readyDeferred.resolve({});
        }
    }

    public get ready(): Promise<IDesktopEngineLaneReadyInfo> {
        return this.readyDeferred.promise;
    }

    public get exitProof(): Promise<number> {
        return this.exitDeferred.promise;
    }

    public postMessage(message: unknown) {
        this.control.posted.push(message);
    }

    public cancel(options?: { requestId?: number | undefined; reason?: string | undefined; message?: unknown }) {
        this.control.canceled.push(options ?? {});
    }

    public terminate(): Promise<number> {
        this.control.terminateCalled = true;
        return this.control.terminateDeferred.promise.then((code) => {
            if (laneControls.autoExitOnTerminate) {
                this.control.emitExit(code);
            }
            return code;
        });
    }
}

vi.mock('node:fs/promises', async (importOriginal) => {
    const actual = await importOriginal<typeof import('node:fs/promises')>();
    return {
        ...actual,
        readFile: (...args: Parameters<typeof actual.readFile>) =>
            laneControls.readOverride && String(args[0]).endsWith('evb-djvulibre.wasm')
                ? laneControls.readOverride()
                : actual.readFile(...args),
        mkdtemp: (...args: Parameters<typeof actual.mkdtemp>) =>
            laneControls.mkdtempOverride && String(args[0]).includes('evb-djvu-reply-')
                ? laneControls.mkdtempOverride(String(args[0]))
                : actual.mkdtemp(...args),
        lstat: (...args: Parameters<typeof actual.lstat>) =>
            laneControls.lstatOverride && String(args[0]).includes('djvu-reply-')
                ? laneControls.lstatOverride(String(args[0]), args[1])
                : actual.lstat(...args),
        stat: (...args: Parameters<typeof actual.stat>) =>
            laneControls.statOverride && String(args[0]).endsWith('evb-djvulibre.wasm')
                ? laneControls.statOverride(String(args[0]), args[1])
                : actual.stat(...args),
    };
});

vi.mock('@electron/resources/hostResourceProfile', () => ({
    getHostResourceProfileSnapshot: () => ({ ...laneControls.hostProfile }),
}));

describe('djvuEnginePool hosted utility lanes, admission, and termination proof', () => {
    beforeEach(() => {
        vi.resetModules();
        laneControls.spawned.length = 0;
        laneControls.autoReady = true;
        laneControls.autoExitOnTerminate = true;
        laneControls.readOverride = null;
        laneControls.mkdtempOverride = null;
        laneControls.lstatOverride = null;
        laneControls.statOverride = null;
        laneControls.nextLaneId = 1;
        laneControls.hostProfile = {
            logicalCpus: 2,
            totalRamBytes: 4 * 1024 * 1024 * 1024,
            safeMode: false,
            detectedTier: 'low',
            performanceMode: 'auto',
            tier: 'low',
        };
    });

    afterEach(async () => {
        const { setDjvuEngineLaneFactoryForTests, shutdownDjvuEnginePool } = await import('@electron/features/djvu/main/djvuEnginePool');
        shutdownDjvuEnginePool();
        setDjvuEngineLaneFactoryForTests(null);
        for (const control of laneControls.spawned) {
            control.terminateDeferred.resolve(0);
            if (!control.exited) {
                control.emitExit(0);
            }
        }
        await Promise.resolve();
        await Promise.resolve();
        laneControls.spawned.length = 0;
        laneControls.readOverride = null;
        laneControls.mkdtempOverride = null;
        laneControls.lstatOverride = null;
        laneControls.statOverride = null;
        vi.restoreAllMocks();
        vi.unstubAllGlobals();
    });

    it('awaits hosted startup within admission bounds, rechecks cancellation, and sends no WASM module over the wire', async () => {
        const jobBrokerModule = await import('@electron/resources/jobBroker');
        vi.spyOn(jobBrokerModule, 'getConfiguredMainJobBroker').mockReturnValue(null);
        laneControls.hostProfile = { ...laneControls.hostProfile, tier: 'medium', logicalCpus: 4, totalRamBytes: 16 * 1024 ** 3 };
        laneControls.autoReady = false;
        const compileSpy = vi.spyOn(WebAssembly, 'compile');

        const { runDjvuEngine, setDjvuEngineLaneFactoryForTests } = await import('@electron/features/djvu/main/djvuEnginePool');
        setDjvuEngineLaneFactoryForTests((start, options) => new FakeDjvuLane(start, options));

        const a = runDjvuEngine({ type: 'hasText', djvuPath: '/tmp/a.djvu' }, { memoryAdmissionTimeoutMs: null });
        const b = runDjvuEngine({ type: 'hasText', djvuPath: '/tmp/b.djvu' }, { memoryAdmissionTimeoutMs: null });
        const controller = new AbortController();
        const canceled = runDjvuEngine(
            { type: 'hasText', djvuPath: '/tmp/c.djvu' },
            { signal: controller.signal, memoryAdmissionTimeoutMs: null },
        );

        await vi.waitFor(() => expect(laneControls.spawned).toHaveLength(2));
        // Main never compiles WASM and never passes a WebAssembly.Module over the utility seam.
        expect(compileSpy).not.toHaveBeenCalled();
        for (const lane of laneControls.spawned) {
            expect(isBoundedDesktopEnginePlainData(lane.start)).toBe(true);
            expect(lane.start.kind).toBe('djvu');
            expect(lane.start.wasm?.role).toBe('djvu');
            expect(lane.start.wasm?.filePath).toMatch(/evb-djvulibre\.wasm$/u);
            expect(lane.start.workerData).not.toHaveProperty('wasmModule');
        }

        // Third request queued behind the 2-lane cap cancels cleanly without spawning a lane.
        controller.abort();
        await expect(canceled).rejects.toMatchObject({ name: 'AbortError' });
        expect(laneControls.spawned).toHaveLength(2);

        for (const lane of laneControls.spawned) {
            lane.markReady();
        }
        await vi.waitFor(() => expect(laneControls.spawned.every((lane) => lane.posted.length === 1)).toBe(true));
        for (const lane of laneControls.spawned) {
            lane.replyOk((lane.posted[0] as { id: number }).id, true);
        }
        await expect(Promise.all([a, b])).resolves.toEqual([true, true]);
    });

    it('reserves startup slots before descriptor I/O so queued cancellations cannot steal a lane and aborted starts wake waiters', async () => {
        const jobBrokerModule = await import('@electron/resources/jobBroker');
        vi.spyOn(jobBrokerModule, 'getConfiguredMainJobBroker').mockReturnValue(null);
        laneControls.hostProfile = { ...laneControls.hostProfile, tier: 'medium', logicalCpus: 4, totalRamBytes: 16 * 1024 ** 3 };
        laneControls.autoReady = false;

        const firstStatGate = Promise.withResolvers<void>();
        const secondStatGate = Promise.withResolvers<void>();
        const thirdStatGate = Promise.withResolvers<void>();
        let statCalls = 0;
        laneControls.statOverride = async () => {
            const call = ++statCalls;
            if (call === 1) {
                await firstStatGate.promise;
            } else if (call === 2) {
                await secondStatGate.promise;
            } else if (call === 3) {
                await thirdStatGate.promise;
            }
            return { dev: 1n, ino: 2n, size: 8n, mtimeNs: 3n, isFile: () => true };
        };

        const { runDjvuEngine, setDjvuEngineLaneFactoryForTests } = await import('@electron/features/djvu/main/djvuEnginePool');
        setDjvuEngineLaneFactoryForTests((start, options) => new FakeDjvuLane(start, options));

        const firstController = new AbortController();
        const queuedController = new AbortController();
        const first = runDjvuEngine(
            { type: 'hasText', djvuPath: '/tmp/first.djvu' },
            { signal: firstController.signal, memoryAdmissionTimeoutMs: null },
        );
        const second = runDjvuEngine({ type: 'hasText', djvuPath: '/tmp/second.djvu' }, { memoryAdmissionTimeoutMs: null });
        const queuedCanceled = runDjvuEngine(
            { type: 'hasText', djvuPath: '/tmp/queued-canceled.djvu' },
            { signal: queuedController.signal, memoryAdmissionTimeoutMs: null },
        );
        const fourth = runDjvuEngine({ type: 'hasText', djvuPath: '/tmp/fourth.djvu' }, { memoryAdmissionTimeoutMs: null });

        await vi.waitFor(() => expect(statCalls).toBe(2));
        expect(laneControls.spawned).toHaveLength(0);

        // The third request queued behind the two pending starts and aborts without touching descriptor I/O.
        queuedController.abort();
        await expect(queuedCanceled).rejects.toMatchObject({ name: 'AbortError' });
        expect(statCalls).toBe(2);

        // Aborting an in-flight descriptor build frees its reserved startup slot for the next waiter.
        firstController.abort();
        await expect(first).rejects.toMatchObject({ name: 'AbortError' });
        await vi.waitFor(() => expect(statCalls).toBe(3));

        secondStatGate.resolve();
        thirdStatGate.resolve();
        await vi.waitFor(() => expect(laneControls.spawned).toHaveLength(2));
        for (const lane of laneControls.spawned) {
            lane.markReady();
        }
        await vi.waitFor(() => expect(laneControls.spawned.every((lane) => lane.posted.length === 1)).toBe(true));
        for (const lane of laneControls.spawned) {
            lane.replyOk((lane.posted[0] as { id: number }).id, true);
        }
        await expect(Promise.all([second, fourth])).resolves.toEqual([true, true]);
    });

    it('delivers the same internally verified module to two lanes while main-to-host wire carries only path, witness, and controls', async () => {
        vi.stubGlobal('__EVB_DESKTOP_WASM_SHA256__', { djvu: EMPTY_WASM_SHA256 });
        const jobBrokerModule = await import('@electron/resources/jobBroker');
        vi.spyOn(jobBrokerModule, 'getConfiguredMainJobBroker').mockReturnValue(null);
        laneControls.hostProfile = { ...laneControls.hostProfile, tier: 'medium', logicalCpus: 4, totalRamBytes: 16 * 1024 ** 3 };

        const fakeModule = new WebAssembly.Module(EMPTY_WASM);
        const compileSpy = vi.spyOn(WebAssembly, 'compile').mockResolvedValue(fakeModule);
        laneControls.readOverride = () => Promise.resolve(EMPTY_WASM);

        const constructedWorkers: Array<{
            workerPath: string;
            workerData: Record<string, unknown>;
            posted: unknown[];
            emitter: EventEmitter;
        }> = [];
        const wireRequests: TDesktopEngineHostRequest[] = [];

        const { createDesktopEngineHostController } = await import('@electron/utils/desktopEngineHostClient');
        const { loadVerifiedWasmModule } = await import('@node-runtime/verifiedWasmLoader');
        const { runDjvuEngine, setDjvuEngineLaneFactoryForTests } = await import('@electron/features/djvu/main/djvuEnginePool');

        // Simulated utility host executing the real verified loader cache and inner Worker construction.
        class InProcessDjvuUtilityChild extends EventEmitter implements IDesktopEngineUtilityProcess {
            public readonly pid = 42_001;
            public killed = false;
            private readonly laneWorkers = new Map<number, EventEmitter>();

            public postMessage(request: unknown) {
                const typed = request as TDesktopEngineHostRequest;
                wireRequests.push(typed);
                if (typed.type === 'start') {
                    void loadVerifiedWasmModule({
                        role: typed.start.wasm!.role,
                        filePath: typed.start.wasm!.filePath,
                        expectedSha256: typed.start.wasm!.expectedSha256,
                        expectedFileIdentity: typed.start.wasm!.expectedFileIdentity,
                        cache: typed.start.wasm!.cache ?? true,
                    }).then(({ module, sha256 }) => {
                        const workerEmitter = new EventEmitter();
                        const workerRecord = {
                            workerPath: 'djvu-engine-worker.js',
                            workerData: { ...(typed.start.workerData ?? {}), wasmModule: module },
                            posted: [] as unknown[],
                            emitter: workerEmitter,
                        };
                        constructedWorkers.push(workerRecord);
                        this.laneWorkers.set(typed.lane, workerEmitter);
                        workerEmitter.on('message', (payload: unknown) => {
                            this.emit('message', { type: 'reply', lane: typed.lane, message: payload });
                        });
                        this.emit('message', { type: 'ready', lane: typed.lane, details: { sha256 } });
                    });
                } else if (typed.type === 'run') {
                    const workerRecord = constructedWorkers.find((w) => w.emitter === this.laneWorkers.get(typed.lane));
                    workerRecord?.posted.push(typed.message);
                } else if (typed.type === 'end') {
                    this.laneWorkers.delete(typed.lane);
                    this.emit('message', { type: 'exited', lane: typed.lane, code: 0 });
                } else if (typed.type === 'shutdown') {
                    this.emit('exit', 0);
                }
            }

            public kill() {
                this.killed = true;
                this.emit('exit', 15);
                return true;
            }
        }

        let child: InProcessDjvuUtilityChild | null = null;
        const controller = createDesktopEngineHostController({
            family: 'djvu',
            hostPath: '/app/dist-electron/desktop-engine-host.js',
            fork() {
                child = new InProcessDjvuUtilityChild();
                queueMicrotask(() => child?.emit('spawn'));
                return child;
            },
        });
        setDjvuEngineLaneFactoryForTests((start, options) => controller.openLane(start, options));

        try {
            const reqA = runDjvuEngine({ type: 'hasText', djvuPath: '/tmp/doc-a.djvu' }, { memoryAdmissionTimeoutMs: null });
            const reqB = runDjvuEngine({ type: 'hasText', djvuPath: '/tmp/doc-b.djvu' }, { memoryAdmissionTimeoutMs: null });
            await vi.waitFor(() =>
                expect(constructedWorkers.every((w) => w.posted.length === 1) && constructedWorkers.length === 2).toBe(true),
            );

            // Every frame on the main-to-host wire is strictly bounded plain data (path + witness + controls only).
            const startFrames = wireRequests.filter(
                (req): req is Extract<TDesktopEngineHostRequest, { type: 'start' }> => req.type === 'start',
            );
            expect(startFrames).toHaveLength(2);
            for (const frame of startFrames) {
                expect(isBoundedDesktopEnginePlainData(frame)).toBe(true);
                expect(frame.start.wasm).toMatchObject({
                    role: 'djvu',
                    filePath: expect.stringMatching(/evb-djvulibre\.wasm$/u),
                    expectedFileIdentity: expect.any(String),
                    cache: true,
                });
                expect(frame.start.workerData).not.toHaveProperty('wasmModule');
            }

            // Inside the utility host, the module compiled once and both threads received the exact same verified Module.
            expect(compileSpy).toHaveBeenCalledTimes(1);
            expect(constructedWorkers[0]!.workerData.wasmModule).toBe(fakeModule);
            expect(constructedWorkers[1]!.workerData.wasmModule).toBe(constructedWorkers[0]!.workerData.wasmModule);

            for (const w of constructedWorkers) {
                const req = w.posted[0] as { id: number };
                w.emitter.emit('message', { id: req.id, ok: true, heapBytes: 1024, result: true });
            }
            await expect(Promise.all([reqA, reqB])).resolves.toEqual([true, true]);
        } finally {
            await controller.shutdown();
        }
    });

    it('scales DjVu engine pool size safely across host resource tiers while keeping low/2-core/8-GiB at 1', async () => {
        const { resolveDjvuEnginePoolSize } = await import('@electron/features/djvu/main/djvuEnginePool');
        const GIB = 1024 ** 3;

        expect(resolveDjvuEnginePoolSize({ tier: 'low', logicalCpus: 2, totalRamBytes: 4 * GIB })).toBe(1);
        expect(resolveDjvuEnginePoolSize({ tier: 'low', logicalCpus: 4, totalRamBytes: 8 * GIB })).toBe(1);
        expect(resolveDjvuEnginePoolSize({ tier: 'high', logicalCpus: 2, totalRamBytes: 16 * GIB })).toBe(1);
        expect(resolveDjvuEnginePoolSize({ tier: 'high', logicalCpus: 8, totalRamBytes: 8 * GIB })).toBe(1);
        expect(resolveDjvuEnginePoolSize({ tier: 'medium', logicalCpus: 6, totalRamBytes: 16 * GIB })).toBe(2);
        expect(resolveDjvuEnginePoolSize({ tier: 'high', logicalCpus: 8, totalRamBytes: 16 * GIB })).toBe(3);
        expect(resolveDjvuEnginePoolSize({ tier: 'high', logicalCpus: 12, totalRamBytes: 32 * GIB })).toBe(4);
    });

    it('retires a worker whose retained sample exceeds 256 MiB despite a small legacy heapBytes, awaits its exit event, and spawns a fresh worker next', async () => {
        laneControls.autoExitOnTerminate = false;
        const jobBrokerModule = await import('@electron/resources/jobBroker');
        vi.spyOn(jobBrokerModule, 'getConfiguredMainJobBroker').mockReturnValue(null);

        const { runDjvuEngine, setDjvuEngineLaneFactoryForTests } = await import('@electron/features/djvu/main/djvuEnginePool');
        setDjvuEngineLaneFactoryForTests((start, options) => new FakeDjvuLane(start, options));

        const firstRequest = runDjvuEngine(
            {
                type: 'renderPageToFile',
                djvuPath: '/tmp/huge.djvu',
                pageNumber: 1,
                outputPath: '/tmp/huge.ppm',
                options: { format: 'ppm' },
            },
            { memoryAdmissionTimeoutMs: null },
        );
        await vi.waitFor(() => expect(laneControls.spawned).toHaveLength(1));
        const firstLane = laneControls.spawned[0]!;
        await vi.waitFor(() => expect(firstLane.posted).toHaveLength(1));
        const firstPosted = firstLane.posted[0] as { id: number };

        let firstSettled = false;
        void firstRequest.then(
            () => {
                firstSettled = true;
            },
            () => {
                firstSettled = true;
            },
        );

        // Reply reports linear heap > 256 MiB (e.g., 478.4 MiB measured for 10,000x8,001).
        firstLane.replyOk(firstPosted.id, { width: 10_000, height: 8_001, present: true }, 1024, {
            scope: 'djvu',
            generation: 1,
            peakLinearBytes: 478 * 1024 * 1024,
            retainedLinearBytes: 478 * 1024 * 1024,
        });
        await Promise.resolve();
        await Promise.resolve();
        expect(firstLane.terminateCalled).toBe(true);
        // Even if terminate() resolves before the exit event fires, the caller waits for exit.
        firstLane.terminateDeferred.resolve(0);
        await Promise.resolve();
        await Promise.resolve();
        expect(firstSettled).toBe(false);

        firstLane.emitExit(0);
        await expect(firstRequest).resolves.toEqual({ width: 10_000, height: 8_001, present: true });

        // Next request must receive a newly spawned lane.
        const secondRequest = runDjvuEngine({ type: 'hasText', djvuPath: '/tmp/next.djvu' }, { memoryAdmissionTimeoutMs: null });
        await vi.waitFor(() => expect(laneControls.spawned).toHaveLength(2));
        const secondLane = laneControls.spawned[1]!;
        await vi.waitFor(() => expect(secondLane.posted).toHaveLength(1));
        const secondPosted = secondLane.posted[0] as { id: number };
        secondLane.replyOk(secondPosted.id, false, 300 * 1024 * 1024, {
            scope: 'djvu',
            generation: 1,
            peakLinearBytes: 300 * 1024 * 1024,
            retainedLinearBytes: 16 * 1024 * 1024,
        });
        await expect(secondRequest).resolves.toBe(false);
        expect(secondLane.terminateCalled).toBe(false);
    });

    it('does not strand a warm lane when staged response directory creation fails (S1)', async () => {
        const jobBrokerModule = await import('@electron/resources/jobBroker');
        vi.spyOn(jobBrokerModule, 'getConfiguredMainJobBroker').mockReturnValue(null);

        const { runDjvuEngine, setDjvuEngineLaneFactoryForTests } = await import('@electron/features/djvu/main/djvuEnginePool');
        setDjvuEngineLaneFactoryForTests((start, options) => new FakeDjvuLane(start, options));

        // Warm a single idle lane (pool size = 1 on low tier).
        const warmReq = runDjvuEngine({ type: 'hasText', djvuPath: '/tmp/warm.djvu' }, { memoryAdmissionTimeoutMs: null });
        await vi.waitFor(() => expect(laneControls.spawned[0]?.posted).toHaveLength(1), { interval: 2 });
        const warmLane = laneControls.spawned[0]!;
        warmLane.replyOk((warmLane.posted[0] as { id: number }).id, true);
        await expect(warmReq).resolves.toBe(true);

        // Fail response-dir creation with ENOSPC before lane reservation.
        laneControls.mkdtempOverride = () => Promise.reject(Object.assign(new Error('no space left on device'), { code: 'ENOSPC' }));
        await expect(runDjvuEngine({ type: 'getDocInfo', djvuPath: '/tmp/warm.djvu' }, { memoryAdmissionTimeoutMs: null })).rejects.toThrow(
            'no space left on device',
        );
        expect(warmLane.posted).toHaveLength(1);

        // The warm lane must remain idle and reusable on the next request without spawning a new lane.
        laneControls.mkdtempOverride = null;
        const nextReq = runDjvuEngine({ type: 'getMetadata', djvuPath: '/tmp/warm.djvu' }, { memoryAdmissionTimeoutMs: null });
        await vi.waitFor(() => expect(warmLane.posted).toHaveLength(2), { interval: 2 });
        expect(laneControls.spawned).toHaveLength(1);
        warmLane.replyOk((warmLane.posted[1] as { id: number }).id, { title: 'ok' });
        await expect(nextReq).resolves.toEqual({ title: 'ok' });
    });

    it('batches large explicit pageNumbers arrays within the 20,000-node frame budget and preserves order and abort (S4)', async () => {
        const jobBrokerModule = await import('@electron/resources/jobBroker');
        vi.spyOn(jobBrokerModule, 'getConfiguredMainJobBroker').mockReturnValue(null);

        const { DJVU_ENGINE_MAX_PAGE_NUMBERS_PER_REQUEST, runDjvuEngine, setDjvuEngineLaneFactoryForTests } =
            await import('@electron/features/djvu/main/djvuEnginePool');
        setDjvuEngineLaneFactoryForTests((start, options) => {
            const lane = new FakeDjvuLane(start, options);
            const origPost = lane.postMessage.bind(lane);
            lane.postMessage = (message: unknown) => {
                expect(isBoundedDesktopEnginePlainData(message)).toBe(true);
                origPost(message);
                const req = message as { id: number; type: string; pageNumbers?: number[] };
                queueMicrotask(() => {
                    if (req.type === 'getPageSizes') {
                        lane.control.replyOk(
                            req.id,
                            (req.pageNumbers ?? []).map((p) => ({ width: p, height: p * 2, dpi: 300 })),
                        );
                    } else if (req.type === 'getPageStructures') {
                        lane.control.replyOk(
                            req.id,
                            (req.pageNumbers ?? []).map((p) => ({ pageNumber: p, chunks: [] })),
                        );
                    }
                });
            };
            return lane;
        });

        const twentyThousandPages = Array.from({ length: 20_000 }, (_, index) => index + 1);
        const sizes = await runDjvuEngine(
            {
                type: 'getPageSizes',
                djvuPath: '/tmp/huge-pages.djvu',
                pageNumbers: twentyThousandPages,
            },
            { memoryAdmissionTimeoutMs: null },
        );
        expect(sizes).toHaveLength(20_000);
        expect(sizes[0]).toEqual({ width: 1, height: 2, dpi: 300 });
        expect(sizes[19_999]).toEqual({ width: 20_000, height: 40_000, dpi: 300 });

        const lane = laneControls.spawned[0]!;
        const expectedSlices = Math.ceil(20_000 / DJVU_ENGINE_MAX_PAGE_NUMBERS_PER_REQUEST);
        expect(lane.posted).toHaveLength(expectedSlices);
        for (const msg of lane.posted as Array<{ pageNumbers: number[] }>) {
            expect(msg.pageNumbers.length).toBeLessThanOrEqual(DJVU_ENGINE_MAX_PAGE_NUMBERS_PER_REQUEST);
        }

        // Abort between batches stops remaining slices for getPageStructures.
        const controller = new AbortController();
        const postedBeforeAbort = lane.posted.length;
        const origPost = lane.lane.postMessage.bind(lane.lane);
        lane.lane.postMessage = (message: unknown) => {
            origPost(message);
            controller.abort();
        };
        await expect(
            runDjvuEngine(
                { type: 'getPageStructures', djvuPath: '/tmp/huge-pages.djvu', pageNumbers: twentyThousandPages },
                { signal: controller.signal, memoryAdmissionTimeoutMs: null },
            ),
        ).rejects.toMatchObject({ name: 'AbortError' });
        expect(lane.posted.length).toBe(postedBeforeAbort + 1);
    });

    it('keeps abort signal and deadline timer active during staged response read without killing the parked lane (S5)', async () => {
        const jobBrokerModule = await import('@electron/resources/jobBroker');
        vi.spyOn(jobBrokerModule, 'getConfiguredMainJobBroker').mockReturnValue(null);

        const { runDjvuEngine, setDjvuEngineLaneFactoryForTests } = await import('@electron/features/djvu/main/djvuEnginePool');
        let onPosted: ((lane: FakeDjvuLane, message: { id: number; responsePath: string }) => void) | null = null;
        setDjvuEngineLaneFactoryForTests((start, options) => {
            const fakeLane = new FakeDjvuLane(start, options);
            const origPost = fakeLane.postMessage.bind(fakeLane);
            fakeLane.postMessage = (message: unknown) => {
                origPost(message);
                onPosted?.(fakeLane, message as { id: number; responsePath: string });
            };
            return fakeLane;
        });

        const actualFs = await vi.importActual<typeof import('node:fs/promises')>('node:fs/promises');

        // Case 1: Abort fires while staged response read is paused.
        const abortGate = Promise.withResolvers<void>();
        const abortReadStarted = Promise.withResolvers<void>();
        laneControls.lstatOverride = async (path, options) => {
            abortReadStarted.resolve();
            await abortGate.promise;
            return actualFs.lstat(path, options as Parameters<typeof actualFs.lstat>[1]);
        };
        let req1Path = '';
        onPosted = (fakeLane, req) => {
            req1Path = req.responsePath;
            fakeLane.control.replyStaged(req.id, req.responsePath, { title: 'should-not-resolve' });
        };

        const controller = new AbortController();
        const abortedReq = runDjvuEngine(
            { type: 'getMetadata', djvuPath: '/tmp/staged-abort.djvu' },
            { signal: controller.signal, memoryAdmissionTimeoutMs: null },
        );
        await abortReadStarted.promise;
        controller.abort();
        await expect(abortedReq).rejects.toMatchObject({ name: 'AbortError' });
        const lane = laneControls.spawned[0]!;
        expect(lane.terminateCalled).toBe(false);
        abortGate.resolve();
        await vi.waitFor(() => expect(existsSync(req1Path)).toBe(false), { interval: 2 });

        // Case 2: Deadline timer expires while staged response read is paused.
        const timeoutGate = Promise.withResolvers<void>();
        const timeoutReadStarted = Promise.withResolvers<void>();
        laneControls.lstatOverride = async (path, options) => {
            timeoutReadStarted.resolve();
            await timeoutGate.promise;
            return actualFs.lstat(path, options as Parameters<typeof actualFs.lstat>[1]);
        };
        let req2Path = '';
        onPosted = (fakeLane, req) => {
            req2Path = req.responsePath;
            fakeLane.control.replyStaged(req.id, req.responsePath, { title: 'should-timeout' });
        };
        const timedOutReq = runDjvuEngine(
            { type: 'getMetadata', djvuPath: '/tmp/staged-timeout.djvu' },
            { timeoutMs: 15, memoryAdmissionTimeoutMs: null },
        );
        await timeoutReadStarted.promise;
        await expect(timedOutReq).rejects.toThrow('DjVuLibre engine timed out');
        expect(lane.terminateCalled).toBe(false);
        timeoutGate.resolve();
        await vi.waitFor(() => expect(existsSync(req2Path)).toBe(false), { interval: 2 });
    });
});

describe('djvuEnginePool real-worker high-water retirement failure (S2)', () => {
    let harnessDir = '';
    let workerBundlePath = '';
    let compiledWasmModule: WebAssembly.Module;

    beforeAll(async () => {
        harnessDir = await mkdtemp(join(tmpdir(), 'djvu-pool-s2-real-worker-'));
        workerBundlePath = join(harnessDir, 'djvu-engine-worker.mjs');
        const [, wasmBytes] = await Promise.all([
            esbuild.build({
                entryPoints: [resolve('electron/features/djvu/main/djvuEngineWorker.ts')],
                bundle: true,
                platform: 'node',
                format: 'esm',
                tsconfig: resolve('tsconfig.base.json'),
                define: { __EVB_DESKTOP_WASM_SHA256__: JSON.stringify(readDesktopWasmPins(process.cwd())) },
                outfile: workerBundlePath,
            }),
            readFile(resolve('public/wasm/evb-djvulibre.wasm')),
        ]);
        compiledWasmModule = await WebAssembly.compile(wasmBytes);
    });

    afterAll(async () => {
        if (harnessDir) {
            await rm(harnessDir, { recursive: true, force: true });
        }
    });

    it('reports retained DjVu memory from the real Desktop worker on success and failure', async () => {
        const { Worker } = await import('node:worker_threads');
        const worker = new Worker(workerBundlePath, {
            workerData: { engineDir: resolve('public/wasm'), wasmModule: compiledWasmModule },
        });
        try {
            const request = async (id: number, djvuPath: string) => {
                const reply = once(worker, 'message');
                worker.postMessage({ id, type: 'hasText', djvuPath });
                const [message] = await reply;
                return message;
            };
            const success = await request(1, resolve('tests/fixtures/djvu/sources/photo-art.djvu'));
            expect(success).toMatchObject({ id: 1, ok: true, memory: { scope: 'djvu', generation: 1 } });
            const retained = success.memory.retainedLinearBytes;
            expect(retained).toBeGreaterThan(0);
            expect(retained % 65_536).toBe(0);
            expect(success.memory.peakLinearBytes).toBeGreaterThanOrEqual(retained);
            const failure = await request(2, join(harnessDir, 'missing.djvu'));
            expect(failure).toMatchObject({
                id: 2,
                ok: false,
                memory: { scope: 'djvu', generation: 1, retainedLinearBytes: retained, peakLinearBytes: retained },
            });
        } finally {
            await worker.terminate();
        }
    });
});
