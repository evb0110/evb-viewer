import type {
    IAppUpdateChannelState,
    IAppUpdateStatus,
    TAppUpdateChannel,
    TAppUpdatePhase,
    TAppUpdateReason,
} from '@contracts/updatesPlatformFeature';
import {
    computed,
    getCurrentInstance,
    getCurrentScope,
    inject,
    onScopeDispose,
    provide,
    readonly,
    ref,
    shallowReadonly,
    shallowRef,
    type ComputedRef,
    type InjectionKey,
    type Ref,
} from 'vue';
import { getFailureReceipt } from '@contracts/diagnostics/failureReceipt';
import type { IPresentedFailureCapture } from '@app/utils/failureReporter';
import { BrowserLogger } from '@app/utils/browserLogger';
import { getErrorMessage } from '@app/utils/error';
import { captureFailureForPresentation } from '@app/utils/failureReporter';
import { usesSystemUpdateInstaller } from '@app/utils/platform';
import {
    getUpdatesCapability,
    isUpdatesCapabilitySupported,
    isReturningToStable,
    updateFailureDescription,
} from '@app/utils/platformUpdates';

type TUpdateFailureCapture = IPresentedFailureCapture & { technicalDetails?: string };

export type TStatusDialogPhase = Exclude<TAppUpdatePhase, 'idle' | 'downloaded' | 'installing'>;

export interface IUpdateDialogState {
    readonly open: boolean;
    readonly kind: 'status' | 'available' | 'ready';
    readonly phase: TStatusDialogPhase;
    readonly version: string | null;
    readonly percent: number | null;
    readonly message: string | null;
    readonly failure: TUpdateFailureCapture | null;
    readonly reason?: TAppUpdateReason | undefined;
}

type TUpdateFailureAction = 'channel' | 'load' | 'check' | 'download' | 'install' | 'defer' | 'skip' | 'status';

interface IAppWithUnmountHook {
    onUnmount?: (cleanup: () => void) => void;
    vueApp?: { onUnmount?: (cleanup: () => void) => void };
}

export interface IAppUpdatesOwner {
    readonly status: Ref<IAppUpdateStatus>;
    readonly channelState: Readonly<Ref<IAppUpdateChannelState | null>>;
    readonly isChangingChannel: Readonly<Ref<boolean>>;
    setUpdateChannel: (channel: TAppUpdateChannel) => Promise<TUpdateFailureCapture | 'nightly-unavailable' | null>;
    readonly dialogOpen: Readonly<Ref<boolean>>;
    readonly activeUpdateFailure: Readonly<Ref<TUpdateFailureCapture | null>>;
    readonly dialogVersion: ComputedRef<string | null>;
    readonly isCheckInProgress: ComputedRef<boolean>;
    readonly isUpdateSupported: ComputedRef<boolean>;
    ensureInitialized: () => Promise<boolean>;
    checkForUpdates: () => Promise<void>;
    downloadUpdate: () => Promise<void>;
    installUpdateNow: () => Promise<void>;
    deferUpdate: () => Promise<void>;
    skipUpdateVersion: () => Promise<void>;
    showUpdateDialog: () => void;
    closeDialog: () => void;
    dispose: () => void;
}

const DEFAULT_STATUS: IAppUpdateStatus = {
    phase: 'idle',
    origin: 'auto',
    version: null,
    percent: null,
    message: null,
};

const appUpdatesOwnerKey: InjectionKey<IAppUpdatesOwner> = Symbol('app-updates-owner');
const fallbackUpdatesOwnersByApp = new WeakMap<object, IAppUpdatesOwner>();
const hotFallbackUpdatesCleanups = import.meta.hot ? new Set<() => void>() : null;
const UPDATES_HOT_DISPOSERS_SYMBOL = Symbol.for('evb:hmr:useAppUpdates:disposers');
const defaultFallbackUpdatesAppKey = {};

function getHotFallbackUpdatesDisposersByApp(): WeakMap<object, () => void> | null {
    if (!import.meta.hot) {
        return null;
    }
    const existing = Reflect.get(globalThis, UPDATES_HOT_DISPOSERS_SYMBOL);
    if (existing instanceof WeakMap) {
        return existing as WeakMap<object, () => void>;
    }
    const created = new WeakMap<object, () => void>();
    Reflect.set(globalThis, UPDATES_HOT_DISPOSERS_SYMBOL, created);
    return created;
}

