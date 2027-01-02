// @vitest-environment happy-dom
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { createApp, defineComponent, ref } from 'vue';
import { androidUpdatesCapability, onShutdownSaveFlushRequest } from '@app/platform/android/androidUpdatesCapability';
import { useAppShellResilience } from '@app/modules/workspace-shell/composables/useAppShellResilience';
import type { IAppUpdateChannelState, IAppUpdateStatus } from '@contracts/updatesPlatformFeature';
import { cast } from '@tests/helpers/cast';

const stable = { supported: true, channel: 'stable', buildChannel: 'stable' } as const;
const downloaded = {
    phase: 'downloaded',
    version: '0.1.612',
    androidPayload: 'apk',
    origin: 'manual',
    percent: 100,
    message: null,
} as const;

const shell = vi.hoisted(() => ({
    getUpdateState: vi.fn<() => Promise<IAppUpdateStatus>>(),
    getUpdateChannel: vi.fn<() => Promise<IAppUpdateChannelState>>(),
    setUpdateChannel: vi.fn<({ channel }: Pick<IAppUpdateChannelState, 'channel'>) => Promise<IAppUpdateChannelState>>(),
    checkUpdate: vi.fn(async () => ({ started: true })),
    installUpdate: vi.fn(async () => ({ started: true })),
    addListener: vi.fn(async () => ({ remove: vi.fn() })),
}));
vi.mock('@app/platform/android/bridge', () => ({ evbShell: shell }));
vi.mock('@app/utils/getSystemCapability', async () => {
    const { onShutdownSaveFlushRequest: register } = await import('@app/platform/android/androidUpdatesCapability');
    return {
        getSystemCapability: () => ({ onShutdownSaveFlushRequest: register }),
    };
});

beforeEach(() => {
    vi.clearAllMocks();
    shell.getUpdateState.mockReset().mockResolvedValue(downloaded);
    shell.getUpdateChannel.mockReset().mockResolvedValue(stable);
    shell.setUpdateChannel.mockReset().mockResolvedValue(stable);
});

describe('Android update channels', () => {
    it('hides the switch but keeps updates available on legacy native shells', async () => {
        shell.getUpdateChannel.mockRejectedValueOnce(Object.assign(new Error('old bridge'), { code: 'UNIMPLEMENTED' }));
        await expect(androidUpdatesCapability.getChannel()).resolves.toEqual({ ...stable, supported: false });
        await expect(androidUpdatesCapability.check()).resolves.toEqual({ started: true });
    });
    it('does not hide other native errors as an unsupported feature', async () => {
        shell.getUpdateChannel.mockRejectedValueOnce(new Error('I/O failed'));
        await expect(androidUpdatesCapability.getChannel()).rejects.toThrow('I/O failed');
    });
    it('forwards only explicit selections and lets native launch the only fresh check', async () => {
        await expect(androidUpdatesCapability.getChannel()).resolves.toEqual(stable);
        expect(shell.setUpdateChannel).not.toHaveBeenCalled();
        const callsBefore = shell.checkUpdate.mock.calls.length;
        shell.setUpdateChannel.mockResolvedValueOnce(stable);
        await expect(androidUpdatesCapability.setChannel('nightly')).resolves.toEqual(stable);
        shell.setUpdateChannel.mockResolvedValueOnce({ ...stable, channel: 'nightly' });
        await expect(androidUpdatesCapability.setChannel('nightly')).resolves.toEqual({ ...stable, channel: 'nightly' });
        expect(shell.setUpdateChannel.mock.calls).toEqual([[{ channel: 'nightly' }], [{ channel: 'nightly' }]]);
        expect(shell.checkUpdate).toHaveBeenCalledTimes(callsBefore);
    });
    it('does not launch a staged update while changing feeds', async () => {
        const pending = Promise.withResolvers<IAppUpdateChannelState>();
        shell.setUpdateChannel.mockReturnValueOnce(pending.promise);
        const selection = androidUpdatesCapability.setChannel('nightly');
        expect(await androidUpdatesCapability.install()).toEqual({ started: false });
        await expect(androidUpdatesCapability.setChannel('stable')).rejects.toThrow('in progress');
        expect(shell.installUpdate).not.toHaveBeenCalled();
        pending.resolve({ ...stable, channel: 'nightly' });
        await selection;
    });
});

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
        expect(shell.installUpdate).toHaveBeenCalledExactlyOnceWith({ expectedVersion: downloaded.version });
    });
    it('does not switch or install a changed candidate while the workspace is saving', async () => {
        const saveBegan = Promise.withResolvers<void>();
        const finishSave = Promise.withResolvers<{ flushedWorkingCopyPaths: string[] }>();
        cleanups.push(
            onShutdownSaveFlushRequest(() => {
                saveBegan.resolve();
                return finishSave.promise;
            }),
        );
        const currentInstall = androidUpdatesCapability.install();
        await saveBegan.promise;
        await expect(androidUpdatesCapability.setChannel('nightly')).rejects.toThrow('in progress');
        shell.getUpdateState.mockResolvedValue({ ...downloaded, version: '0.1.614-nightly.20261215.1' });
        finishSave.resolve({ flushedWorkingCopyPaths: [] });
        await expect(currentInstall).resolves.toEqual({ started: false });
        expect(shell.installUpdate).not.toHaveBeenCalled();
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
    it('holds restart while a background job is running and installs once it finishes', async () => {
        const callback = vi.fn();
        cleanups.push(androidUpdatesCapability.onStatus(callback));
        let running = true;
        const container = document.createElement('div');
        const app = createApp(
            defineComponent({
                setup() {
                    useAppShellResilience(
                        {
                            editorPanesManager: cast({
                                panes: ref([]),
                                tabs: ref([]),
                                layout: ref(null),
                                activePaneId: ref(null),
                                activeTabId: ref(null),
                                getPaneByTabId: () => null,
                            }),
                            documentSessionsByTabId: ref({}),
                            hasRunningOperation: () => running,
                        },
                        ref(false),
                    );
                    return () => null;
                },
            }),
        );
        app.mount(container);
        cleanups.push(() => app.unmount());

        expect(await androidUpdatesCapability.install()).toEqual({ started: false });
        expect(shell.installUpdate).not.toHaveBeenCalled();
        expect(callback).toHaveBeenCalledWith(expect.objectContaining({ reason: 'restart-held' }));

        running = false;
        expect(await androidUpdatesCapability.install()).toEqual({ started: true });
        expect(shell.installUpdate).toHaveBeenCalledExactlyOnceWith({ expectedVersion: downloaded.version });
    });
});
