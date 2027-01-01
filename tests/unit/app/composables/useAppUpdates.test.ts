import { beforeEach, describe, expect, it, vi } from 'vitest';
import { ref } from 'vue';
import { LOCALE_MESSAGES, type TLocale } from '@i18n-app';
import { formatTranslationLeaf, getNestedTranslationLeaf } from '@i18n-core';
import type { IAppUpdateStatus } from '@contracts/updatesPlatformFeature';
import type { IPlatformApi } from '@contracts/platformApi';
import { createPlatformApiFixture } from '@tests/helpers/createPlatformApiFixture';

const locale = ref<TLocale>('en');
vi.mock('@app/composables/useTypedI18n', () => ({
    useTypedI18n: () => ({
        t: (key: string, params?: Record<string, string>) =>
            formatTranslationLeaf(getNestedTranslationLeaf(LOCALE_MESSAGES[locale.value], key) ?? key, params, locale.value),
    }),
}));

const browserLoggerErrorMock = vi.hoisted(() => vi.fn());

let platformApi: IPlatformApi = createPlatformApiFixture();

vi.mock(import('@app/utils/platform'), async (original) => ({ ...(await original()), getPlatformAPI: () => platformApi }));

vi.mock('@app/utils/browserLogger', () => ({
    BrowserLogger: {
        diagnostic: vi.fn(),
        diagnosticThrottled: vi.fn(),
        error: browserLoggerErrorMock,
    },
}));

function requireStatusListener(listener: ((status: IAppUpdateStatus) => void) | null) {
    if (!listener) {
        throw new Error('Expected update status listener to be registered');
    }
    return listener;
}

