import type { TMenuEventCallback, TMenuEventUnsubscribe } from '@contracts/electronApiCommon';
import { RELEASE_CHANNELS } from '@contracts/releaseChannels.mjs';
import * as v from 'valibot';

const APP_UPDATE_VERSION_MAX_LENGTH = 128;
const APP_UPDATE_MESSAGE_MAX_LENGTH = 4_096;
const appUpdatePhaseSchema = v.picklist(
    ['idle', 'checking', 'available', 'downloading', 'downloaded', 'installing', 'no-update', 'error', 'unsupported'],
    'invalid app update status',
);
const ANDROID_APP_UPDATE_REASONS = [
    'check-failed',
    'check-timed-out',
    'network-unavailable',
    'feed-unavailable',
    'download-failed',
    'install-failed',
    'install-permission-denied',
    'install-preparation-failed',
    'store-updates',
    'signed-build-required',
    'runtime-unsupported',
    // A downloaded update whose restart was held so open work could be kept.
    'restart-held',
    // The running version is an update this app installed, reported once.
    'update-applied',
] as const;

export const androidAppUpdateStatusSchema = v.object(
    {
        // A staged workspace restarts locally. Only a full APK goes through Android's installer.
        // Only an explicit Android transfer can be deferred while it is in progress.
        androidCanCancel: v.optional(v.boolean()),
        androidPayload: v.optional(v.picklist(['web', 'apk'])),
        reason: v.optional(v.picklist(ANDROID_APP_UPDATE_REASONS, 'invalid app update reason')),
        phase: appUpdatePhaseSchema,
        origin: v.picklist(['auto', 'manual'], 'invalid app update status'),
        version: v.nullable(
            v.pipe(v.string('invalid app update status'), v.maxLength(APP_UPDATE_VERSION_MAX_LENGTH, 'invalid app update status')),
        ),
        percent: v.nullable(
            v.pipe(
                v.number('invalid app update status'),
                v.finite('invalid app update status'),
                v.minValue(0, 'invalid app update status'),
                v.maxValue(100, 'invalid app update status'),
            ),
        ),
        // Bytes received while downloading, when the updater knows the total size.
        bytes: v.optional(
            v.object(
                {
                    transferred: v.pipe(
                        v.number('invalid app update status'),
                        v.finite('invalid app update status'),
                        v.minValue(0, 'invalid app update status'),
                    ),
                    total: v.pipe(
                        v.number('invalid app update status'),
                        v.finite('invalid app update status'),
                        v.minValue(1, 'invalid app update status'),
                    ),
                },
                'invalid app update status',
            ),
        ),
        message: v.nullable(
            v.pipe(v.string('invalid app update status'), v.maxLength(APP_UPDATE_MESSAGE_MAX_LENGTH, 'invalid app update status')),
        ),
        // Per-window presentation eligibility. Restores are silent except for an
        // unreceived startup install failure, consumed by the first ready renderer.
        requestedHere: v.optional(v.boolean('invalid app update status')),
    },
    'invalid app update status',
);
type TAndroidAppUpdateStatus = v.InferOutput<typeof androidAppUpdateStatusSchema>;
export type TAppUpdateReason = NonNullable<TAndroidAppUpdateStatus['reason']> | 'install-not-confirmed';
export interface IAppUpdateStatus extends Omit<TAndroidAppUpdateStatus, 'reason'> {
    reason?: TAppUpdateReason | undefined;
}
export type TAppUpdateCheckOrigin = IAppUpdateStatus['origin'];
export type TAppUpdatePhase = IAppUpdateStatus['phase'];

export const updateChannelSchema = v.picklist(RELEASE_CHANNELS);
export type TAppUpdateChannel = v.InferOutput<typeof updateChannelSchema>;
export const updateChannelStateSchema = v.object({
    supported: v.boolean(),
    channel: updateChannelSchema,
    buildChannel: updateChannelSchema,
});
export type IAppUpdateChannelState = v.InferOutput<typeof updateChannelStateSchema>;

export interface IUpdatesCapability {
    getChannel: () => Promise<IAppUpdateChannelState>;
    setChannel: (channel: TAppUpdateChannel) => Promise<IAppUpdateChannelState>;
    getState: () => Promise<IAppUpdateStatus>;
    check: () => Promise<{ started: boolean }>;
    download: () => Promise<{ started: boolean }>;
    install: () => Promise<{ started: boolean }>;
    defer: () => Promise<void>;
    skipVersion: (version: string) => Promise<void>;
    onStatus: (callback: (payload: IAppUpdateStatus) => void) => () => void;
    onMenuCheckForUpdates: (callback: TMenuEventCallback) => TMenuEventUnsubscribe;
}
