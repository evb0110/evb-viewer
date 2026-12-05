import {EventEmitter} from 'node:events';
import {afterEach, beforeEach, describe, expect, it, vi} from 'vitest';

interface IFakeWorkerControl {
    worker: FakeWorker;
    posted: unknown[];
    exited: boolean;
    terminateCalled: boolean;
    terminateDeferred: PromiseWithResolvers<number>;
    startup: {engineDir: string; wasmModule?: WebAssembly.Module};
    emitExit: (code?: number) => void;
    emitError: (error: Error) => void;
    replyOk: (id: number, result: unknown, heapBytes?: number) => void;
}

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
            replyOk: (id: number, result: unknown, heapBytes = 1024) => {
                this.emit('message', {id, ok: true, heapBytes, result});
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
    });

    it('shares cold startup, rechecks cancellation and falls back after a clone failure', async () => {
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
        read.resolve(Buffer.from([0, 97, 115, 109, 1, 0, 0, 0]));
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
});
