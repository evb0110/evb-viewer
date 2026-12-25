import type { TMenuEventCallback, TMenuEventUnsubscribe } from '@contracts/electronApiCommon';
import { definePlatformFeature, type TFeatureCapability, type TFeatureEventMap, type TFeatureInvokeMap } from '@contracts/platformFeature';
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
// Electron can report an unconfirmed installation without changing Android's locked wire schema.
export const appUpdateStatusSchema = v.object(
    {
        ...androidAppUpdateStatusSchema.entries,
        reason: v.optional(v.picklist([...ANDROID_APP_UPDATE_REASONS, 'install-not-confirmed'], 'invalid app update reason')),
    },
    'invalid app update status',
);
export type IAppUpdateStatus = v.InferOutput<typeof appUpdateStatusSchema>;
export type TAppUpdateReason = NonNullable<IAppUpdateStatus['reason']>;
export type TAppUpdateCheckOrigin = IAppUpdateStatus['origin'];
export type TAppUpdatePhase = IAppUpdateStatus['phase'];

export function decodeAppUpdateStatus(value: unknown): IAppUpdateStatus | null {
    const result = v.safeParse(appUpdateStatusSchema, value, { abortEarly: true });
    return result.success ? result.output : null;
}

// Desktop-only channel selection is deliberately outside the versioned Android status ABI.
export const updateChannelSchema = v.picklist(RELEASE_CHANNELS);
export type TAppUpdateChannel = v.InferOutput<typeof updateChannelSchema>;
export const updateChannelStateSchema = v.object({
    supported: v.boolean(),
    channel: updateChannelSchema,
    buildChannel: updateChannelSchema,
});
export type IAppUpdateChannelState = v.InferOutput<typeof updateChannelStateSchema>;

const noArgs = v.strictTuple([]);
const startedResult = v.object({ started: v.boolean('expected a started result') }, 'expected a started result');
const voidResult = v.pipe(
    v.undefined('expected an undefined IPC result'),
    v.transform((): void => undefined),
);
const browserUnsupported = {
    unsupported: 'omitted',
    reason: 'requires-native-backend',
} as const;

export const UPDATES_PLATFORM_FEATURE = definePlatformFeature({
    key: 'updates',
    required: {
        browser: false,
        electron: true,
    },
    methods: {
        getChannel: {
            kind: 'async',
            ipc: { args: noArgs, result: updateChannelStateSchema },
            main: { method: 'getUpdateChannel', context: 'sender' },
            browser: browserUnsupported,
            lazy: 'forwarded',
        },
        setChannel: {
            kind: 'async',
            ipc: { args: v.strictTuple([updateChannelSchema]), result: updateChannelStateSchema },
            main: { method: 'setUpdateChannel', context: 'sender' },
            browser: browserUnsupported,
            lazy: 'forwarded',
        },
        getState: {
            kind: 'async',
            ipc: {
                args: noArgs,
                result: appUpdateStatusSchema,
            },
            main: {
                method: 'getUpdateStatus',
                context: 'sender',
            },
            browser: browserUnsupported,
            lazy: 'forwarded',
        },
        check: {
            kind: 'async',
            ipc: {
                args: noArgs,
                result: startedResult,
            },
            main: {
                method: 'triggerManualUpdateCheck',
                context: 'sender',
            },
            browser: browserUnsupported,
            lazy: 'forwarded',
        },
        download: {
            kind: 'async',
            ipc: {
                args: noArgs,
                result: startedResult,
            },
            main: {
                method: 'downloadAvailableUpdate',
                context: 'sender',
            },
            browser: browserUnsupported,
            lazy: 'forwarded',
        },
        install: {
            kind: 'async',
            ipc: {
                args: noArgs,
                result: startedResult,
            },
            main: {
                method: 'installDownloadedUpdate',
                context: 'sender',
            },
            browser: browserUnsupported,
            lazy: 'forwarded',
        },
        defer: {
            kind: 'async',
            ipc: {
                args: noArgs,
                result: voidResult,
            },
            main: {
                method: 'deferDownloadedUpdate',
                context: 'none',
            },
            browser: browserUnsupported,
            lazy: 'forwarded',
        },
        skipVersion: {
            kind: 'async',
            ipc: {
                args: v.strictTuple([v.string('expected a string')]),
                result: voidResult,
            },
            main: {
                method: 'skipUpdateVersion',
                context: 'none',
            },
            browser: browserUnsupported,
            lazy: 'forwarded',
        },
    },
    events: {
        onStatus: {
            kind: 'event',
            payload: appUpdateStatusSchema,
            browser: browserUnsupported,
            lazy: 'forwarded',
        },
    },
});

interface IUpdatesMenuCapability {
    onMenuCheckForUpdates: (callback: TMenuEventCallback) => TMenuEventUnsubscribe;
}

export type IUpdatesCapability = TFeatureCapability<typeof UPDATES_PLATFORM_FEATURE> & IUpdatesMenuCapability;
export type IUpdatesInvokeMap = TFeatureInvokeMap<typeof UPDATES_PLATFORM_FEATURE>;
export type IUpdatesEventMap = TFeatureEventMap<typeof UPDATES_PLATFORM_FEATURE>;
