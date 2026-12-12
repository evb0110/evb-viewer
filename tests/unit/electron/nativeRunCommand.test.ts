import { EventEmitter } from 'node:events';
import { existsSync } from 'node:fs';
import { mkdtemp, rm } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import { afterEach, beforeEach, describe, expect, it, onTestFinished, vi } from 'vitest';
import { join } from 'node:path';
import type { IHostResourceProfileSnapshot } from '@contracts/hostResourceProfile';

const mocks = vi.hoisted(() => ({
    spawn: vi.fn(),
    jobProof: vi.fn<() => Promise<boolean> | undefined>(() => undefined),
    terminateDetachedChildProcess: vi.fn(async (_proc: unknown, _graceMs: number): Promise<boolean> => false),
    createManagedScratchTempDir: vi.fn(async (prefix: string, rootPath?: string) => join(rootPath ?? '/tmp', `${prefix}test`)),
    removeManagedScratchTempDir: vi.fn(async (_path: string, _prefix: string, _root: string) => true),
    unregisterManagedProcess: vi.fn(async () => undefined),
    registerManagedProcess: vi.fn(async () => ({
        entryPath: '/tmp/sidecar-test.json',
        unregister: mocks.unregisterManagedProcess,
    })),
    isProcessTreeAlive: vi.fn((_pid: number) => false),
    telemetryDebug: vi.fn(),
    telemetryWarn: vi.fn(),
}));

class MockNativeProcess extends EventEmitter {
    readonly pid: number;

    constructor(pid = 42_424) {
        super();
        this.pid = pid;
    }

    readonly stdout = Object.assign(new EventEmitter(), {
        destroy: vi.fn(),
        unpipe: vi.fn(),
    });

    readonly stderr = Object.assign(new EventEmitter(), {
        destroy: vi.fn(),
        unpipe: vi.fn(),
    });

    readonly kill = vi.fn();
}

vi.mock('child_process', () => ({ spawn: mocks.spawn }));
vi.mock('@electron/utils/nativeChildProcess', () => ({
    spawnNativeChildProcess: mocks.spawn,
    getNativeChildProcessTerminationProof: mocks.jobProof,
    getNativeChildProcessPid: (proc: { pid?: number }) => Promise.resolve(proc.pid ?? null),
    terminateDetachedChildProcess: mocks.terminateDetachedChildProcess,
}));
vi.mock('@electron/utils/managedScratchTemp', () => ({
    createManagedScratchTempDir: mocks.createManagedScratchTempDir,
    removeManagedScratchTempDir: mocks.removeManagedScratchTempDir,
}));
vi.mock('@electron/native-tools/managedProcessRegistry', () => ({ registerManagedProcess: mocks.registerManagedProcess }));
vi.mock('@electron/utils/processTree', () => ({ isProcessTreeAlive: mocks.isProcessTreeAlive }));
vi.mock('@electron/utils/createLogger', () => ({
    createLogger: () => ({
        debug: mocks.telemetryDebug,
        info: vi.fn(),
        warn: mocks.telemetryWarn,
        error: vi.fn(),
    }),
}));

const GIB = 1024 ** 3;

function createHostProfile(logicalCpus: number, totalRamBytes: number): IHostResourceProfileSnapshot {
    return {
        logicalCpus,
        totalRamBytes,
        safeMode: false,
        detectedTier: 'high',
        performanceMode: 'auto',
        tier: 'high',
    };
}

