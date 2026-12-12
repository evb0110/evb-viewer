import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { FakeAssistantAppServerProcess } from '@tests/unit/electron/helpers/fakeAssistantAppServerProcess';

const mocks = vi.hoisted(() => ({
    spawn: vi.fn(),
    createDetachedChildProcessSpawnOptions: vi.fn((options: Record<string, unknown>) => ({
        ...options,
        detached: true,
    })),
    terminateDetachedChildProcess: vi.fn(),
    logger: {
        info: vi.fn(),
        warn: vi.fn(),
        error: vi.fn(),
    },
}));

vi.mock('child_process', () => ({ spawn: mocks.spawn }));
vi.mock('electron', () => ({ app: { getVersion: () => '0.0.0-test' } }));
vi.mock('@electron/utils/createLogger', () => ({ createLogger: () => mocks.logger }));
vi.mock('@electron/utils/nativeChildProcess', () => ({
    createDetachedChildProcessSpawnOptions: (...args: [Record<string, unknown>]) => mocks.createDetachedChildProcessSpawnOptions(...args),
    terminateDetachedChildProcess: (...args: unknown[]) => mocks.terminateDetachedChildProcess(...args),
}));

async function createClient(process: FakeAssistantAppServerProcess) {
    mocks.spawn.mockReturnValue(process);
    const { CodexAppServerClient } = await import('@electron/features/agent/codexAppServerClient');
    const onNotification = vi.fn();
    const onExit = vi.fn();
    const client = new CodexAppServerClient('/usr/bin/codex', [], {}, '/tmp', onNotification, onExit);
    return {
        client,
        onExit,
        onNotification,
    };
}

describe('CodexAppServerClient stdin handling', () => {
    beforeEach(() => {
        vi.resetModules();
        vi.clearAllMocks();
        mocks.createDetachedChildProcessSpawnOptions.mockImplementation((options: Record<string, unknown>) => ({
            ...options,
            detached: true,
        }));
        mocks.terminateDetachedChildProcess.mockImplementation(async (process: FakeAssistantAppServerProcess) => {
            process.emit('close', 0);
            return true;
        });
    });

    afterEach(async () => {
        vi.useRealTimers();
        const { resetMainOperationLifecycleForTests } = await import('@electron/operation-lifecycle/mainOperationLifecycle');
        resetMainOperationLifecycleForTests();
    });

    it('fails pending requests when the app-server stdin stream errors', async () => {
        const process = new FakeAssistantAppServerProcess((_line, callback) => {
            callback?.();
            return true;
        });
        const { client, onExit } = await createClient(process);

        const request = client.request('thread/start', {});
        process.stdin.emit('error', new Error('EPIPE'));

        await expect(request).rejects.toThrow('Codex app-server stdin failed: EPIPE');
        expect(onExit).toHaveBeenCalledWith('Codex app-server stdin failed: EPIPE');
    });

    it('reassembles split stdout frames and forwards reasoning notifications', async () => {
        const process = new FakeAssistantAppServerProcess((_line, callback) => {
            callback?.();
            return true;
        });
        const { onNotification } = await createClient(process);
        process.stdout.write('{"jsonrpc":"2.0","method":"item/reasoning/summaryTextDelta","params":{"delta":"plan');
        process.stdout.write('","threadId":"thread-1"}}\n');

        expect(onNotification).toHaveBeenCalledWith(
            expect.objectContaining({
                method: 'item/reasoning/summaryTextDelta',
                params: {
                    delta: 'plan',
                    threadId: 'thread-1',
                },
            }),
        );
    });

    it('rejects pending requests with a typed error and terminates on an oversized stdout record', async () => {
        const fakeProcess = new FakeAssistantAppServerProcess((_line, callback) => {
            callback?.();
            return true;
        });
        const { client } = await createClient(fakeProcess);
        const { CodexAppServerRecordTooLargeError } = await import('@electron/features/agent/codexAppServerClient');
        const request = client.request('thread/start', {});

        fakeProcess.stdout.write('x'.repeat(32 * 1024 * 1024 + 1));

        await expect(request).rejects.toMatchObject({
            name: 'CodexAppServerRecordTooLargeError',
            maxBytes: 32 * 1024 * 1024,
        });
        await vi.waitFor(() => {
            expect(mocks.terminateDetachedChildProcess).toHaveBeenCalledWith(fakeProcess, 1_000);
        });
        await expect(request).rejects.toBeInstanceOf(CodexAppServerRecordTooLargeError);
    });

    it('retains lifecycle accounting until a later shutdown proves tree termination', async () => {
        const fakeProcess = new FakeAssistantAppServerProcess((_line, callback) => {
            callback?.();
            return true;
        });
        mocks.terminateDetachedChildProcess.mockImplementationOnce(async () => {
            fakeProcess.emit('close', 0);
            return false;
        });
        const { client } = await createClient(fakeProcess);
        const { snapshotMainOperations } = await import('@electron/operation-lifecycle/mainOperationLifecycle');

        await expect(client.shutdown()).rejects.toThrow('process tree did not terminate cleanly');

        expect(snapshotMainOperations()).toEqual([expect.objectContaining({ kind: 'resource-cleanup' })]);

        await client.shutdown();

        expect(mocks.terminateDetachedChildProcess).toHaveBeenCalledTimes(2);
        expect(snapshotMainOperations()).toEqual([]);
    });
});