function disposeAllHotFallbackUpdatesOwners() {
    for (const cleanup of [...(hotFallbackUpdatesCleanups ?? [])]) {
        cleanup();
    }
}

function resolveFallbackUpdatesAppKey(): object {
    if (typeof tryUseNuxtApp === 'function') {
        const nuxtApp = tryUseNuxtApp();
        if (nuxtApp) {
            return nuxtApp;
        }
    }
    if (typeof useNuxtApp === 'function') {
        try {
            const nuxtApp = useNuxtApp();
            if (nuxtApp) {
                return nuxtApp;
            }
        } catch {
            // Outside an active Nuxt app context (e.g. standalone unit tests).
        }
    }
    return getCurrentInstance()?.appContext.app ?? defaultFallbackUpdatesAppKey;
}

function registerAppUnmountCleanup(appKey: object, cleanup: () => void) {
    const candidate = appKey as IAppWithUnmountHook;
    const onUnmount =
        typeof candidate.onUnmount === 'function'
            ? candidate.onUnmount.bind(candidate)
            : typeof candidate.vueApp?.onUnmount === 'function'
              ? candidate.vueApp.onUnmount.bind(candidate.vueApp)
              : null;
    onUnmount?.(cleanup);
}

function toErrorMessage(error: unknown) {
    const message = getErrorMessage(error);
    if (message.trim().length > 0) {
        return message;
    }
    return String(error);
}

function captureUpdateFailure(error: unknown, action: TUpdateFailureAction, message: string): TUpdateFailureCapture {
    const existingFailure = getFailureReceipt(error);
    const presentation = existingFailure
        ? { failure: existingFailure }
        : captureFailureForPresentation({
              code: 'UPDATE_OPERATION_FAILED',
              local: {
                  source: 'updates',
                  message,
                  cause: error,
                  data: { action },
              },
          });
    BrowserLogger.error('updates', message, error, presentation.failure);
    return {
        ...presentation,
        technicalDetails: toErrorMessage(error),
    };
}