describe('useAppUpdates', () => {
    beforeEach(() => {
        vi.resetModules();
        vi.clearAllMocks();
        locale.value = 'en';
        platformApi = createPlatformApiFixture();
    });

    it('keeps the running build separate from the selected channel and refreshes the choice in other windows', async () => {
        const version = '1.0.1-nightly.20261215.2';
        const current = { supported: true, channel: 'nightly', buildChannel: 'nightly' } as const;
        const selected = { ...current, channel: 'stable' } as const;
        let publish!: (status: IAppUpdateStatus) => void;
        const getChannel = vi.fn().mockResolvedValueOnce(current).mockResolvedValue(selected);
        const setChannel = vi.fn().mockResolvedValue(selected);
        platformApi = createPlatformApiFixture({
            overrides: {
                updates: {
                    getChannel,
                    setChannel,
                    onStatus: (callback: (status: IAppUpdateStatus) => void) => {
                        publish = callback;
                        return () => {};
                    },
                },
            },
        });
        const { useAppUpdates } = await import('@app/composables/useAppUpdates');
        const updates = useAppUpdates();
        await updates.ensureInitialized();
        expect(updates.channelState.value).toEqual(current);
        publish({ origin: 'manual', phase: 'checking', version: null, percent: null, message: null, requestedHere: false });
        await vi.waitFor(() => expect(updates.channelState.value).toEqual(selected));
        publish({ origin: 'manual', phase: 'no-update', version, percent: null, message: null, requestedHere: true });
        expect(updates.dialog.value.open).toBe(false);
        expect(updates.dialog.value.message).toContain(`stay on ${version}`);
        updates.showUpdateDialog();
        expect(updates.dialog.value.open).toBe(false);
        setChannel.mockResolvedValueOnce(current);
        await updates.setUpdateChannel('nightly');
        expect(setChannel).toHaveBeenCalledExactlyOnceWith('nightly');
        expect(updates.channelState.value).toEqual(current);
    });

    it('keeps Stable checked until a valid Nightly opt-in and surfaces an unavailable channel', async () => {
        const stable = { supported: true, channel: 'stable', buildChannel: 'stable' } as const;
        const response = Promise.withResolvers<typeof stable>();
        platformApi = createPlatformApiFixture({
            overrides: {
                updates: {
                    getChannel: async () => stable,
                    setChannel: async () => response.promise,
                },
            },
        });
        const { useAppUpdates } = await import('@app/composables/useAppUpdates');
        const updates = useAppUpdates();
        await updates.ensureInitialized();
        const attempt = updates.setUpdateChannel('nightly');
        expect(updates.isCheckInProgress.value).toBe(true);
        expect(updates.channelState.value).toEqual(stable);
        response.resolve(stable);
        await expect(attempt).resolves.toBe('nightly-unavailable');
        expect(updates.isCheckInProgress.value).toBe(false);
        expect(updates.channelState.value).toEqual(stable);
    });

    it('routes manual check requests through the shared updates capability', async () => {
        let statusListener: ((status: IAppUpdateStatus) => void) | null = null;
        const idleStatus: IAppUpdateStatus = {
            phase: 'idle',
            origin: 'auto',
            version: null,
            percent: null,
            message: null,
        };
        const updatesCapability = createPlatformApiFixture({
            overrides: {
                updates: {
                    getState: vi.fn(async () => idleStatus),
                    check: vi.fn(async () => {
                        statusListener?.({
                            ...idleStatus,
                            phase: 'unsupported',
                            origin: 'manual',
                            requestedHere: true,
                        });
                        return { started: false };
                    }),
                    onStatus: vi.fn((callback: (status: IAppUpdateStatus) => void) => {
                        statusListener = callback;
                        return () => {};
                    }),
                },
            },
        }).updates;
        platformApi = createPlatformApiFixture({ overrides: { updates: updatesCapability } });

        const { useAppUpdates } = await import('@app/composables/useAppUpdates');
        const updates = useAppUpdates();

        await updates.checkForUpdates();

        expect(updatesCapability.getState).toHaveBeenCalledOnce();
        expect(updatesCapability.check).toHaveBeenCalledOnce();
        expect(updates.status.value.phase).toBe('unsupported');
        expect(updates.status.value.origin).toBe('manual');
        expect(updates.dialog.value.open).toBe(true);
        expect(updates.dialog.value.kind).toBe('status');

        const anotherConsumer = useAppUpdates();
        expect(anotherConsumer.dialog.value.open).toBe(true);
        expect(Object.isFrozen(updates.dialog.value)).toBe(true);
        expect(Object.getOwnPropertyDescriptor(updates.dialog.value, 'open')?.set).toBeUndefined();
        updates.closeDialog();
        expect(anotherConsumer.dialog.value.open).toBe(false);
        locale.value = 'ru';
        expect(updates.dialog.value.open).toBe(false);
    });

    it('keeps pushed update status when it arrives before the initial state fetch resolves', async () => {
        const initialState = Promise.withResolvers<IAppUpdateStatus>();
        let statusListener: ((status: IAppUpdateStatus) => void) | null = null;
        const idleStatus: IAppUpdateStatus = {
            phase: 'idle',
            origin: 'auto',
            version: null,
            percent: null,
            message: null,
        };
        const pushedStatus: IAppUpdateStatus = {
            phase: 'downloaded',
            origin: 'auto',
            version: '2.0.0',
            percent: 100,
            message: null,
        };
        const updatesCapability = createPlatformApiFixture({
            overrides: {
                updates: {
                    getState: vi.fn(() => initialState.promise),
                    onStatus: vi.fn((callback: (status: IAppUpdateStatus) => void) => {
                        statusListener = callback;
                        return () => {};
                    }),
                },
            },
        }).updates;
        platformApi = createPlatformApiFixture({ overrides: { updates: updatesCapability } });

        const { useAppUpdates } = await import('@app/composables/useAppUpdates');
        const updates = useAppUpdates();
        const initializedPromise = updates.ensureInitialized();

        expect(updatesCapability.onStatus).toHaveBeenCalledOnce();
        const registeredStatusListener = requireStatusListener(statusListener);
        registeredStatusListener(pushedStatus);
        initialState.resolve(idleStatus);
        await initializedPromise;

        expect(updatesCapability.getState).toHaveBeenCalledOnce();
        expect(updates.status.value).toEqual(pushedStatus);
        expect(updates.dialog.value.open).toBe(false);

        updates.showUpdateDialog();
        expect(updates.dialog.value).toMatchObject({
            open: true,
            kind: 'ready',
            version: '2.0.0',
        });
    });

    it('keeps downloads non-blocking and closes any open dialog while downloading', async () => {
        let statusListener: ((status: IAppUpdateStatus) => void) | null = null;
        const updatesCapability = createPlatformApiFixture({
            overrides: {
                updates: {
                    onStatus: vi.fn((callback: (status: IAppUpdateStatus) => void) => {
                        statusListener = callback;
                        return () => {};
                    }),
                },
            },
        }).updates;
        platformApi = createPlatformApiFixture({ overrides: { updates: updatesCapability } });

        const { useAppUpdates } = await import('@app/composables/useAppUpdates');
        const updates = useAppUpdates();
        await updates.ensureInitialized();
        const pushToAskingWindow = (status: Pick<IAppUpdateStatus, 'phase'> & Partial<IAppUpdateStatus>) => {
            requireStatusListener(statusListener)({
                origin: 'manual',
                version: '2.0.0',
                percent: null,
                message: null,
                requestedHere: true,
                ...status,
            });
        };

        pushToAskingWindow({ phase: 'available' });
        expect(updates.dialog.value.open).toBe(true);

        pushToAskingWindow({ phase: 'no-update' });
        expect(updates.dialog.value).toMatchObject({
            open: false,
            phase: 'no-update',
        });
        updates.showUpdateDialog();
        expect(updates.dialog.value.open).toBe(false);

        pushToAskingWindow({ phase: 'checking' });
        expect(updates.isCheckInProgress.value).toBe(true);
        expect(updates.dialog.value.open).toBe(false);

        pushToAskingWindow({ phase: 'available' });
        expect(updates.isCheckInProgress.value).toBe(false);
        expect(updates.dialog.value.open).toBe(true);

        pushToAskingWindow({
            phase: 'downloading',
            percent: 10,
        });
        expect(updates.dialog.value).toMatchObject({
            open: false,
            phase: 'downloading',
            percent: 10,
        });

        pushToAskingWindow({
            phase: 'downloading',
            percent: 80,
        });
        expect(updates.dialog.value.open).toBe(false);
        expect(updates.status.value).toMatchObject({
            phase: 'downloading',
            percent: 80,
        });

        // Finishing a background download stays non-blocking (origin: 'auto')
        // until the user explicitly opens the ready dialog or clicks install.
        requireStatusListener(statusListener)({
            origin: 'auto',
            version: '2.0.0',
            phase: 'downloaded',
            percent: 100,
            message: null,
            requestedHere: true,
        });
        expect(updates.dialog.value).toMatchObject({
            open: false,
            kind: 'ready',
            version: '2.0.0',
        });

        updates.showUpdateDialog();
        expect(updates.dialog.value).toMatchObject({
            open: true,
            kind: 'ready',
            version: '2.0.0',
        });
    });

    it('opens an automatic offer only on request and starts the download only on request', async () => {
        let statusListener: ((status: IAppUpdateStatus) => void) | null = null;
        const download = vi.fn(async () => ({ started: true }));
        const updatesCapability = createPlatformApiFixture({
            overrides: {
                updates: {
                    download,
                    onStatus: vi.fn((callback: (status: IAppUpdateStatus) => void) => {
                        statusListener = callback;
                        return () => {};
                    }),
                },
            },
        }).updates;
        platformApi = createPlatformApiFixture({ overrides: { updates: updatesCapability } });

        const { useAppUpdates } = await import('@app/composables/useAppUpdates');
        const updates = useAppUpdates();
        await updates.ensureInitialized();

        requireStatusListener(statusListener)({
            phase: 'available',
            origin: 'auto',
            version: '2.0.0',
            percent: null,
            message: null,
        });

        expect(download).not.toHaveBeenCalled();
        expect(updates.dialog.value.open).toBe(false);

        updates.showUpdateDialog();
        expect(updates.dialog.value).toMatchObject({
            open: true,
            kind: 'available',
            phase: 'available',
            version: '2.0.0',
        });

        await updates.downloadUpdate();
        expect(download).toHaveBeenCalledOnce();
    });

    it('keeps the dialog closed after Later or Skip publish a manual idle status', async () => {
        let statusListener: ((status: IAppUpdateStatus) => void) | null = null;
        const updatesCapability = createPlatformApiFixture({
            overrides: {
                updates: {
                    onStatus: vi.fn((callback: (status: IAppUpdateStatus) => void) => {
                        statusListener = callback;
                        return () => {};
                    }),
                },
            },
        }).updates;
        platformApi = createPlatformApiFixture({ overrides: { updates: updatesCapability } });

        const { useAppUpdates } = await import('@app/composables/useAppUpdates');
        const updates = useAppUpdates();
        await updates.ensureInitialized();
        const offer: IAppUpdateStatus = {
            phase: 'available',
            origin: 'manual',
            version: '2.0.0',
            percent: null,
            message: null,
            requestedHere: true,
        };

        requireStatusListener(statusListener)(offer);
        expect(updates.dialog.value).toMatchObject({
            open: true,
            kind: 'available',
        });

        await updates.deferUpdate();
        requireStatusListener(statusListener)({
            ...offer,
            phase: 'idle',
        });
        expect(updates.dialog.value.open).toBe(false);
    });

    it('opens a failure dialog only for a check the user asked for', async () => {
        let statusListener: ((status: IAppUpdateStatus) => void) | null = null;
        const updatesCapability = createPlatformApiFixture({
            overrides: {
                updates: {
                    onStatus: vi.fn((callback: (status: IAppUpdateStatus) => void) => {
                        statusListener = callback;
                        return () => {};
                    }),
                },
            },
        }).updates;
        platformApi = createPlatformApiFixture({ overrides: { updates: updatesCapability } });

        const { useAppUpdates } = await import('@app/composables/useAppUpdates');
        const updates = useAppUpdates();
        await updates.ensureInitialized();
        const failedStatus: IAppUpdateStatus = {
            phase: 'error',
            origin: 'auto',
            version: '1.0.0',
            percent: null,
            message: 'offline',
        };

        requireStatusListener(statusListener)(failedStatus);
        expect(updates.dialog.value.open).toBe(false);

        // A manual result the owner addressed to another window updates Settings
        // and the status, but this window's dialog stays closed.
        requireStatusListener(statusListener)({
            ...failedStatus,
            origin: 'manual',
            requestedHere: false,
        });
        expect(updates.status.value).toMatchObject({
            phase: 'error',
            origin: 'manual',
        });
        expect(updates.dialog.value.open).toBe(false);

        requireStatusListener(statusListener)({
            ...failedStatus,
            origin: 'manual',
            requestedHere: true,
        });
        expect(updates.dialog.value).toMatchObject({
            open: true,
            kind: 'status',
            phase: 'error',
            message: 'unknown error',
        });
    });
    it('retries initialization after an initial state fetch failure', async () => {
        const unsupportedStatus: IAppUpdateStatus = {
            phase: 'unsupported',
            origin: 'auto',
            version: null,
            percent: null,
            message: null,
        };
        const getState = vi.fn().mockRejectedValueOnce(new Error('first failure')).mockResolvedValueOnce(unsupportedStatus);
        const updatesCapability = createPlatformApiFixture({ overrides: { updates: { getState } } }).updates;
        platformApi = createPlatformApiFixture({ overrides: { updates: updatesCapability } });

        const { useAppUpdates } = await import('@app/composables/useAppUpdates');
        const updates = useAppUpdates();

        await expect(updates.ensureInitialized()).resolves.toBe(false);
        expect(browserLoggerErrorMock).toHaveBeenCalledOnce();
        expect(browserLoggerErrorMock.mock.calls[0]?.[3]?.eventId).toBe(updates.dialog.value.failure?.failure.eventId);
        expect(updates.dialog.value.failure?.failure.code).toBe('UPDATE_OPERATION_FAILED');
        await expect(updates.ensureInitialized()).resolves.toBe(true);

        expect(getState).toHaveBeenCalledTimes(2);
        expect(updates.status.value.phase).toBe('unsupported');
    });
    it('presents an unreceived startup failure even when a newer push precedes its hydration reply', async () => {
        const hydration = Promise.withResolvers<IAppUpdateStatus>();
        let listener: ((status: IAppUpdateStatus) => void) | null = null;
        platformApi = createPlatformApiFixture({
            overrides: {
                updates: {
                    getState: () => hydration.promise,
                    onStatus: (callback) => {
                        listener = callback;
                        return () => {};
                    },
                },
            },
        });
        const { useAppUpdates } = await import('@app/composables/useAppUpdates');
        const ui = useAppUpdates();
        const initialized = ui.ensureInitialized();
        requireStatusListener(listener)({
            phase: 'checking',
            origin: 'manual',
            version: '2.0.0',
            percent: null,
            message: null,
            requestedHere: false,
        });
        hydration.resolve({
            phase: 'error',
            reason: 'install-failed',
            origin: 'manual',
            version: '2.0.0',
            percent: null,
            message: 'Installation failed',
            requestedHere: true,
        });
        await initialized;
        expect(ui.dialog.value).toMatchObject({
            open: true,
            phase: 'error',
            reason: 'install-failed',
        });
        expect(ui.dialog.value.failure?.technicalDetails).toBe('Installation failed');
    });

    it('isolates shell-provided updater owners and disposes the platform subscription cleanly', async () => {
        const { createSSRApp, defineComponent, h } = await import('vue');
        const { renderToString } = await import('vue/server-renderer');
        const unsubscribers = [vi.fn(), vi.fn()];
        const listeners: Array<(status: IAppUpdateStatus) => void> = [];
        const pendingGetState = Promise.withResolvers<IAppUpdateStatus>();
        let getStateCallCount = 0;
        let onStatusCallCount = 0;
        platformApi = createPlatformApiFixture({
            overrides: {
                updates: {
                    getState: vi.fn((): Promise<IAppUpdateStatus> => {
                        const index = getStateCallCount;
                        getStateCallCount += 1;
                        if (index === 0) {
                            return pendingGetState.promise;
                        }
                        return Promise.resolve({
                            phase: 'idle',
                            origin: 'auto',
                            version: null,
                            percent: null,
                            message: null,
                        });
                    }),
                    onStatus: vi.fn((callback: (status: IAppUpdateStatus) => void) => {
                        listeners.push(callback);
                        const unsubscribe = unsubscribers[onStatusCallCount] ?? vi.fn();
                        onStatusCallCount += 1;
                        return unsubscribe;
                    }),
                },
            },
        });

        const { provideAppUpdates, useAppUpdates } = await import('@app/composables/useAppUpdates');

        let ownerA!: ReturnType<typeof provideAppUpdates>;
        let childA!: ReturnType<typeof useAppUpdates>;
        let ownerB!: ReturnType<typeof provideAppUpdates>;

        const ChildA = defineComponent({
            setup() {
                childA = useAppUpdates();
                return () => null;
            },
        });
        await renderToString(
            createSSRApp(
                defineComponent({
                    setup() {
                        ownerA = provideAppUpdates();
                        return () => h(ChildA);
                    },
                }),
            ),
        );
        await renderToString(
            createSSRApp(
                defineComponent({
                    setup() {
                        ownerB = provideAppUpdates();
                        return () => null;
                    },
                }),
            ),
        );

        const initA = ownerA.ensureInitialized();
        await ownerB.ensureInitialized();

        listeners[1]?.({
            phase: 'available',
            origin: 'manual',
            version: '3.0.0',
            percent: null,
            message: null,
            requestedHere: true,
        });
        expect(ownerB.dialog.value.open).toBe(true);
        expect(ownerA.dialog.value.open).toBe(false);
        expect(childA.dialog.value.open).toBe(false);

        ownerA.dispose();
        expect(unsubscribers[0]).toHaveBeenCalledOnce();
        pendingGetState.resolve({
            phase: 'error',
            origin: 'manual',
            version: '3.0.0',
            percent: null,
            message: 'stale after dispose',
            requestedHere: true,
        });
        await expect(initA).resolves.toBe(false);
        expect(ownerA.dialog.value.open).toBe(false);
        expect(ownerA.status.value.phase).toBe('idle');

        ownerB.dispose();
        expect(unsubscribers[1]).toHaveBeenCalledOnce();
    });

    it('ignores late action rejections after owner disposal and unsubscribes standalone app fallbacks on unmount', async () => {
        const deferDeferred = Promise.withResolvers<void>();
        const unsubscribe = vi.fn();
        let statusListener: ((status: IAppUpdateStatus) => void) | null = null;
        platformApi = createPlatformApiFixture({
            overrides: {
                updates: {
                    onStatus: vi.fn((callback: (status: IAppUpdateStatus) => void) => {
                        statusListener = callback;
                        return unsubscribe;
                    }),
                    defer: vi.fn(() => deferDeferred.promise),
                },
            },
        });

        const { createAppUpdatesOwner, useAppUpdates } = await import('@app/composables/useAppUpdates');

        const owner = createAppUpdatesOwner();
        await owner.ensureInitialized();
        requireStatusListener(statusListener)({
            phase: 'available',
            origin: 'manual',
            version: '4.0.0',
            percent: null,
            message: null,
            requestedHere: true,
        });
        const pendingDefer = owner.deferUpdate();
        owner.dispose();
        deferDeferred.reject(new Error('disk full after teardown'));
        await pendingDefer;
        expect(owner.dialogOpen.value).toBe(false);
        expect(owner.status.value.phase).toBe('idle');
        expect(browserLoggerErrorMock).not.toHaveBeenCalled();

        const standaloneUnsubscribe = vi.fn();
        platformApi = createPlatformApiFixture({
            overrides: {
                updates: {
                    onStatus: vi.fn(() => standaloneUnsubscribe),
                },
            },
        });
        const onUnmountCleanups: Array<() => void> = [];
        vi.stubGlobal('tryUseNuxtApp', () => ({
            vueApp: { onUnmount: (cleanup: () => void) => onUnmountCleanups.push(cleanup) },
        }));
        try {
            const standaloneUpdates = useAppUpdates();
            await standaloneUpdates.ensureInitialized();
            expect(onUnmountCleanups).toHaveLength(1);
            for (const cleanup of onUnmountCleanups) {
                cleanup();
            }
            expect(standaloneUnsubscribe).toHaveBeenCalledOnce();
        } finally {
            vi.unstubAllGlobals();
        }
    });

    it('uses the running appVersion in waitForStable when status.version is null', async () => {
        let statusListener: ((status: IAppUpdateStatus) => void) | null = null;
        platformApi = createPlatformApiFixture({
            overrides: {
                updates: {
                    getChannel: vi.fn(async () => ({
                        channel: 'stable' as const,
                        buildChannel: 'nightly' as const,
                        supported: true,
                    })),
                    onStatus: vi.fn((callback: (status: IAppUpdateStatus) => void) => {
                        statusListener = callback;
                        return () => {};
                    }),
                },
            },
        });
        vi.stubGlobal('useRuntimeConfig', () => ({ public: { appVersion: '0.2.8-nightly.1' } }));
        try {
            const { useAppUpdates } = await import('@app/composables/useAppUpdates');
            const updates = useAppUpdates();
            await updates.ensureInitialized();
            requireStatusListener(statusListener)({
                phase: 'no-update',
                origin: 'manual',
                version: null,
                percent: null,
                message: null,
                requestedHere: true,
            });
            expect(updates.dialog.value.message).toContain('0.2.8-nightly.1');
            expect(updates.dialog.value.message).not.toContain('Unknown version');
        } finally {
            vi.unstubAllGlobals();
        }
    });
});
