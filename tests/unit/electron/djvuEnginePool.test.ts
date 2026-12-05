import {createHash} from 'node:crypto';
import {EventEmitter, once} from 'node:events';
import {mkdtemp, rm} from 'node:fs/promises';
import {tmpdir} from 'node:os';
import {join, resolve} from 'node:path';
import {readDesktopWasmPins} from '../../../scripts/desktopWasmManifest.mjs';
import esbuild from 'esbuild';
import {afterAll, afterEach, beforeAll, beforeEach, describe, expect, it, vi} from 'vitest';
import {getUnprovenNativeTerminationDetail} from '@electron/utils/nativeTerminationProof';
import type {IWasmLinearMemorySample} from '@contracts/wasmLinearMemory';
import type {IJobBrokerRunContext} from '@electron/resources/jobBroker';

interface IFakeWorkerControl {
    worker: FakeWorker;
    posted: unknown[];
    exited: boolean;
    terminateCalled: boolean;
    terminateDeferred: PromiseWithResolvers<number>;
    startup: {engineDir: string; wasmModule?: WebAssembly.Module};
    emitExit: (code?: number) => void;
    emitError: (error: Error) => void;
    replyOk: (id: number, result: unknown, heapBytes?: number, memory?: IWasmLinearMemorySample) => void;
}

const EMPTY_WASM = Buffer.from([0, 97, 115, 109, 1, 0, 0, 0]);
const EMPTY_WASM_SHA256 = createHash('sha256').update(EMPTY_WASM).digest('hex');

const workerControls = vi.hoisted(() => ({
    spawned: [] as IFakeWorkerControl[],
    autoExitOnTerminate: true,
    readOverride: null as (() => Promise<Buffer>) | null,
    cloneFailure: false,
    attempts: [] as Array<{engineDir: string; wasmModule?: WebAssembly.Module}>,
    hostProfile: {
        logicalCpus: 2,
        totalRamBytes: 4 * 1024 * 1024 * 1024,
        safeMode: false,
        detectedTier: 'low' as 'low' | 'medium' | 'high',
        performanceMode: 'auto' as const,
        tier: 'low' as 'low' | 'medium' | 'high',
    },
}));

class FakeWorker extends EventEmitter {
    public readonly control: IFakeWorkerControl;

    public constructor(_path: string, options: {workerData: {engineDir: string; wasmModule?: WebAssembly.Module}}) {
        super();
        workerControls.attempts.push(options.workerData);
        if (workerControls.cloneFailure && options.workerData.wasmModule) {
            workerControls.cloneFailure = false;
            throw new DOMException('clone', 'DataCloneError');
        }
        const terminateDeferred = Promise.withResolvers<number>();
        // Prevent Node/Vitest unhandled rejection noise when tests reject before the abort grace escalates.
        void terminateDeferred.promise.catch(() => undefined);
        const control: IFakeWorkerControl = {
            worker: this,
            startup: options.workerData,
            posted: [],
            exited: false,
            terminateCalled: false,
            terminateDeferred,
            emitExit: (code = 0) => {
                if (control.exited) {
                    return;
                }
                control.exited = true;
                this.emit('exit', code);
            },
            emitError: (error: Error) => {
                this.emit('error', error);
            },
            replyOk: (id: number, result: unknown, heapBytes = 1024, memory?: IWasmLinearMemorySample) => {
                this.emit('message', {id, ok: true, heapBytes, result, memory});
            },
        };
        this.control = control;
        workerControls.spawned.push(control);
    }

    public postMessage(message: unknown) {
        this.control.posted.push(message);
    }

