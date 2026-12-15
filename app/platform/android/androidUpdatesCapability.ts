import type { ISystemCapability } from '@contracts/systemPlatformFeature';
import { ExceptionCode } from '@capacitor/core';
import type { IAppUpdateChannelState, IAppUpdateStatus, IUpdatesCapability, TAppUpdateChannel } from '@contracts/updatesPlatformFeature';
import { isRecord } from '@contracts/runtimeGuards';
import { evbShell } from './bridge';

type TFlush = Parameters<ISystemCapability['onShutdownSaveFlushRequest']>[0];
const flushers = new Set<TFlush>();
const subscribers = new Set<(status: IAppUpdateStatus) => void>();
let switchingChannel = false;
let installing = false;

async function getChannel(): Promise<IAppUpdateChannelState> {
    try {
        return await evbShell.getUpdateChannel();
    } catch (error) {
        // An old native shell still checks for and installs signed Stable updates.
        if (isRecord(error) && error.code === ExceptionCode.Unimplemented) {
            return { supported: false, channel: 'stable', buildChannel: 'stable' };
        }
        throw error;
    }
}

async function setChannel(channel: TAppUpdateChannel): Promise<IAppUpdateChannelState> {
    if (switchingChannel || installing) {
        throw new Error('Cannot change update channel while another updater action is in progress.');
    }
    switchingChannel = true;
    try {
        // Native owns persistence, feed verification, and the follow-up check.
        return await evbShell.setUpdateChannel({ channel });
    } finally {
        switchingChannel = false;
    }
}

export const onShutdownSaveFlushRequest: ISystemCapability['onShutdownSaveFlushRequest'] = (callback) => {
    flushers.add(callback);
    return () => {
        flushers.delete(callback);
    };
};

async function install() {
    if (switchingChannel || installing) {
        return { started: false };
    }
    installing = true;
    try {
        return await installAfterSaving();
    } finally {
        installing = false;
    }
}

async function installAfterSaving() {
    const current = await evbShell.getUpdateState();
    if (current.phase !== 'downloaded' || !current.version) {
        return { started: false };
    }
    const responses = await Promise.allSettled(Array.from(flushers, async (flush) => flush()));
    const flushed = new Set(responses.flatMap((item) => (item.status === 'fulfilled' ? (item.value.flushedWorkingCopyPaths ?? []) : [])));
    const blocked =
        responses.length === 0 ||
        responses.some((item) => item.status === 'rejected' || item.value.dirtyWorkingCopyPaths?.some((path) => !flushed.has(path)));
    // Native checking may have changed the staged candidate while we saved.
    // Do not display an old restart prompt or apply a different candidate.
    const latest = await evbShell.getUpdateState();
    if (latest.phase !== 'downloaded' || latest.version !== current.version || latest.androidPayload !== current.androidPayload) {
        return { started: false };
    }
    if (blocked) {
        for (const callback of subscribers) {
            callback({ ...current, reason: 'restart-held', requestedHere: true, origin: 'manual' });
        }
        return { started: false };
    }
    return evbShell.installUpdate({ expectedVersion: current.version });
}

export const androidUpdatesCapability: IUpdatesCapability = {
    getChannel,
    setChannel,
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