export function createAppUpdatesOwner(): IAppUpdatesOwner {
    const status = shallowRef<IAppUpdateStatus>({ ...DEFAULT_STATUS });
    const dialogOpen = ref(false);
    const channelState = shallowRef<IAppUpdateChannelState | null>(null);
    const savingChannel = ref(false);
    let channelRevision = 0;
    let initialized = false;
    let statusUnsubscribe: (() => void) | null = null;
    let initializationPromise: Promise<boolean> | null = null;
    let ownerGeneration = 0;
    const activeUpdateFailure = shallowRef<TUpdateFailureCapture | null>(null);

    function closeDialog() {
        dialogOpen.value = false;
    }

    function showUpdateDialog() {
        if (status.value.phase !== 'idle' && status.value.phase !== 'no-update') {
            dialogOpen.value = true;
        }
    }

    function applyStatus(
        nextStatus: IAppUpdateStatus,
        failure: TUpdateFailureCapture | null = null,
        opensDialog = nextStatus.origin === 'manual',
    ) {
        status.value = nextStatus;

        if (nextStatus.phase === 'error' && nextStatus.reason !== 'install-permission-denied') {
            activeUpdateFailure.value =
                failure ??
                activeUpdateFailure.value ??
                captureUpdateFailure(
                    new Error(nextStatus.message ?? 'Update status reported an error.'),
                    'status',
                    'Update status reported an error',
                );
        } else {
            activeUpdateFailure.value = null;
        }

        // Manual checks, up-to-date results, background downloads, and restarts
        // stay non-blocking and never cover the document with a modal. A manual
        // check result opens the dialog here unless the caller says otherwise;
        // automatic offers and ready-to-install updates stay non-blocking.
        if (
            nextStatus.phase === 'checking' ||
            nextStatus.phase === 'downloading' ||
            nextStatus.phase === 'installing' ||
            nextStatus.phase === 'no-update' ||
            nextStatus.reason === 'restart-held'
        ) {
            closeDialog();
        } else if (nextStatus.phase === 'error' && !opensDialog) {
            closeDialog();
        } else if (opensDialog) {
            showUpdateDialog();
        }
    }

    async function downloadUpdate() {
        if (savingChannel.value) {
            return;
        }
        const generation = ownerGeneration;
        closeDialog();
        try {
            await getUpdatesCapability()?.download();
        } catch (error) {
            if (generation !== ownerGeneration) {
                return;
            }
            const message = toErrorMessage(error);
            const failure = captureUpdateFailure(error, 'download', 'Failed to download update');
            applyStatus(
                {
                    phase: 'error',
                    reason: 'download-failed',
                    origin: 'manual',
                    version: status.value.version,
                    percent: null,
                    message,
                },
                failure,
            );
        }
    }

    async function refreshChannel() {
        const revision = ++channelRevision;
        try {
            const state = await getUpdatesCapability()?.getChannel();
            if (revision === channelRevision && state) {
                channelState.value = state;
            }
        } catch (error) {
            // A failed preference read must not take away the normal updater.
            BrowserLogger.warn('updates', 'Failed to load the update channel', error);
        }
    }

    async function setUpdateChannel(channel: TAppUpdateChannel): ReturnType<IAppUpdatesOwner['setUpdateChannel']> {
        if (!channelState.value?.supported || savingChannel.value || channelState.value.channel === channel) {
            return null;
        }
        const generation = ownerGeneration;
        const revision = ++channelRevision;
        savingChannel.value = true;
        closeDialog();
        try {
            const state = await getUpdatesCapability()?.setChannel(channel);
            if (revision === channelRevision && state) {
                channelState.value = state;
                if (channel === 'nightly' && state.channel !== channel) {
                    return 'nightly-unavailable';
                }
            }
            return null;
        } catch (error) {
            return ownerGeneration === generation ? captureUpdateFailure(error, 'channel', 'Failed to change update channel') : null;
        } finally {
            if (ownerGeneration === generation) {
                savingChannel.value = false;
            }
        }
    }

    async function ensureInitialized() {
        if (initialized) {
            return true;
        }
        if (initializationPromise) {
            return initializationPromise;
        }

        const updates = getUpdatesCapability();
        if (!updates) {
            return false;
        }
        const generation = ownerGeneration;
        const isCurrentGeneration = () => generation === ownerGeneration;
        const hydrateStatus = async () => {
            const currentState = await updates.getState();
            if (!isCurrentGeneration()) {
                return;
            }
            if (!initialized || currentState.requestedHere === true) {
                applyStatus(
                    currentState.phase === 'downloaded' && !usesSystemUpdateInstaller()
                        ? {
                              ...currentState,
                              origin: 'auto',
                          }
                        : currentState,
                    null,
                    currentState.requestedHere === true,
                );
            }
        };
        const unsubscribe = updates.onStatus((nextStatus) => {
            if (!isCurrentGeneration()) {
                return;
            }
            initialized = true;
            // A switch in another window always starts a new manual check.
            if (nextStatus.phase === 'checking' && !savingChannel.value) {
                void refreshChannel();
            }
            applyStatus(nextStatus, null, nextStatus.origin === 'manual' && nextStatus.requestedHere === true);
            // A declined system prompt leaves a retryable download, not a startup report.
            if (
                ((nextStatus.phase === 'error' &&
                    (nextStatus.reason === 'install-failed' || nextStatus.reason === 'install-not-confirmed')) ||
                    nextStatus.reason === 'update-applied') &&
                nextStatus.requestedHere === false
            ) {
                void hydrateStatus().catch((error) => BrowserLogger.warn('updates', 'Failed to claim startup update report', error));
            }
        });
        if (statusUnsubscribe && statusUnsubscribe !== unsubscribe) {
            statusUnsubscribe();
        }
        statusUnsubscribe = unsubscribe;

        const pendingInitialization = (async () => {
            try {
                await Promise.all([hydrateStatus(), refreshChannel()]);
                if (!isCurrentGeneration()) {
                    return false;
                }
                initialized = true;
                return true;
            } catch (error) {
                if (!isCurrentGeneration()) {
                    return false;
                }
                const message = toErrorMessage(error);
                const failure = captureUpdateFailure(error, 'load', 'Failed to load update status');
                if (initialized) {
                    return true;
                }

                applyStatus(
                    {
                        phase: 'error',
                        reason: 'check-failed',
                        origin: 'manual',
                        version: status.value.version,
                        percent: null,
                        message,
                    },
                    failure,
                );

                unsubscribe();
                if (statusUnsubscribe === unsubscribe) {
                    statusUnsubscribe = null;
                }
                initialized = false;
                return false;
            } finally {
                if (isCurrentGeneration()) {
                    initializationPromise = null;
                }
            }
        })();

        initializationPromise = pendingInitialization;
        return pendingInitialization;
    }

    async function checkForUpdates() {
        const generation = ownerGeneration;
        if (savingChannel.value) {
            return;
        }
        try {
            if (!(await ensureInitialized()) || generation !== ownerGeneration || savingChannel.value) {
                return;
            }
            await getUpdatesCapability()?.check();
        } catch (error) {
            if (generation !== ownerGeneration) {
                return;
            }
            const message = toErrorMessage(error);
            const failure = captureUpdateFailure(error, 'check', 'Failed to check for updates');
            applyStatus(
                {
                    phase: 'error',
                    reason: 'check-failed',
                    origin: 'manual',
                    version: status.value.version,
                    percent: null,
                    message,
                },
                failure,
            );
        }
    }

    async function installUpdateNow() {
        if (savingChannel.value) {
            return;
        }
        const generation = ownerGeneration;
        try {
            closeDialog();
            await getUpdatesCapability()?.install();
        } catch (error) {
            if (generation !== ownerGeneration) {
                return;
            }
            const message = toErrorMessage(error);
            const failure = captureUpdateFailure(error, 'install', 'Failed to install update');
            applyStatus(
                {
                    phase: 'error',
                    reason: 'install-failed',
                    origin: 'manual',
                    version: status.value.version,
                    percent: null,
                    message,
                },
                failure,
            );
        }
    }

    async function deferUpdate() {
        if (savingChannel.value) {
            return;
        }
        const generation = ownerGeneration;
        try {
            closeDialog();
            await getUpdatesCapability()?.defer();
        } catch (error) {
            if (generation !== ownerGeneration) {
                return;
            }
            const message = toErrorMessage(error);
            const failure = captureUpdateFailure(error, 'defer', 'Failed to defer update');
            applyStatus(
                {
                    phase: 'error',
                    reason: 'check-failed',
                    origin: 'manual',
                    version: status.value.version,
                    percent: null,
                    message,
                },
                failure,
            );
        }
    }

    async function skipUpdateVersion() {
        if (savingChannel.value) {
            return;
        }
        const version = status.value.version;
        if (!version) {
            closeDialog();
            return;
        }

        const generation = ownerGeneration;
        try {
            closeDialog();
            await getUpdatesCapability()?.skipVersion(version);
        } catch (error) {
            if (generation !== ownerGeneration) {
                return;
            }
            const message = toErrorMessage(error);
            const failure = captureUpdateFailure(error, 'skip', 'Failed to skip update version');
            applyStatus(
                {
                    phase: 'error',
                    reason: 'check-failed',
                    origin: 'manual',
                    version: status.value.version,
                    percent: null,
                    message,
                },
                failure,
            );
        }
    }

    function dispose() {
        ownerGeneration += 1;
        channelRevision += 1;
        channelState.value = null;
        savingChannel.value = false;
        if (statusUnsubscribe) {
            statusUnsubscribe();
            statusUnsubscribe = null;
        }
        initializationPromise = null;
        initialized = false;
        activeUpdateFailure.value = null;
        status.value = { ...DEFAULT_STATUS };
        closeDialog();
    }

    // A manual check takes over a pending automatic one.
    const isCheckInProgress = computed(() => {
        return savingChannel.value || (status.value.phase === 'checking' && status.value.origin === 'manual');
    });

    const isUpdateSupported = computed(() => isUpdatesCapabilitySupported(status.value));

    const dialogVersion = computed(() => status.value.version);

    return {
        status,
        channelState: shallowReadonly(channelState),
        isChangingChannel: readonly(savingChannel),
        setUpdateChannel,
        dialogOpen: readonly(dialogOpen),
        activeUpdateFailure: shallowReadonly(activeUpdateFailure),
        dialogVersion,
        isCheckInProgress,
        isUpdateSupported,
        ensureInitialized,
        checkForUpdates,
        downloadUpdate,
        installUpdateNow,
        deferUpdate,
        skipUpdateVersion,
        showUpdateDialog,
        closeDialog,
        dispose,
    };
}