    public terminate() {
        this.control.terminateCalled = true;
        return this.control.terminateDeferred.promise.then((code) => {
            if (workerControls.autoExitOnTerminate) {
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
            workerControls.readOverride && String(args[0]).endsWith('evb-djvulibre.wasm')
                ? workerControls.readOverride()
                : actual.readFile(...args),
    };
});

vi.mock('node:worker_threads', async (importOriginal) => {
    const actual = await importOriginal<typeof import('node:worker_threads')>();
    return {
        ...actual,
        Worker: FakeWorker,
    };
});

vi.mock('@electron/resources/hostResourceProfile', () => ({
    getHostResourceProfileSnapshot: () => ({...workerControls.hostProfile}),
}));

describe('djvuEnginePool termination settlement and broker admission (P0-2 / G-0b)', () => {
    beforeEach(() => {
        vi.resetModules();
        workerControls.spawned.length = 0;
        workerControls.attempts.length = 0;
        workerControls.readOverride = null;
        workerControls.cloneFailure = false;
        workerControls.autoExitOnTerminate = true;
        workerControls.hostProfile = {
            logicalCpus: 2,
            totalRamBytes: 4 * 1024 * 1024 * 1024,
            safeMode: false,
            detectedTier: 'low',
            performanceMode: 'auto',
            tier: 'low',
        };
    });

    afterEach(async () => {
        const {shutdownDjvuEnginePool} = await import('@electron/features/djvu/main/djvuEnginePool');
        shutdownDjvuEnginePool();
        for (const control of workerControls.spawned) {
            control.terminateDeferred.resolve(0);
            if (!control.exited) {
                control.emitExit(0);
            }
        }
        await Promise.resolve();
        await Promise.resolve();
        workerControls.spawned.length = 0;
        workerControls.readOverride = null;
        vi.restoreAllMocks();
        vi.unstubAllGlobals();
    });

    it('shares cold startup, rechecks cancellation and falls back after a clone failure', async () => {
        vi.stubGlobal('__EVB_DESKTOP_WASM_SHA256__', {djvu: EMPTY_WASM_SHA256});
        const jobBrokerModule = await import('@electron/resources/jobBroker');
        vi.spyOn(jobBrokerModule, 'getConfiguredMainJobBroker').mockReturnValue(null);
        workerControls.hostProfile = {...workerControls.hostProfile, tier: 'medium', logicalCpus: 4, totalRamBytes: 16 * 1024 ** 3};
        const read = Promise.withResolvers<Buffer>();
        const readSpy = vi.fn(() => read.promise);
        workerControls.readOverride = readSpy;
        const compileSpy = vi.spyOn(WebAssembly, 'compile');
        const {runDjvuEngine} = await import('@electron/features/djvu/main/djvuEnginePool');
        const a = runDjvuEngine({type: 'hasText', djvuPath: '/tmp/a.djvu'});
        const b = runDjvuEngine({type: 'hasText', djvuPath: '/tmp/b.djvu'});
        const controller = new AbortController();
        const canceled = runDjvuEngine({type: 'hasText', djvuPath: '/tmp/c.djvu'}, {signal: controller.signal});
        await vi.waitFor(() => expect(readSpy).toHaveBeenCalledTimes(1));
        controller.abort();
        await expect(canceled).rejects.toMatchObject({name: 'AbortError'});
        expect(workerControls.spawned).toHaveLength(0);
        read.resolve(EMPTY_WASM);
        await vi.waitFor(() => expect(workerControls.spawned).toHaveLength(2));
        expect(compileSpy).toHaveBeenCalledTimes(1);
        expect(workerControls.spawned[0]!.startup.wasmModule).toBeInstanceOf(WebAssembly.Module);
        expect(workerControls.spawned[1]!.startup.wasmModule).toBe(workerControls.spawned[0]!.startup.wasmModule);
        for (const worker of workerControls.spawned) {
            worker.replyOk((worker.posted[0] as {id: number}).id, true);
        }
        await expect(Promise.all([a, b])).resolves.toEqual([true, true]);
        for (const worker of workerControls.spawned) {
            worker.emitExit();
        }
        workerControls.cloneFailure = true;
        const fallback = runDjvuEngine({type: 'hasText', djvuPath: '/tmp/fallback.djvu'});
        await vi.waitFor(() => expect(workerControls.spawned).toHaveLength(3));
        expect(workerControls.attempts.at(-2)?.wasmModule).toBeInstanceOf(WebAssembly.Module);
        expect(workerControls.attempts.at(-1)).toEqual({engineDir: workerControls.attempts.at(-2)?.engineDir});
        const worker = workerControls.spawned[2]!;
        worker.replyOk((worker.posted[0] as {id: number}).id, true);
        await expect(fallback).resolves.toBe(true);
    });

    it('times out a stalled cold startup without canceling the shared compile', async () => {
        vi.stubGlobal('__EVB_DESKTOP_WASM_SHA256__', {djvu: EMPTY_WASM_SHA256});
        const jobBrokerModule = await import('@electron/resources/jobBroker');
        vi.spyOn(jobBrokerModule, 'getConfiguredMainJobBroker').mockReturnValue(null);
        const read = Promise.withResolvers<Buffer>();
        const readSpy = vi.fn(() => read.promise);
        workerControls.readOverride = readSpy;
        const {runDjvuEngine} = await import('@electron/features/djvu/main/djvuEnginePool');
        const timed = runDjvuEngine({type: 'hasText', djvuPath: '/tmp/timed.djvu'}, {timeoutMs: 20});
        const other = runDjvuEngine({type: 'hasText', djvuPath: '/tmp/other.djvu'}, {timeoutMs: 2000});
        await expect(timed).rejects.toThrow('DjVuLibre engine timed out');
        expect(workerControls.spawned).toHaveLength(0);
        read.resolve(EMPTY_WASM);
        await vi.waitFor(() => expect(workerControls.spawned).toHaveLength(1));
        expect(readSpy).toHaveBeenCalledTimes(1);
        const worker = workerControls.spawned[0]!;
        worker.replyOk((worker.posted[0] as {id: number}).id, true);
        await expect(other).resolves.toBe(true);
    });

    it('does not settle callers on abort or worker error until worker termination completes', async () => {
        vi.stubGlobal('__EVB_DESKTOP_WASM_SHA256__', {djvu: EMPTY_WASM_SHA256});
        workerControls.readOverride = async () => EMPTY_WASM;
        const {runDjvuEngine} = await import('@electron/features/djvu/main/djvuEnginePool');
        const controller = new AbortController();
        const proofs: Array<Promise<boolean>> = [];

        const pending = (
            runDjvuEngine as (
                payload: {type: 'hasText'; djvuPath: string},
                options?: {signal?: AbortSignal; onTerminationProof?: (proof: Promise<boolean>) => void},
            ) => Promise<boolean>
        )({type: 'hasText', djvuPath: '/tmp/sample.djvu'}, {signal: controller.signal, onTerminationProof: (proof) => proofs.push(proof)});

        await vi.waitFor(() => expect(workerControls.spawned).toHaveLength(1));
        const first = workerControls.spawned[0]!;
        let settled = false;
        void pending.then(
            () => {
                settled = true;
            },
            () => {
                settled = true;
            },
        );

        controller.abort(new DOMException('Canceled', 'AbortError'));
        await Promise.resolve();
        await Promise.resolve();
        // Caller MUST NOT settle before worker.terminate() resolves / worker exits.
        expect(settled).toBe(false);

        first.terminateDeferred.resolve(1);
        await expect(pending).rejects.toThrow('Canceled');
        expect(proofs).toHaveLength(1);
        await expect(proofs[0]).resolves.toBe(true);

        // Worker error event must also await worker termination before settling the caller.
        const errorProofs: Array<Promise<boolean>> = [];
        const errorPending = runDjvuEngine(
            {type: 'hasText', djvuPath: '/tmp/crashing.djvu'},
            {onTerminationProof: (proof) => errorProofs.push(proof)},
        );
        await vi.waitFor(() => expect(workerControls.spawned).toHaveLength(2));
        const errorWorker = workerControls.spawned[1]!;
        let errorSettled = false;
        void errorPending.then(
            () => {
                errorSettled = true;
            },
            () => {
                errorSettled = true;
            },
        );
        errorWorker.emitError(new Error('wasm trap'));
        await Promise.resolve();
        await Promise.resolve();
        expect(errorSettled).toBe(false);
        errorWorker.terminateDeferred.resolve(1);
        await expect(errorPending).rejects.toThrow('DjVu engine worker failed: wasm trap');
        expect(errorProofs).toHaveLength(1);
        await expect(errorProofs[0]).resolves.toBe(true);

        // A throwing termination-proof observer must never prevent the request from settling.
        const throwingObserverController = new AbortController();
        const throwingObserverPending = runDjvuEngine(
            {type: 'hasText', djvuPath: '/tmp/throwing-observer.djvu'},
            {
                signal: throwingObserverController.signal,
                onTerminationProof: () => {
                    throw new Error('observer boom');
                },
            },
        );
        await vi.waitFor(() => expect(workerControls.spawned).toHaveLength(3));
        const observerWorker = workerControls.spawned[2]!;
        throwingObserverController.abort(new DOMException('Observer canceled', 'AbortError'));
        observerWorker.terminateDeferred.resolve(1);
        await expect(throwingObserverPending).rejects.toThrow('Observer canceled');

        // Timeout must also await worker termination before settling the caller.
        try {
            const timeoutPending = runDjvuEngine({type: 'hasText', djvuPath: '/tmp/slow.djvu'}, {timeoutMs: 20});
            await vi.waitFor(() => expect(workerControls.spawned).toHaveLength(4), {interval: 1});
            const fourth = workerControls.spawned[3]!;
            let timeoutSettled = false;
            void timeoutPending.then(
                () => {
                    timeoutSettled = true;
                },
                () => {
                    timeoutSettled = true;
                },
            );
            await new Promise((resolveDelay) => setTimeout(resolveDelay, 30));
            expect(timeoutSettled).toBe(false);
            fourth.terminateDeferred.resolve(1);
            await expect(timeoutPending).rejects.toThrow('DjVuLibre engine timed out');
        } finally {
            vi.useRealTimers();
        }
    });

    it('holds pool worker capacity independently of broker admission until a failed-terminate worker emits exit', async () => {
        workerControls.autoExitOnTerminate = false;
        const jobBrokerModule = await import('@electron/resources/jobBroker');
        vi.spyOn(jobBrokerModule, 'getConfiguredMainJobBroker').mockReturnValue(null);

        const {runDjvuEngine} = await import('@electron/features/djvu/main/djvuEnginePool');
        const controller = new AbortController();
        const failedRequest = runDjvuEngine({type: 'hasText', djvuPath: '/tmp/pool-only-1.djvu'}, {signal: controller.signal});

        await vi.waitFor(() => expect(workerControls.spawned).toHaveLength(1));
        const stuckWorker = workerControls.spawned[0]!;
        controller.abort(new DOMException('Canceled', 'AbortError'));
        stuckWorker.terminateDeferred.reject(new Error('terminate rejected'));

        const error = await failedRequest.catch((err: unknown) => err);
        expect(getUnprovenNativeTerminationDetail(error)).toBeDefined();

        // Without any broker, the second request enters pool admission directly and must NOT spawn
        // another worker while the zombie worker still holds the single low-tier pool slot.
        const queuedRequest = runDjvuEngine({type: 'hasText', djvuPath: '/tmp/pool-only-2.djvu'});
        await Promise.resolve();
        await Promise.resolve();
        expect(workerControls.spawned).toHaveLength(1);

        stuckWorker.emitExit(1);
        await vi.waitFor(() => expect(workerControls.spawned).toHaveLength(2));
        const nextWorker = workerControls.spawned[1]!;
        const posted = nextWorker.posted[0] as {id: number};
        nextWorker.replyOk(posted.id, true);
        await expect(queuedRequest).resolves.toBe(true);
    });

    it('surfaces unproven termination instead of swallowing worker.terminate() rejections, holds pool and broker capacity until late exit, and releases both on exit', async () => {
        workerControls.autoExitOnTerminate = false;
        const jobBrokerModule = await import('@electron/resources/jobBroker');
        const {JobBroker} = jobBrokerModule;
        const testBroker = new JobBroker({
            cpuTokens: 1,
            estimatedResidentBytes: 512 * 1024 * 1024,
            nativeProcesses: 1,
            ioWeight: 1,
        });
        vi.spyOn(jobBrokerModule, 'getConfiguredMainJobBroker').mockReturnValue(testBroker);

        const {runDjvuEngine} = await import('@electron/features/djvu/main/djvuEnginePool');

        // Repeat twice to prove late exits after rejected terminate() never strand broker leases on a low-tier broker.
        for (let round = 0; round < 2; round += 1) {
            const controller = new AbortController();
            const proofs: Array<Promise<boolean>> = [];

            const failedRequest = runDjvuEngine(
                {type: 'hasText', djvuPath: `/tmp/stuck-${round}.djvu`},
                {signal: controller.signal, onTerminationProof: (proof) => proofs.push(proof)},
            );

            await vi.waitFor(() => expect(workerControls.spawned).toHaveLength(round + 1));
            const stuckWorker = workerControls.spawned[round]!;
            controller.abort(new DOMException('Canceled', 'AbortError'));
            stuckWorker.terminateDeferred.reject(new Error('terminate failed'));

            const error = await failedRequest.catch((err: unknown) => err);
            expect(error).toBeInstanceOf(Error);
            expect(getUnprovenNativeTerminationDetail(error)).toBeDefined();
            expect(proofs).toHaveLength(1);
            // Both the broker lease and the worker slot MUST remain occupied while the zombie worker is alive.
            expect(testBroker.getSnapshot().active).toBe(1);

            const queuedRequest = runDjvuEngine({type: 'hasText', djvuPath: `/tmp/next-${round}.djvu`});
            await Promise.resolve();
            await Promise.resolve();
            expect(workerControls.spawned).toHaveLength(round + 1);

            // Once the zombie worker finally exits, BOTH the broker lease and the pool slot release cleanly.
            stuckWorker.emitExit(1);
            await expect(proofs[0]).resolves.toBe(true);
            await vi.waitFor(() => expect(workerControls.spawned).toHaveLength(round + 2));
            const nextWorker = workerControls.spawned[round + 1]!;
            const posted = nextWorker.posted[0] as {id: number};
            nextWorker.replyOk(posted.id, true);
            await expect(queuedRequest).resolves.toBe(true);
            expect(testBroker.getSnapshot().active).toBe(0);

            nextWorker.emitExit(0);
            workerControls.spawned.pop();
        }
    });

    it('G-0b: acquires a leaf broker lease before taking a worker slot when unleased, and reuses caller brokerRun without nesting', async () => {
        const jobBrokerModule = await import('@electron/resources/jobBroker');
        const {JobBroker} = jobBrokerModule;
        const testBroker = new JobBroker({
            cpuTokens: 1,
            estimatedResidentBytes: 512 * 1024 * 1024,
            nativeProcesses: 1,
            ioWeight: 1,
        });
        const acquireSpy = vi.spyOn(testBroker, 'acquire');
        vi.spyOn(jobBrokerModule, 'getConfiguredMainJobBroker').mockReturnValue(testBroker);

        const {runDjvuEngine} = await import('@electron/features/djvu/main/djvuEnginePool');

        // Hold both a running non-leaf lease and a running leaf lease so another leaf MUST queue in the broker.
        const blockerNonLeaf = await testBroker.acquire({
            ownerId: 'blocker-1',
            kind: 'bulk-job',
            priority: 'user',
            admissionClass: 'bulk',
            resources: {cpuTokens: 1, estimatedResidentBytes: 128 * 1024 * 1024, nativeProcesses: 1, ioWeight: 1},
        });
        const blockerLeaf = await testBroker.acquire({
            ownerId: 'blocker-2',
            kind: 'other-leaf',
            priority: 'user',
            admissionClass: 'leaf',
            resources: {cpuTokens: 1, estimatedResidentBytes: 128 * 1024 * 1024, nativeProcesses: 1, ioWeight: 1},
        });

        // Unleased call must queue in the broker as a leaf BEFORE spawning any worker.
        const queuedAbort = new AbortController();
        const queuedCall = runDjvuEngine({type: 'hasText', djvuPath: '/tmp/queued.djvu'}, {signal: queuedAbort.signal});
        await Promise.resolve();
        await Promise.resolve();
        expect(workerControls.spawned).toHaveLength(0);
        expect(acquireSpy).toHaveBeenLastCalledWith(expect.objectContaining({admissionClass: 'leaf'}));

        // Aborting while queued in the broker never spawns a worker.
        queuedAbort.abort(new DOMException('Queued abort', 'AbortError'));
        await expect(queuedCall).rejects.toThrow('Queued abort');
        expect(workerControls.spawned).toHaveLength(0);

        blockerLeaf.release();
        blockerNonLeaf.release();

        // Leased call with active brokerRun must NOT acquire a nested broker lease and must forward termination proofs.
        const callsBeforeLeased = acquireSpy.mock.calls.length;
        const leasedProofs: Array<Promise<boolean>> = [];
        await testBroker.run(
            {
                ownerId: 'djvu-preview:1',
                kind: 'djvu-preview',
                priority: 'visible',
                admissionClass: 'bulk',
                resources: {cpuTokens: 1, estimatedResidentBytes: 128 * 1024 * 1024, nativeProcesses: 1, ioWeight: 1},
            },
            async (brokerRun: IJobBrokerRunContext) => {
                const abortController = new AbortController();
                const req = (
                    runDjvuEngine as (
                        payload: {type: 'hasText'; djvuPath: string},
                        options?: {signal?: AbortSignal; brokerRun?: IJobBrokerRunContext},
                    ) => Promise<boolean>
                )(
                    {type: 'hasText', djvuPath: '/tmp/leased.djvu'},
                    {
                        signal: abortController.signal,
                        brokerRun: {
                            ...brokerRun,
                            onTerminationProof: (proof) => {
                                leasedProofs.push(proof);
                                brokerRun.onTerminationProof(proof);
                            },
                        },
                    },
                );
                await vi.waitFor(() => expect(workerControls.spawned).toHaveLength(1));
                // Only the outer testBroker.run acquired a lease (1 call), no nested acquire from runDjvuEngine.
                expect(acquireSpy.mock.calls.length).toBe(callsBeforeLeased + 1);
                abortController.abort(new DOMException('Leased cancel', 'AbortError'));
                workerControls.spawned[0]!.terminateDeferred.resolve(1);
                await expect(req).rejects.toThrow('Leased cancel');
            },
        );
        expect(leasedProofs).toHaveLength(1);
        await expect(leasedProofs[0]).resolves.toBe(true);
    });

    it('preserves a warm worker when an aborted decode settles cooperatively within the grace window', async () => {
        const jobBrokerModule = await import('@electron/resources/jobBroker');
        vi.spyOn(jobBrokerModule, 'getConfiguredMainJobBroker').mockReturnValue(null);

        const {runDjvuEngine} = await import('@electron/features/djvu/main/djvuEnginePool');
        const controller = new AbortController();
        const proofs: Array<Promise<boolean>> = [];

        const firstRequest = runDjvuEngine(
            {type: 'hasText', djvuPath: '/tmp/scroll-page-1.djvu'},
            {signal: controller.signal, onTerminationProof: (proof) => proofs.push(proof)},
        );
        await vi.waitFor(() => expect(workerControls.spawned).toHaveLength(1));
        const warmWorker = workerControls.spawned[0]!;
        const firstPosted = warmWorker.posted[0] as {id: number};

        // Queued request aborts immediately without disturbing the active worker.
        const queuedAbort = new AbortController();
        const queuedRequest = runDjvuEngine({type: 'hasText', djvuPath: '/tmp/scroll-queued.djvu'}, {signal: queuedAbort.signal});
        queuedAbort.abort(new DOMException('Queued scroll cancel', 'AbortError'));
        await expect(queuedRequest).rejects.toThrow('Queued scroll cancel');
        expect(warmWorker.terminateCalled).toBe(false);

        // Aborting the in-flight request waits cooperatively without terminating the warm worker.
        let firstSettled = false;
        void firstRequest.then(
            () => {
                firstSettled = true;
            },
            () => {
                firstSettled = true;
            },
        );
        controller.abort(new DOMException('Scroll abort', 'AbortError'));
        await Promise.resolve();
        await Promise.resolve();
        expect(firstSettled).toBe(false);
        expect(warmWorker.terminateCalled).toBe(false);

        // Worker finishes its current decode step within the grace window: caller rejects with
        // AbortError, no termination proof is emitted, and the same warm worker handles the next page.
        warmWorker.replyOk(firstPosted.id, true);
        await expect(firstRequest).rejects.toThrow('Scroll abort');
        expect(warmWorker.terminateCalled).toBe(false);
        expect(proofs).toHaveLength(0);

        const secondRequest = runDjvuEngine({type: 'hasText', djvuPath: '/tmp/scroll-page-2.djvu'});
        await vi.waitFor(() => expect(warmWorker.posted).toHaveLength(2));
        expect(workerControls.spawned).toHaveLength(1);
        const secondPosted = warmWorker.posted[1] as {id: number};
        warmWorker.replyOk(secondPosted.id, false);
        await expect(secondRequest).resolves.toBe(false);
    });

    it('escalates cooperative abort to hard termination after the grace window expires', async () => {
        vi.useFakeTimers({toFake: ['setTimeout', 'clearTimeout']});
        try {
            const jobBrokerModule = await import('@electron/resources/jobBroker');
            vi.spyOn(jobBrokerModule, 'getConfiguredMainJobBroker').mockReturnValue(null);

            const {DJVU_ENGINE_ABORT_GRACE_MS, runDjvuEngine} = await import('@electron/features/djvu/main/djvuEnginePool');
            const controller = new AbortController();
            const proofs: Array<Promise<boolean>> = [];

            const stuckRequest = runDjvuEngine(
                {type: 'hasText', djvuPath: '/tmp/stuck-decode.djvu'},
                {signal: controller.signal, onTerminationProof: (proof) => proofs.push(proof)},
            );
            await vi.waitFor(() => expect(workerControls.spawned).toHaveLength(1));
            const stuckWorker = workerControls.spawned[0]!;

            controller.abort(new DOMException('Hard abort', 'AbortError'));
            await vi.advanceTimersByTimeAsync(DJVU_ENGINE_ABORT_GRACE_MS - 1);
            expect(stuckWorker.terminateCalled).toBe(false);

            await vi.advanceTimersByTimeAsync(1);
            expect(stuckWorker.terminateCalled).toBe(true);
            expect(proofs).toHaveLength(1);

            stuckWorker.terminateDeferred.resolve(1);
            await expect(stuckRequest).rejects.toThrow('Hard abort');
            await expect(proofs[0]).resolves.toBe(true);
        } finally {
            vi.useRealTimers();
        }
    });

    it('scales DjVu engine pool size safely across host resource tiers while keeping low/2-core/8-GiB at 1', async () => {
        const {resolveDjvuEnginePoolSize} = await import('@electron/features/djvu/main/djvuEnginePool');
        const GIB = 1024 ** 3;

        expect(resolveDjvuEnginePoolSize({tier: 'low', logicalCpus: 2, totalRamBytes: 4 * GIB})).toBe(1);
        expect(resolveDjvuEnginePoolSize({tier: 'low', logicalCpus: 4, totalRamBytes: 8 * GIB})).toBe(1);
        expect(resolveDjvuEnginePoolSize({tier: 'high', logicalCpus: 2, totalRamBytes: 16 * GIB})).toBe(1);
        expect(resolveDjvuEnginePoolSize({tier: 'high', logicalCpus: 8, totalRamBytes: 8 * GIB})).toBe(1);
        expect(resolveDjvuEnginePoolSize({tier: 'medium', logicalCpus: 6, totalRamBytes: 16 * GIB})).toBe(2);
        expect(resolveDjvuEnginePoolSize({tier: 'high', logicalCpus: 8, totalRamBytes: 16 * GIB})).toBe(3);
        expect(resolveDjvuEnginePoolSize({tier: 'high', logicalCpus: 12, totalRamBytes: 32 * GIB})).toBe(4);
    });

    it('retires a worker whose retained sample exceeds 256 MiB despite a small legacy heapBytes, awaits its exit event, and spawns a fresh worker next', async () => {
        workerControls.autoExitOnTerminate = false;
        const jobBrokerModule = await import('@electron/resources/jobBroker');
        vi.spyOn(jobBrokerModule, 'getConfiguredMainJobBroker').mockReturnValue(null);

        const {runDjvuEngine} = await import('@electron/features/djvu/main/djvuEnginePool');
        const firstRequest = runDjvuEngine({
            type: 'renderPageToFile',
            djvuPath: '/tmp/huge.djvu',
            pageNumber: 1,
            outputPath: '/tmp/huge.ppm',
            options: {format: 'ppm'},
        });
        await vi.waitFor(() => expect(workerControls.spawned).toHaveLength(1));
        const firstWorker = workerControls.spawned[0]!;
        const firstPosted = firstWorker.posted[0] as {id: number};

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
        firstWorker.replyOk(firstPosted.id, {width: 10_000, height: 8_001, present: true}, 1024, {
            scope: 'djvu',
            generation: 1,
            peakLinearBytes: 478 * 1024 * 1024,
            retainedLinearBytes: 478 * 1024 * 1024,
        });
        await Promise.resolve();
        await Promise.resolve();
        expect(firstWorker.terminateCalled).toBe(true);
        // Even if terminate() resolves before the exit event fires, the caller waits for exit.
        firstWorker.terminateDeferred.resolve(0);
        await Promise.resolve();
        await Promise.resolve();
        expect(firstSettled).toBe(false);

        firstWorker.emitExit(0);
        await expect(firstRequest).resolves.toEqual({width: 10_000, height: 8_001, present: true});

        // Next request must receive a newly spawned worker.
        const secondRequest = runDjvuEngine({type: 'hasText', djvuPath: '/tmp/next.djvu'});
        await vi.waitFor(() => expect(workerControls.spawned).toHaveLength(2));
        const secondWorker = workerControls.spawned[1]!;
        const secondPosted = secondWorker.posted[0] as {id: number};
        secondWorker.replyOk(secondPosted.id, false, 300 * 1024 * 1024, {
            scope: 'djvu',
            generation: 1,
            peakLinearBytes: 300 * 1024 * 1024,
            retainedLinearBytes: 16 * 1024 * 1024,
        });
        await expect(secondRequest).resolves.toBe(false);
        expect(secondWorker.terminateCalled).toBe(false);
    });

    it('sizes K7 render leaf charges from cached page info and serializes pages above 512 MiB on a multi-worker pool', async () => {
        const GIB = 1024 ** 3;
        workerControls.hostProfile = {
            logicalCpus: 8,
            totalRamBytes: 16 * GIB,
            safeMode: false,
            detectedTier: 'high',
            performanceMode: 'auto',
            tier: 'high',
        };
        const {estimateDjvuRenderResidentBytes} = await import('@contracts/djvuEngine');
        const jobBrokerModule = await import('@electron/resources/jobBroker');
        const {JobBroker} = jobBrokerModule;
        const testBroker = new JobBroker({
            cpuTokens: 4,
            estimatedResidentBytes: 4 * GIB,
            nativeProcesses: 4,
            ioWeight: 8,
        });
        const acquireSpy = vi.spyOn(testBroker, 'acquire');
        vi.spyOn(jobBrokerModule, 'getConfiguredMainJobBroker').mockReturnValue(testBroker);

        const {runDjvuEngine} = await import('@electron/features/djvu/main/djvuEnginePool');

        // Populate cached page info for two 10,000x8,001 pages (80.01 MP -> ~592 MiB > 512 MiB).
        const sizesReq = runDjvuEngine({type: 'getPageSizes', djvuPath: '/tmp/huge-book.djvu'});
        await vi.waitFor(() => expect(workerControls.spawned).toHaveLength(1));
        const worker1 = workerControls.spawned[0]!;
        const sizesPosted = worker1.posted[0] as {id: number};
        worker1.replyOk(sizesPosted.id, [
            {width: 10_000, height: 8_001, dpi: 300},
            {width: 10_000, height: 8_001, dpi: 300},
        ]);
        await expect(sizesReq).resolves.toHaveLength(2);

        const expectedHugeCharge = estimateDjvuRenderResidentBytes(10_000 * 8_001);
        expect(expectedHugeCharge).toBeGreaterThan(512 * 1024 * 1024);

        // Start two concurrent >512 MiB renders on a 3-worker pool: only the first must enter a worker.
        const render1 = runDjvuEngine({
            type: 'renderPageToFile',
            djvuPath: '/tmp/huge-book.djvu',
            pageNumber: 1,
            outputPath: '/tmp/p1.ppm',
            options: {format: 'ppm'},
        });
        const render2 = runDjvuEngine({
            type: 'renderPageToFile',
            djvuPath: '/tmp/huge-book.djvu',
            pageNumber: 2,
            outputPath: '/tmp/p2.ppm',
            options: {format: 'ppm'},
        });

        await vi.waitFor(() => expect(worker1.posted).toHaveLength(2));
        await Promise.resolve();
        await Promise.resolve();
        // Second >512 MiB render must NOT spawn a second worker concurrently.
        expect(workerControls.spawned).toHaveLength(1);
        expect(acquireSpy).toHaveBeenCalledWith(
            expect.objectContaining({
                admissionClass: 'leaf',
                resources: expect.objectContaining({
                    estimatedResidentBytes: expectedHugeCharge,
                    nativeProcesses: 0,
                }),
            }),
        );

        // Finish render1 above 256 MiB high water so worker1 retires and exits before render2 starts.
        const render1Posted = worker1.posted[1] as {id: number};
        worker1.replyOk(render1Posted.id, {width: 10_000, height: 8_001, present: true}, 478 * 1024 * 1024);
        worker1.terminateDeferred.resolve(0);
        await expect(render1).resolves.toEqual({width: 10_000, height: 8_001, present: true});

        // Now render2 acquires a fresh worker and completes.
        await vi.waitFor(() => expect(workerControls.spawned).toHaveLength(2));
        const worker2 = workerControls.spawned[1]!;
        const render2Posted = worker2.posted[0] as {id: number};
        worker2.replyOk(render2Posted.id, {width: 10_000, height: 8_001, present: true}, 478 * 1024 * 1024);
        worker2.terminateDeferred.resolve(0);
        await expect(render2).resolves.toEqual({width: 10_000, height: 8_001, present: true});
        expect(testBroker.getSnapshot().active).toBe(0);
    });
});

describe('djvuEnginePool real-worker high-water retirement failure (S2)', () => {
    let harnessDir = '';
    let workerBundlePath = '';
    const hugeDjvuPath = resolve('tests/fixtures/djvu/sources/huge-page.djvu');

    beforeAll(async () => {
        harnessDir = await mkdtemp(join(tmpdir(), 'djvu-pool-s2-real-worker-'));
        workerBundlePath = join(harnessDir, 'djvu-engine-worker.mjs');
        await esbuild.build({
            entryPoints: [resolve('electron/features/djvu/main/djvuEngineWorker.ts')],
            bundle: true,
            platform: 'node',
            format: 'esm',
            tsconfig: resolve('tsconfig.base.json'),
            define: {__EVB_DESKTOP_WASM_SHA256__: JSON.stringify(readDesktopWasmPins(process.cwd()))},
            outfile: workerBundlePath,
        });
    });

    afterAll(async () => {
        if (harnessDir) {
            await rm(harnessDir, {recursive: true, force: true});
        }
    });

    it('reports retained DjVu memory from the real Desktop worker on success and failure', async () => {
        const {Worker} = await vi.importActual<typeof import('node:worker_threads')>('node:worker_threads');
        const worker = new Worker(workerBundlePath, {workerData: {engineDir: resolve('public/wasm')}});
        try {
            const request = async (id: number, djvuPath: string) => {
                const reply = once(worker, 'message');
                worker.postMessage({id, type: 'hasText', djvuPath});
                const [message] = await reply;
                return message;
            };
            const success = await request(1, resolve('tests/fixtures/djvu/sources/photo-art.djvu'));
            expect(success).toMatchObject({id: 1, ok: true, memory: {scope: 'djvu', generation: 1}});
            const retained = success.memory.retainedLinearBytes;
            expect(retained).toBeGreaterThan(0);
            expect(retained % 65_536).toBe(0);
            expect(success.memory.peakLinearBytes).toBeGreaterThanOrEqual(retained);
            const failure = await request(2, join(harnessDir, 'missing.djvu'));
            expect(failure).toMatchObject({
                id: 2,
                ok: false,
                memory: {scope: 'djvu', generation: 1, retainedLinearBytes: retained, peakLinearBytes: retained},
            });
        } finally {
            await worker.terminate();
        }
    });

    it('rejects a successful >256 MiB render reply with an unproven marker when high-water terminate() fails, holding lease and >512 MiB slot until real exit', async () => {
        const GIB = 1024 ** 3;
        workerControls.hostProfile = {
            logicalCpus: 8,
            totalRamBytes: 16 * GIB,
            safeMode: false,
            detectedTier: 'high',
            performanceMode: 'auto',
            tier: 'high',
        };
        vi.resetModules();
        const actualWorkerThreads = await vi.importActual<typeof import('node:worker_threads')>('node:worker_threads');
        const RealWorker = actualWorkerThreads.Worker;
        let spawnedRealWorkers = 0;
        class TrackedRealWorker extends RealWorker {
            public constructor(filename: string | URL, options?: ConstructorParameters<typeof RealWorker>[1]) {
                super(filename, options);
                spawnedRealWorkers += 1;
            }
        }
        vi.doMock('node:worker_threads', () => ({
            ...actualWorkerThreads,
            Worker: TrackedRealWorker,
        }));
        vi.doMock('@electron/utils/workerTask', async (importOriginal) => {
            const actual = await importOriginal<typeof import('@electron/utils/workerTask')>();
            return {
                ...actual,
                resolveUnpackedWorkerPath: () => workerBundlePath,
            };
        });

        const jobBrokerModule = await import('@electron/resources/jobBroker');
        const {JobBroker} = jobBrokerModule;
        const testBroker = new JobBroker({
            cpuTokens: 4,
            estimatedResidentBytes: 4 * GIB,
            nativeProcesses: 4,
            ioWeight: 8,
        });
        const brokerSpy = vi.spyOn(jobBrokerModule, 'getConfiguredMainJobBroker').mockReturnValue(testBroker);
        const realPool = await import('@electron/features/djvu/main/djvuEnginePool');

        const originalTerminate = RealWorker.prototype.terminate;
        let capturedWorker: InstanceType<typeof RealWorker> | null = null;
        let failTerminateOnce = true;
        const terminateSpy = vi.spyOn(RealWorker.prototype, 'terminate').mockImplementation(function (
            this: InstanceType<typeof RealWorker>,
        ) {
            if (failTerminateOnce) {
                failTerminateOnce = false;
                capturedWorker = this;
                return Promise.reject(new Error('injected high-water Worker.terminate() failure'));
            }
            return originalTerminate.call(this);
        });

        try {
            // Render full 10,000x8,001 page: >512 MiB K7 charge (serialized) and >256 MiB linear heap reply (high-water retirement).
            const firstOutput = join(harnessDir, 's2-page-1.ppm');
            const proofs: Array<Promise<boolean>> = [];
            const firstError = await realPool
                .runDjvuEngine(
                    {
                        type: 'renderPageToFile',
                        djvuPath: hugeDjvuPath,
                        pageNumber: 1,
                        outputPath: firstOutput,
                        options: {format: 'ppm'},
                    },
                    {
                        sourcePageSize: {width: 10_000, height: 8_001},
                        onTerminationProof: (proof) => proofs.push(proof),
                    },
                )
                .then(
                    () => {
                        throw new Error('Expected high-water retirement failure to reject');
                    },
                    (error: unknown) => error,
                );

            expect(getUnprovenNativeTerminationDetail(firstError)).toBeDefined();
            expect(capturedWorker).not.toBeNull();
            expect(proofs).toHaveLength(1);
            expect(spawnedRealWorkers).toBe(1);
            // Broker lease stays occupied while the retired worker is still alive.
            expect(testBroker.getSnapshot().active).toBe(1);

            // A second >512 MiB render must wait behind the retained large-render serialization slot
            // even though the 3-worker pool and 4-GiB broker both have spare capacity.
            const secondOutput = join(harnessDir, 's2-page-2.ppm');
            let secondSettled = false;
            const secondRender = realPool
                .runDjvuEngine(
                    {
                        type: 'renderPageToFile',
                        djvuPath: hugeDjvuPath,
                        pageNumber: 1,
                        outputPath: secondOutput,
                        options: {format: 'ppm'},
                    },
                    {sourcePageSize: {width: 10_000, height: 8_001}},
                )
                .finally(() => {
                    secondSettled = true;
                });

            await new Promise((resolveTimer) => setTimeout(resolveTimer, 50));
            expect(secondSettled).toBe(false);
            expect(spawnedRealWorkers).toBe(1);

            // Once the first worker actually exits, both its lease and the large-render slot release
            // and the queued >512 MiB render completes on a fresh worker.
            await originalTerminate.call(capturedWorker!);
            await expect(proofs[0]).resolves.toBe(true);
            const secondResult = await secondRender;
            expect(secondResult).toEqual({width: 10_000, height: 8_001, present: true});
            expect(spawnedRealWorkers).toBe(2);
            await vi.waitFor(() => expect(testBroker.getSnapshot().active).toBe(0));
        } finally {
            realPool.shutdownDjvuEnginePool();
            terminateSpy.mockRestore();
            brokerSpy.mockRestore();
            vi.doUnmock('node:worker_threads');
            vi.doUnmock('@electron/utils/workerTask');
        }
    });
});
