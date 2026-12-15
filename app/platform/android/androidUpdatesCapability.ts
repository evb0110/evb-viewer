import type { ISystemCapability } from '@contracts/systemPlatformFeature';
import type { IAppUpdateStatus, IUpdatesCapability } from '@contracts/updatesPlatformFeature';
import { evbShell } from './bridge';

type TFlush = Parameters<ISystemCapability['onShutdownSaveFlushRequest']>[0];
const flushers = new Set<TFlush>();
const subscribers = new Set<(status: IAppUpdateStatus) => void>();

export const onShutdownSaveFlushRequest: ISystemCapability['onShutdownSaveFlushRequest'] = (callback) => {
    flushers.add(callback);
    return () => {
        flushers.delete(callback);
    };
};

async function install() {
    const current = await evbShell.getUpdateState();
    if (current.phase !== 'downloaded') {
        return { started: false };
    }
    const responses = await Promise.allSettled(Array.from(flushers, async (flush) => flush()));
    const flushed = new Set(responses.flatMap((item) => (item.status === 'fulfilled' ? (item.value.flushedWorkingCopyPaths ?? []) : [])));
    const blocked =
        responses.length === 0 ||
        responses.some((item) => item.status === 'rejected' || item.value.dirtyWorkingCopyPaths?.some((path) => !flushed.has(path)));
    if (blocked) {
        for (const callback of subscribers) {
            callback({ ...current, reason: 'restart-held', requestedHere: true, origin: 'manual' });
        }
        return { started: false };
    }
    return evbShell.installUpdate();
}

export const androidUpdatesCapability: IUpdatesCapability = {
    // Android channels are separate installations, not a runtime preference.
    getChannel: async () => ({ supported: false, channel: 'stable', buildChannel: 'stable' }),
    setChannel: async () => {
        throw new Error('Changing the update channel is not supported on Android.');
    },
    getState: () => evbShell.getUpdateState(),
    check: () => evbShell.checkUpdate(),
    download: () => evbShell.downloadUpdate(),
    install,
    defer: async () => {
        await evbShell.deferUpdate();
    },
    skipVersion: async (version) => {
        await evbShell.skipUpdateVersion({ version });
    },
    onMenuCheckForUpdates: () => () => {},
    onStatus(callback) {
        subscribers.add(callback);
        const listener = evbShell.addListener('updateStatus', callback);
        return () => {
            subscribers.delete(callback);
            void listener.then((handle) => handle.remove());
        };
    },
};
