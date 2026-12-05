import {beforeEach, describe, expect, it, vi} from 'vitest';
import {ref} from 'vue';
import {LOCALE_MESSAGES, type TLocale} from '@i18n-app';
import {formatTranslationLeaf, getNestedTranslationLeaf, LOCALE_CODES} from '@i18n-core';
import type {IAppUpdateStatus, TAppUpdateReason} from '@contracts/updatesPlatformFeature';
import type {IPlatformApi} from '@contracts/platformApi';
import {createElectronPlatformApiFixture} from '@tests/helpers/createElectronPlatformApiFixture';
import {createPlatformApiFixture} from '@tests/helpers/createPlatformApiFixture';

const locale = ref<TLocale>('en');
vi.mock('@app/composables/useTypedI18n', () => ({
    useTypedI18n: () => ({
        t: (key: string, params?: Record<string, string>) =>
            formatTranslationLeaf(getNestedTranslationLeaf(LOCALE_MESSAGES[locale.value], key) ?? key, params, locale.value),
    }),
}));

const browserLoggerErrorMock = vi.hoisted(() => vi.fn());

const browserPlatformApi = createPlatformApiFixture({
    backend: 'browser',
    overrides: {updates: undefined},
});
let platformApi: IPlatformApi = createElectronPlatformApiFixture();