function getFallbackUpdatesOwner(): IAppUpdatesOwner {
    const appKey = resolveFallbackUpdatesAppKey();
    let owner = fallbackUpdatesOwnersByApp.get(appKey);
    if (!owner) {
        const hotDisposers = getHotFallbackUpdatesDisposersByApp();
        if (hotDisposers && appKey !== defaultFallbackUpdatesAppKey) {
            hotDisposers.get(appKey)?.();
        }
        const created = createAppUpdatesOwner();
        fallbackUpdatesOwnersByApp.set(appKey, created);
        const cleanup = () => {
            hotFallbackUpdatesCleanups?.delete(cleanup);
            if (hotDisposers?.get(appKey) === cleanup) {
                hotDisposers.delete(appKey);
            }
            if (fallbackUpdatesOwnersByApp.get(appKey) === created) {
                fallbackUpdatesOwnersByApp.delete(appKey);
            }
            created.dispose();
        };
        hotFallbackUpdatesCleanups?.add(cleanup);
        if (hotDisposers && appKey !== defaultFallbackUpdatesAppKey) {
            hotDisposers.set(appKey, cleanup);
        }
        registerAppUnmountCleanup(appKey, cleanup);
        owner = created;
    }
    return owner;
}

function projectAppUpdates(owner: IAppUpdatesOwner) {
    const { t } = useTypedI18n();
    const presentedDialog = computed<IUpdateDialogState>(() => {
        const current = owner.status.value;
        return Object.freeze({
            open: owner.dialogOpen.value && !owner.isChangingChannel.value,
            kind: current.phase === 'downloaded' ? 'ready' : current.phase === 'available' ? 'available' : 'status',
            phase:
                current.phase === 'idle'
                    ? 'checking'
                    : current.phase === 'downloaded' || current.phase === 'installing'
                      ? 'downloading'
                      : current.phase,
            version: current.version,
            percent: current.percent,
            reason: current.reason,
            failure: owner.activeUpdateFailure.value,
            message:
                current.phase === 'no-update' && isReturningToStable(owner.channelState.value)
                    ? t('updates.waitForStable', { version: current.version ?? t('updates.unknownVersion') })
                    : current.phase === 'error' || current.phase === 'unsupported'
                      ? updateFailureDescription(current, t)
                      : current.message,
        });
    });

    return {
        status: owner.status,
        channelState: owner.channelState,
        isChangingChannel: owner.isChangingChannel,
        setUpdateChannel: owner.setUpdateChannel,
        dialog: presentedDialog,
        dialogOpen: owner.dialogOpen,
        dialogVersion: owner.dialogVersion,
        isCheckInProgress: owner.isCheckInProgress,
        isUpdateSupported: owner.isUpdateSupported,
        ensureInitialized: owner.ensureInitialized,
        checkForUpdates: owner.checkForUpdates,
        downloadUpdate: owner.downloadUpdate,
        installUpdateNow: owner.installUpdateNow,
        deferUpdate: owner.deferUpdate,
        skipUpdateVersion: owner.skipUpdateVersion,
        showUpdateDialog: owner.showUpdateDialog,
        closeDialog: owner.closeDialog,
    };
}

/** Called once by the shell root to own the single renderer-wide updater subscription and dispose it on teardown. */
export const provideAppUpdates = () => {
    const owner = createAppUpdatesOwner();
    provide(appUpdatesOwnerKey, owner);
    if (getCurrentScope()) {
        onScopeDispose(owner.dispose);
    }
    return {
        ...projectAppUpdates(owner),
        dispose: owner.dispose,
    };
};

export const useAppUpdates = () => {
    const owner = (getCurrentInstance() ? inject(appUpdatesOwnerKey, null) : null) ?? getFallbackUpdatesOwner();
    return projectAppUpdates(owner);
};

if (import.meta.hot) {
    import.meta.hot.dispose(disposeAllHotFallbackUpdatesOwners);
}
