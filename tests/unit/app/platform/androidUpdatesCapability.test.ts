import { afterEach, describe, expect, it, vi } from 'vitest';
import { androidUpdatesCapability, onShutdownSaveFlushRequest } from '@app/platform/android/androidUpdatesCapability';

const shell = vi.hoisted(() => ({
    getUpdateState: vi.fn(async () => ({ phase: 'downloaded', version: '0.1.612' })),
    installUpdate: vi.fn(async () => ({ started: true })),
    addListener: vi.fn(async () => ({ remove: vi.fn() })),
}));
vi.mock('@app/platform/android/bridge', () => ({ evbShell: shell }));

describe('Android installer save barrier', () => {
    const cleanups: Array<() => void> = [];
    afterEach(() => {
        for (const cleanup of cleanups.splice(0)) {
            cleanup();
        }
        vi.clearAllMocks();
    });
    it('cannot restart before the workspace registers a save handler', async () => {
        expect(await androidUpdatesCapability.install()).toEqual({ started: false });
        expect(shell.installUpdate).not.toHaveBeenCalled();
    });
    it('holds restart if there are unflushed documents', async () => {
        const callback = vi.fn();
        cleanups.push(androidUpdatesCapability.onStatus(callback));
        cleanups.push(onShutdownSaveFlushRequest(() => ({ dirtyWorkingCopyPaths: ['note'] })));
        expect(await androidUpdatesCapability.install()).toEqual({ started: false });
        expect(shell.installUpdate).not.toHaveBeenCalled();
        expect(callback).toHaveBeenCalledWith(expect.objectContaining({ reason: 'restart-held' }));
    });
    it('waits for every registered flush before invoking the installer', async () => {
        const pending = Promise.withResolvers<{ flushedWorkingCopyPaths: string[] }>();
        cleanups.push(onShutdownSaveFlushRequest(() => ({ dirtyWorkingCopyPaths: ['note'] })));
        cleanups.push(onShutdownSaveFlushRequest(() => pending.promise));
        const result = androidUpdatesCapability.install();
        await Promise.resolve();
        expect(shell.installUpdate).not.toHaveBeenCalled();
        pending.resolve({ flushedWorkingCopyPaths: ['note'] });
        expect(await result).toEqual({ started: true });
        expect(shell.installUpdate).toHaveBeenCalledOnce();
    });
    it('fails closed when a flush throws', async () => {
        cleanups.push(
            onShutdownSaveFlushRequest(() => {
                throw new Error('write failed');
            }),
        );
        expect(await androidUpdatesCapability.install()).toEqual({ started: false });
        expect(shell.installUpdate).not.toHaveBeenCalled();
    });
});