vi.mock('@app/utils/platform', () => ({getPlatformAPI: () => platformApi}));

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
        platformApi = createElectronPlatformApiFixture();
    });

    it('keeps browser state idle when the optional updates capability is absent', async () => {
        platformApi = browserPlatformApi;

        const {useAppUpdates} = await import('@app/composables/useAppUpdates');
        const updates = useAppUpdates();

        await expect(updates.ensureInitialized()).resolves.toBe(false);

        expect(updates.status.value.phase).toBe('idle');
        expect(updates.dialog.value.open).toBe(false);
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
        const updatesCapability = createElectronPlatformApiFixture({
            updates: {
                getState: vi.fn(async () => idleStatus),
                check: vi.fn(async () => {
                    statusListener?.({
                        ...idleStatus,
                        phase: 'unsupported',
                        origin: 'manual',
                        requestedHere: true,
                    });
                    return {started: false};
                }),
                onStatus: vi.fn((callback: (status: IAppUpdateStatus) => void) => {
                    statusListener = callback;
                    return () => {};
                }),
            },
        }).updates;
        platformApi = createElectronPlatformApiFixture({updates: updatesCapability});

        const {useAppUpdates} = await import('@app/composables/useAppUpdates');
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
        const updatesCapability = createElectronPlatformApiFixture({
            updates: {
                getState: vi.fn(() => initialState.promise),
                onStatus: vi.fn((callback: (status: IAppUpdateStatus) => void) => {
                    statusListener = callback;
                    return () => {};
                }),
            },
        }).updates;
        platformApi = createElectronPlatformApiFixture({updates: updatesCapability});

        const {useAppUpdates} = await import('@app/composables/useAppUpdates');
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
        const updatesCapability = createElectronPlatformApiFixture({
            updates: {
                onStatus: vi.fn((callback: (status: IAppUpdateStatus) => void) => {
                    statusListener = callback;
                    return () => {};
                }),
            },
        }).updates;
        platformApi = createElectronPlatformApiFixture({updates: updatesCapability});

        const {useAppUpdates} = await import('@app/composables/useAppUpdates');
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

        pushToAskingWindow({phase: 'available'});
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
        const download = vi.fn(async () => ({started: true}));
        const updatesCapability = createElectronPlatformApiFixture({
            updates: {
                download,
                onStatus: vi.fn((callback: (status: IAppUpdateStatus) => void) => {
                    statusListener = callback;
                    return () => {};
                }),
            },
        }).updates;
        platformApi = createElectronPlatformApiFixture({updates: updatesCapability});

        const {useAppUpdates} = await import('@app/composables/useAppUpdates');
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
        const updatesCapability = createElectronPlatformApiFixture({
            updates: {
                onStatus: vi.fn((callback: (status: IAppUpdateStatus) => void) => {
                    statusListener = callback;
                    return () => {};
                }),
            },
        }).updates;
        platformApi = createElectronPlatformApiFixture({updates: updatesCapability});

        const {useAppUpdates} = await import('@app/composables/useAppUpdates');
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

        for (const choose of [updates.deferUpdate, updates.skipUpdateVersion]) {
            requireStatusListener(statusListener)(offer);
            expect(updates.dialog.value).toMatchObject({
                open: true,
                kind: 'available',
            });

            await choose();
            requireStatusListener(statusListener)({
                ...offer,
                phase: 'idle',
            });
            expect(updates.dialog.value.open).toBe(false);
        }
    });

    it('opens a failure dialog only for a check the user asked for', async () => {
        let statusListener: ((status: IAppUpdateStatus) => void) | null = null;
        const updatesCapability = createElectronPlatformApiFixture({
            updates: {
                onStatus: vi.fn((callback: (status: IAppUpdateStatus) => void) => {
                    statusListener = callback;
                    return () => {};
                }),
            },
        }).updates;
        platformApi = createElectronPlatformApiFixture({updates: updatesCapability});

        const {useAppUpdates} = await import('@app/composables/useAppUpdates');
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

    it('derives every primary reason from the live locale while keeping raw details', async () => {
        let listener: ((status: IAppUpdateStatus) => void) | null = null;
        platformApi = createElectronPlatformApiFixture({
            updates: {
                onStatus: vi.fn((callback) => {
                    listener = callback;
                    return () => {};
                }),
            },
        });
        const {useAppUpdates} = await import('@app/composables/useAppUpdates');
        const updates = useAppUpdates();
        await updates.ensureInitialized();
        const reasons = {
            'check-timed-out': 'checkTimedOut',
            'network-unavailable': 'networkUnavailable',
            'feed-unavailable': 'feedUnavailable',
            'download-failed': 'downloadFailed',
            'install-preparation-failed': 'installPreparationFailed',
            'store-updates': 'storeUpdates',
            'signed-build-required': 'signedBuildRequired',
            'runtime-unsupported': 'unsupportedDescription',
            'check-failed': 'checkFailed',
            'install-failed': 'installFailed',
            'install-permission-denied': 'installPermissionDenied',
            'restart-held': 'restartHeldDescription',
            'update-applied': 'appliedDescription',
        } as const satisfies Record<TAppUpdateReason, keyof (typeof LOCALE_MESSAGES)['en']['updates']>;
        const raw = 'Raw English technical fault';
        const version = '9.9.9';
        for (const [reason, key] of Object.entries(reasons)) {
            const phase =
                reason === 'store-updates' || reason === 'signed-build-required' || reason === 'runtime-unsupported'
                    ? 'unsupported'
                    : 'error';
            requireStatusListener(listener)({
                phase,
                origin: 'manual',
                version,
                percent: null,
                message: raw,
                reason: reason as TAppUpdateReason,
                requestedHere: true,
            });
            for (const language of LOCALE_CODES) {
                locale.value = language;
                const expected = formatTranslationLeaf(LOCALE_MESSAGES[language].updates[key], {version}, language);
                expect(expected.trim(), `${language}: updates.${key}`).not.toBe('');
                expect(updates.dialog.value, `${language}: ${reason}`).toMatchObject({
                    phase,
                    open: true,
                    message: expected,
                });
                expect(updates.dialog.value.message).not.toContain(raw);
                expect(updates.status.value.message).toBe(raw);
                if (phase === 'unsupported' || reason === 'install-permission-denied') {
                    expect(updates.dialog.value.failure).toBeNull();
                } else {
                    expect(updates.dialog.value.failure?.technicalDetails).toBe(raw);
                }
            }
            requireStatusListener(listener)({
                phase: 'idle',
                origin: 'auto',
                version: null,
                percent: null,
                message: null,
            });
        }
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
        const updatesCapability = createElectronPlatformApiFixture({updates: {getState}}).updates;
        platformApi = createElectronPlatformApiFixture({updates: updatesCapability});

        const {useAppUpdates} = await import('@app/composables/useAppUpdates');
        const updates = useAppUpdates();

        await expect(updates.ensureInitialized()).resolves.toBe(false);
        expect(browserLoggerErrorMock).toHaveBeenCalledOnce();
        expect(browserLoggerErrorMock.mock.calls[0]?.[3]?.eventId).toBe(updates.dialog.value.failure?.failure.eventId);
        expect(updates.dialog.value.failure?.failure.code).toBe('UPDATE_OPERATION_FAILED');
        await expect(updates.ensureInitialized()).resolves.toBe(true);

        expect(getState).toHaveBeenCalledTimes(2);
        expect(updates.status.value.phase).toBe('unsupported');
    });

    const RESTORED_PHASES = ['idle', 'checking', 'available', 'downloading', 'downloaded', 'no-update', 'error', 'unsupported'] as const;
    const RESTORED_ORIGINS = ['auto', 'manual'] as const;
    const RESTORED_STATUS_CASES = RESTORED_PHASES.flatMap((phase) =>
        RESTORED_ORIGINS.map((origin) => ({
            phase,
            origin,
        })),
    );

    it.each(RESTORED_STATUS_CASES)('restores $phase status from $origin origin without opening the modal', async ({phase, origin}) => {
        const restoredStatus: IAppUpdateStatus = {
            phase,
            origin,
            version: '2.0.0',
            percent: phase === 'downloaded' ? 100 : null,
            message: null,
        };
        const updatesCapability = createElectronPlatformApiFixture({updates: {getState: vi.fn(async () => restoredStatus)}}).updates;
        platformApi = createElectronPlatformApiFixture({updates: updatesCapability});

        const {useAppUpdates} = await import('@app/composables/useAppUpdates');
        const updates = useAppUpdates();
        await expect(updates.ensureInitialized()).resolves.toBe(true);

        expect(updates.status.value.phase).toBe(phase);
        expect(updates.dialog.value.open).toBe(false);
    });

    it('presents a restored ready update as the offer whose View action opens the ready dialog', async () => {
        const restoredReady: IAppUpdateStatus = {
            phase: 'downloaded',
            origin: 'manual',
            version: '2.0.0',
            percent: 100,
            message: null,
        };
        const updatesCapability = createElectronPlatformApiFixture({updates: {getState: vi.fn(async () => restoredReady)}}).updates;
        platformApi = createElectronPlatformApiFixture({updates: updatesCapability});

        const {useAppUpdates} = await import('@app/composables/useAppUpdates');
        const updates = useAppUpdates();
        await updates.ensureInitialized();

        expect(updates.dialog.value.open).toBe(false);
        expect(updates.status.value).toMatchObject({
            phase: 'downloaded',
            origin: 'auto',
            version: '2.0.0',
        });

        updates.showUpdateDialog();
        expect(updates.dialog.value).toMatchObject({
            open: true,
            kind: 'ready',
            version: '2.0.0',
        });
    });
    it('presents an unreceived startup failure even when a newer push precedes its hydration reply', async () => {
        const hydration = Promise.withResolvers<IAppUpdateStatus>();
        let listener: ((status: IAppUpdateStatus) => void) | null = null;
        platformApi = createElectronPlatformApiFixture({
            updates: {
                getState: () => hydration.promise,
                onStatus: (callback) => {
                    listener = callback;
                    return () => {};
                },
            },
        });
        const {useAppUpdates} = await import('@app/composables/useAppUpdates');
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
        const {createSSRApp, defineComponent, h} = await import('vue');
        const {renderToString} = await import('vue/server-renderer');
        const unsubscribers = [vi.fn(), vi.fn()];
        const listeners: Array<(status: IAppUpdateStatus) => void> = [];
        const pendingGetState = Promise.withResolvers<IAppUpdateStatus>();
        let getStateCallCount = 0;
        let onStatusCallCount = 0;
        platformApi = createElectronPlatformApiFixture({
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
        });

        const {provideAppUpdates, useAppUpdates} = await import('@app/composables/useAppUpdates');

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
        const skipDeferred = Promise.withResolvers<void>();
        const unsubscribe = vi.fn();
        let statusListener: ((status: IAppUpdateStatus) => void) | null = null;
        platformApi = createElectronPlatformApiFixture({
            updates: {
                onStatus: vi.fn((callback: (status: IAppUpdateStatus) => void) => {
                    statusListener = callback;
                    return unsubscribe;
                }),
                skipVersion: vi.fn(() => skipDeferred.promise),
            },
        });

        const {createAppUpdatesOwner, useAppUpdates} = await import('@app/composables/useAppUpdates');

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
        const pendingSkip = owner.skipUpdateVersion();
        owner.dispose();
        skipDeferred.reject(new Error('disk full after teardown'));
        await pendingSkip;
        expect(owner.dialogOpen.value).toBe(false);
        expect(owner.status.value.phase).toBe('idle');
        expect(browserLoggerErrorMock).not.toHaveBeenCalled();

        const standaloneUnsubscribe = vi.fn();
        platformApi = createElectronPlatformApiFixture({
            updates: {
                onStatus: vi.fn(() => standaloneUnsubscribe),
            },
        });
        const onUnmountCleanups: Array<() => void> = [];
        vi.stubGlobal('tryUseNuxtApp', () => ({
            vueApp: {onUnmount: (cleanup: () => void) => onUnmountCleanups.push(cleanup)},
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
});