describe('runNativeCommand', () => {
    beforeEach(() => {
        vi.resetModules();
        vi.clearAllMocks();
        vi.useRealTimers();
        vi.unstubAllEnvs();
        mocks.jobProof.mockReturnValue(undefined);
        mocks.createManagedScratchTempDir.mockImplementation(async (prefix, rootPath) => join(rootPath ?? '/tmp', `${prefix}test`));
        mocks.removeManagedScratchTempDir.mockResolvedValue(true);
        mocks.unregisterManagedProcess.mockResolvedValue(undefined);
        mocks.registerManagedProcess.mockResolvedValue({
            entryPath: '/tmp/sidecar-test.json',
            unregister: mocks.unregisterManagedProcess,
        });
        mocks.isProcessTreeAlive.mockReturnValue(false);
    });

    // Several cases below install fake timers and the last one to run would
    // otherwise leave them installed past this file. Restoring here bounds that
    // to the test that asked for them.
    afterEach(() => {
        vi.useRealTimers();
    });

    it('routes managed native temp files to per-invocation scratch and removes it after success', async () => {
        vi.stubEnv('EVB_APP_TEMP_NAMESPACE', 'profile-one');
        const proc = new MockNativeProcess();
        mocks.spawn.mockReturnValue(proc);
        const { runNativeCommand } = await import('@electron/native-tools/runNativeCommand');

        const resultPromise = runNativeCommand('/bin/tool', [], { env: { EXTRA: 'preserved' } });
        await vi.waitFor(() => expect(mocks.spawn).toHaveBeenCalledOnce());
        const scratchPath = await mocks.createManagedScratchTempDir.mock.results[0]!.value;
        const spawnOptions = mocks.spawn.mock.calls[0]?.[2] as { env: NodeJS.ProcessEnv };
        expect(spawnOptions.env).toMatchObject({
            EXTRA: 'preserved',
            TMPDIR: scratchPath,
            TMP: scratchPath,
            TEMP: scratchPath,
        });

        proc.emit('close', 0, null);
        await expect(resultPromise).resolves.toMatchObject({ exitCode: 0 });
        expect(mocks.registerManagedProcess).toHaveBeenCalledWith(
            expect.any(String),
            expect.objectContaining({
                pid: proc.pid,
                scratchPath,
            }),
        );
        expect(mocks.removeManagedScratchTempDir).toHaveBeenCalledWith(scratchPath, 'native-command-', expect.any(String));
        expect(mocks.unregisterManagedProcess).toHaveBeenCalledOnce();
    });

    it('keeps concurrent native invocations in separate scratch directories', async () => {
        vi.stubEnv('EVB_APP_TEMP_NAMESPACE', 'profile-one');
        const scratchRoot = await mkdtemp(join(tmpdir(), 'native-run-command-test-'));
        const secondSpawned = Promise.withResolvers<number>();
        // Filesystem work may finish out of call order. Hold the first
        // allocation until the second invocation has actually spawned.
        mocks.createManagedScratchTempDir
            .mockImplementationOnce(async (prefix) => {
                const path = await mkdtemp(join(scratchRoot, prefix));
                await secondSpawned.promise;
                return path;
            })
            .mockImplementation(async (prefix) => mkdtemp(join(scratchRoot, prefix)));
        mocks.removeManagedScratchTempDir.mockImplementation(async (path) => {
            await rm(path, {
                force: true,
                recursive: true,
            });
            return true;
        });
        const processes = [new MockNativeProcess(), new MockNativeProcess(42_425)];
        mocks.spawn.mockReturnValueOnce(processes[0]).mockReturnValueOnce(processes[1]);
        const { runNativeCommand } = await import('@electron/native-tools/runNativeCommand');

        const firstSpawned = Promise.withResolvers<number>();
        const firstResult = runNativeCommand('/bin/tool', [], { onSpawn: firstSpawned.resolve });
        const secondResult = runNativeCommand('/bin/tool', [], { onSpawn: secondSpawned.resolve });
        const [firstPid, secondPid] = await Promise.all([firstSpawned.promise, secondSpawned.promise]);
        const firstProcess = processes.find((proc) => proc.pid === firstPid)!;
        const secondProcess = processes.find((proc) => proc.pid === secondPid)!;
        const firstScratch = await mocks.createManagedScratchTempDir.mock.results[0]!.value;
        const secondScratch = await mocks.createManagedScratchTempDir.mock.results[1]!.value;

        expect(firstScratch).not.toBe(secondScratch);
        expect(existsSync(firstScratch)).toBe(true);
        expect(existsSync(secondScratch)).toBe(true);

        firstProcess.emit('close', 0, null);
        await expect(firstResult).resolves.toMatchObject({ exitCode: 0 });
        expect(existsSync(firstScratch)).toBe(false);
        expect(existsSync(secondScratch)).toBe(true);

        secondProcess.emit('close', 0, null);
        await expect(secondResult).resolves.toMatchObject({ exitCode: 0 });
        expect(existsSync(secondScratch)).toBe(false);
        await rm(scratchRoot, {
            force: true,
            recursive: true,
        });
    });

    it('cleans an ordinary native error only when its process tree is proven stopped', async () => {
        const { getUnprovenNativeTerminationDetail } = await import('@electron/utils/nativeTerminationProof');
        vi.stubEnv('EVB_APP_TEMP_NAMESPACE', 'profile-one');
        const proc = new MockNativeProcess();
        mocks.spawn.mockReturnValue(proc);
        const { runNativeCommand } = await import('@electron/native-tools/runNativeCommand');

        const resultPromise = runNativeCommand('/bin/tool', []);
        await vi.waitFor(() => expect(mocks.spawn).toHaveBeenCalledOnce());
        proc.emit('close', 2, null);

        const failure: unknown = await resultPromise.catch((error: unknown) => error);
        expect(failure).toMatchObject({ kind: 'exit-code' });
        if (process.platform === 'win32') {
            expect(getUnprovenNativeTerminationDetail(failure)).toBeDefined();
            expect(mocks.removeManagedScratchTempDir).not.toHaveBeenCalled();
            expect(mocks.unregisterManagedProcess).not.toHaveBeenCalled();
        } else {
            expect(getUnprovenNativeTerminationDetail(failure)).toBeUndefined();
            expect(mocks.removeManagedScratchTempDir).toHaveBeenCalledOnce();
            expect(mocks.unregisterManagedProcess).toHaveBeenCalledOnce();
        }
    });

    it('keeps managed native scratch when cancellation cannot prove tree death', async () => {
        vi.stubEnv('EVB_APP_TEMP_NAMESPACE', 'profile-one');
        const proc = new MockNativeProcess();
        mocks.spawn.mockReturnValue(proc);
        mocks.terminateDetachedChildProcess.mockResolvedValueOnce(false);
        const controller = new AbortController();
        const { runNativeCommand } = await import('@electron/native-tools/runNativeCommand');

        const resultPromise = runNativeCommand('/bin/tool', [], { signal: controller.signal });
        await vi.waitFor(() => expect(mocks.spawn).toHaveBeenCalledOnce());
        controller.abort();

        await expect(resultPromise).rejects.toMatchObject({ message: /(?:This|The) operation was aborted/u });
        expect(mocks.removeManagedScratchTempDir).not.toHaveBeenCalled();
        expect(mocks.unregisterManagedProcess).not.toHaveBeenCalled();
    });

    it('resolves allowed exit codes and captures bounded stdout/stderr', async () => {
        const proc = new MockNativeProcess();
        mocks.spawn.mockReturnValue(proc);
        const { runNativeCommand } = await import('@electron/native-tools/runNativeCommand');

        const resultPromise = runNativeCommand('/bin/tool', ['--version'], { allowedExitCodes: [0, 3] });
        proc.stdout.emit('data', Buffer.from('ok'));
        proc.stderr.emit('data', Buffer.from('warn'));
        proc.emit('close', 3, null);

        await expect(resultPromise).resolves.toEqual({
            stdout: 'ok',
            stderr: 'warn',
            exitCode: 3,
        });
    });

    it('streams long-lived stdout without retaining it and reports close', async () => {
        const proc = new MockNativeProcess();
        const chunks: string[] = [];
        const onClose = vi.fn();
        mocks.spawn.mockReturnValue(proc);
        const { runNativeCommand } = await import('@electron/native-tools/runNativeCommand');

        const resultPromise = runNativeCommand('/bin/tool', [], {
            longLived: true,
            maxStdoutBytes: 3,
            onStdout: (chunk) => chunks.push(chunk),
            onClose,
        });
        proc.stdout.emit('data', Buffer.from('streamed output'));
        proc.emit('close', 0, null);

        await expect(resultPromise).resolves.toEqual({
            stdout: '',
            stderr: '',
            exitCode: 0,
        });
        expect(chunks.join('')).toBe('streamed output');
        expect(onClose).toHaveBeenCalledOnce();
    });

    it('terminates the process when the spawn callback fails', async () => {
        const proc = new MockNativeProcess();
        mocks.spawn.mockReturnValue(proc);
        mocks.terminateDetachedChildProcess.mockResolvedValueOnce(true);
        const { runNativeCommand } = await import('@electron/native-tools/runNativeCommand');

        const resultPromise = runNativeCommand('/bin/tool', [], {
            onSpawn: () => {
                throw new Error('spawn callback exploded');
            },
            terminationGraceMs: 2_345,
        });

        await expect(resultPromise).rejects.toThrow('spawn handler failed: spawn callback exploded');
        expect(mocks.terminateDetachedChildProcess).toHaveBeenCalledWith(proc, 2_345);
    });

    it.each([
        ['stdout' as const, 'onStdout' as const],
        ['stderr' as const, 'onStderr' as const],
    ])('contains throwing %s callbacks and terminates the helper', async (stream, callbackName) => {
        const proc = new MockNativeProcess();
        mocks.spawn.mockReturnValue(proc);
        const { runNativeCommand } = await import('@electron/native-tools/runNativeCommand');
        const resultPromise = runNativeCommand('/bin/tool', [], {
            [callbackName]: () => {
                throw new Error('callback exploded');
            },
        });

        expect(() => proc[stream].emit('data', Buffer.from('progress'))).not.toThrow();

        await expect(resultPromise).rejects.toThrow(`${stream} handler failed: callback exploded`);
        expect(mocks.terminateDetachedChildProcess).toHaveBeenCalledWith(proc, 1_000);
    });

    it('decodes UTF-8 incrementally when multibyte characters straddle process chunks', async () => {
        const proc = new MockNativeProcess();
        const onStdout = vi.fn();
        const onStderr = vi.fn();
        mocks.spawn.mockReturnValue(proc);
        const { runNativeCommand } = await import('@electron/native-tools/runNativeCommand');

        const resultPromise = runNativeCommand('/bin/tool', [], {
            onStderr,
            onStdout,
        });
        const russian = Buffer.from('Предисловие', 'utf8');
        const splitAt = russian.indexOf(0xd1) + 1;
        const stderr = Buffer.from('ошибка', 'utf8');
        proc.stdout.emit('data', russian.subarray(0, splitAt));
        proc.stdout.emit('data', russian.subarray(splitAt));
        proc.stderr.emit('data', stderr.subarray(0, 1));
        proc.stderr.emit('data', stderr.subarray(1));
        proc.emit('close', 0, null);

        await expect(resultPromise).resolves.toEqual({
            stdout: 'Предисловие',
            stderr: 'ошибка',
            exitCode: 0,
        });
        expect(onStdout.mock.calls.flat().join('')).toBe('Предисловие');
        expect(onStderr.mock.calls.flat().join('')).toBe('ошибка');
        expect(onStdout.mock.calls.flat().join('')).not.toContain('\ufffd');
        expect(onStderr.mock.calls.flat().join('')).not.toContain('\ufffd');
    });

    it('formats nonzero exits with truncated output and close signal details', async () => {
        const proc = new MockNativeProcess();
        const log = vi.fn();
        mocks.spawn.mockReturnValue(proc);
        const { runNativeCommand } = await import('@electron/native-tools/runNativeCommand');

        const resultPromise = runNativeCommand('/bin/tool', ['--bad'], {
            commandLabel: 'fixture-tool',
            maxStdoutBytes: 4,
            maxStderrBytes: 4,
            log,
        });
        const rejection: Promise<Error> = resultPromise.then(
            () => {
                throw new Error('Expected command to reject');
            },
            (error) => error as Error,
        );
        proc.stdout.emit('data', Buffer.from('abcdef'));
        proc.stderr.emit('data', Buffer.from('uvwxyz'));
        proc.emit('close', 2, 'SIGTERM');

        const error = await rejection;
        expect(error.message).toContain('fixture-tool failed with exit code 2');
        expect(error.message).toContain('[stderr truncated to 4 bytes]');
        expect(error.message).toContain('signal=SIGTERM');
        expect(error.name).toBe('NativeProcessError');
        const { stdout, stderr } = error as Error & { stdout: string; stderr: string };
        expect(stdout).toMatch(/^.{1,4}$/u);
        expect('abcdef'.endsWith(stdout)).toBe(true);
        expect(stderr).toMatch(/^.{1,4}$/u);
        expect('uvwxyz'.endsWith(stderr)).toBe(true);
        expect(error.message).toContain(`[stderr truncated to 4 bytes]\n${stderr}`);
        expect(log).toHaveBeenCalledWith('error', expect.stringContaining('cmd=/bin/tool --bad'));
    });

    it('classifies native failures from a structured error code instead of message text', async () => {
        const proc = new MockNativeProcess();
        mocks.spawn.mockReturnValue(proc);
        const { runNativeCommand } = await import('@electron/native-tools/runNativeCommand');

        const resultPromise = runNativeCommand('/bin/tool', []);
        proc.stderr.emit('data', Buffer.from('{"code":"corrupt-xref","message":"localized detail"}\n'));
        proc.emit('close', 2, null);

        await expect(resultPromise).rejects.toMatchObject({
            code: 'corrupt-xref',
            message: 'localized detail',
            name: 'NativeToolError',
        });
    });

    it('does not classify an earlier third-party diagnostic as the native error envelope', async () => {
        const proc = new MockNativeProcess();
        mocks.spawn.mockReturnValue(proc);
        const { runNativeCommand } = await import('@electron/native-tools/runNativeCommand');

        const resultPromise = runNativeCommand('/bin/tool', []);
        proc.stderr.emit('data', Buffer.from('{"code":"too-large","message":"diagnostic"}\n'));
        proc.stderr.emit('data', Buffer.from('third-party failure\n'));
        proc.emit('close', 2, null);

        await expect(resultPromise).rejects.toMatchObject({
            name: 'NativeProcessError',
            message: expect.stringContaining('/bin/tool failed with exit code 2'),
        });
    });

    it('rejects stdout truncation by default even for successful exits', async () => {
        const proc = new MockNativeProcess();
        mocks.spawn.mockReturnValue(proc);
        const { runNativeCommand } = await import('@electron/native-tools/runNativeCommand');

        const resultPromise = runNativeCommand('/bin/tool', [], {
            commandLabel: 'fixture-tool',
            maxStdoutBytes: 3,
        });
        const rejection: Promise<Error> = resultPromise.then(
            () => {
                throw new Error('Expected command to reject');
            },
            (error) => error as Error,
        );
        proc.stdout.emit('data', Buffer.from('abcdef'));
        proc.emit('close', 0, null);

        await expect(rejection).resolves.toMatchObject({ message: 'fixture-tool stdout exceeded 3 bytes' });
    });

    // Whether the child's process tree actually died decides whether the caller
    // that owns its input files may reclaim them. These three cases are the only
    // ones the runner can distinguish, and each has to travel on the rejection.
    it('marks a rejection whose process tree termination reported failure', async () => {
        vi.useFakeTimers();
        // `terminateDetachedChildProcess` answering anything but `true` means the
        // tree was still alive when the kill gave up, so its inputs may still be
        // open.
        mocks.terminateDetachedChildProcess.mockResolvedValue(false);
        const proc = new MockNativeProcess();
        mocks.spawn.mockReturnValue(proc);
        const log = vi.fn();
        const { runNativeCommand } = await import('@electron/native-tools/runNativeCommand');
        const { getUnprovenNativeTerminationDetail } = await import('@electron/utils/nativeTerminationProof');

        const rejection = runNativeCommand('/bin/tool', [], {
            log,
            timeoutMs: 10,
        }).catch((error: unknown) => error);
        await vi.advanceTimersByTimeAsync(10);

        const error = await rejection;
        expect((error as Error).message).toBe('/bin/tool timed out after 10ms');
        expect(getUnprovenNativeTerminationDetail(error)).toContain('was not proven dead');
        expect(log).toHaveBeenCalledWith('warn', expect.stringContaining('did not confirm process-tree termination'));
    });

    it('waits for termination proof when the child closes before the proof settles', async () => {
        let proveTermination!: (terminated: boolean) => void;
        const proc = new MockNativeProcess();
        mocks.spawn.mockReturnValue(proc);
        mocks.terminateDetachedChildProcess.mockImplementation(
            () =>
                new Promise<boolean>((resolve) => {
                    proveTermination = resolve;
                }),
        );
        const controller = new AbortController();
        const { runNativeCommand } = await import('@electron/native-tools/runNativeCommand');
        const { getUnprovenNativeTerminationDetail } = await import('@electron/utils/nativeTerminationProof');

        const rejection = runNativeCommand('/bin/tool', [], { signal: controller.signal }).catch((error: unknown) => error);
        controller.abort();
        await Promise.resolve();
        proc.emit('close', null, 'SIGTERM');
        proveTermination(true);

        const error = await rejection;
        expect(getUnprovenNativeTerminationDetail(error)).toBeUndefined();
    });

    it('waits for detached native termination before acknowledging cancellation', async () => {
        const proc = new MockNativeProcess();
        mocks.spawn.mockReturnValue(proc);
        mocks.terminateDetachedChildProcess.mockResolvedValueOnce(true);
        const { cancelNativeCommandGroupAndWait, runNativeCommand } = await import('@electron/native-tools/runNativeCommand');

        const resultPromise = runNativeCommand('/bin/tool', ['--watch'], { cancelGroup: 'job-ack' });
        const rejection = resultPromise.catch((error: unknown) => error as Error);

        await expect(cancelNativeCommandGroupAndWait('job-ack')).resolves.toBe(true);
        await expect(rejection).resolves.toMatchObject({ message: 'The operation was aborted' });
        expect(mocks.terminateDetachedChildProcess).toHaveBeenCalledWith(proc, 1_000);
    });

    it.each(['abnormal-close', 'cancellation', 'job-close'] as const)('retains real Windows scratch after unproven %s', async (mode) => {
        const platform = Object.getOwnPropertyDescriptor(process, 'platform')!;
        const scratchRoot = await mkdtemp(join(tmpdir(), 'native-windows-containment-'));
        onTestFinished(async () => {
            Object.defineProperty(process, 'platform', platform);
            await rm(scratchRoot, {
                recursive: true,
                force: true,
            });
        });
        Object.defineProperty(process, 'platform', {
            value: 'win32',
            configurable: true,
        });
        vi.stubEnv('EVB_APP_TEMP_NAMESPACE', 'windows-containment');
        mocks.createManagedScratchTempDir.mockImplementation(async (prefix) => mkdtemp(join(scratchRoot, prefix)));
        mocks.removeManagedScratchTempDir.mockImplementation(async (path) => {
            await rm(path, {
                recursive: true,
                force: true,
            });
            return true;
        });
        const proc = new MockNativeProcess();
        mocks.spawn.mockReturnValue(proc);
        mocks.terminateDetachedChildProcess.mockResolvedValueOnce(false);
        if (mode === 'job-close') {
            mocks.jobProof.mockReturnValue(Promise.resolve(false));
        }
        const { configureMainJobBroker, mainJobBroker } = await import('@electron/resources/jobBroker');
        configureMainJobBroker(createHostProfile(8, 16 * GIB));
        const { runNativeCommand } = await import('@electron/native-tools/runNativeCommand');
        const { getUnprovenNativeTerminationDetail } = await import('@electron/utils/nativeTerminationProof');
        const controller = new AbortController();
        const result = runNativeCommand('/native/qpdf.exe', [], { signal: controller.signal });
        const rejection = result.catch((error: unknown) => error);
        await vi.waitFor(() => expect(mocks.spawn).toHaveBeenCalledOnce());
        const scratch = await mocks.createManagedScratchTempDir.mock.results[0]!.value;
        if (mode === 'cancellation') {
            controller.abort(new Error('cancel native command'));
        }
        proc.emit('close', 2, null);
        expect(getUnprovenNativeTerminationDetail(await rejection)).toBeDefined();
        expect(existsSync(scratch)).toBe(true);
        expect(mocks.unregisterManagedProcess).not.toHaveBeenCalled();
        // A child not proven gone keeps its native-process charge on the broker.
        expect(mainJobBroker.getSnapshot()).toMatchObject({
            active: 1,
            used: { nativeProcesses: 1 },
        });
    });
});
