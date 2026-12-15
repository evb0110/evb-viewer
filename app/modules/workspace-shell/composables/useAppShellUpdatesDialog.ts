import type { ComputedRef, Ref } from 'vue';
import { updateReadyDescription, usesPackageInstaller } from '@app/utils/platformUpdates';
import { whenever } from '@vueuse/core';
import type { IAppUpdateStatus } from '@contracts/updatesPlatformFeature';
import { useFailureToast } from '@app/composables/useFailureToast';
import type { IUpdateDialogState } from '@app/composables/useAppUpdates';

// A ready update keeps its Restart item in the status bar, so its notice may
// leave on its own instead of waiting over the document.
const READY_TOAST_DURATION_MS = 8_000;

interface IUseAppShellUpdatesDialogOptions {
    updatesStatus: Ref<IAppUpdateStatus>;
    updatesDialog: Ref<IUpdateDialogState>;
    checkForUpdates: () => Promise<void>;
    updatesDialogVersion: ComputedRef<string | null | undefined>;
    closeUpdatesDialog: () => void;
    deferUpdate: () => Promise<void>;
    downloadUpdate: () => Promise<void>;
    skipUpdateVersion: () => Promise<void>;
    installUpdateNow: () => Promise<void>;
}

export const useAppShellUpdatesDialog = (options: IUseAppShellUpdatesDialogOptions) => {
    const { t } = useTypedI18n();
    const toast = useToast();
    const { presentFailureToast, presentNoticeToast } = useFailureToast();

    // Offers and finished background downloads must not block the reader with
    // a modal, so they appear as non-blocking corner toasts alongside the
    // fixed-width status bar control. Dismissing a toast keeps the status bar
    // action available without skipping the version or triggering an install.
    // Each notice keeps the id the toaster generated: a removed id is filtered
    // out of the toaster later, which would also drop a new notice reusing it.
    let offerToastId: string | number | null = null;
    const removeOfferToast = () => {
        if (offerToastId !== null) {
            toast.remove(offerToastId);
            offerToastId = null;
        }
    };
    watch(
        [
            () => options.updatesStatus.value.phase,
            () => options.updatesStatus.value.origin,
            () => options.updatesStatus.value.version,
            () => options.updatesDialog.value.open,
        ],
        ([phase, origin, version, dialogOpen]) => {
            removeOfferToast();
            if (dialogOpen || origin !== 'auto' || (phase !== 'available' && phase !== 'downloaded')) {
                return;
            }
            const ready = phase === 'downloaded';
            offerToastId = toast.add({
                color: 'neutral',
                title: t(ready ? 'updates.readyTitle' : 'updates.availableTitle'),
                description: ready
                    ? updateReadyDescription(options.updatesStatus.value, t)
                    : t('updates.offerDescription', {
                          version: version ?? t('updates.unknownVersion'),
                      }),
                duration: ready ? READY_TOAST_DURATION_MS : Number.POSITIVE_INFINITY,
                progress: false,
                actions: [
                    {
                        label: t(
                            ready
                                ? usesPackageInstaller(options.updatesStatus.value)
                                    ? 'updates.systemInstallAction'
                                    : 'updates.installAction'
                                : 'updates.downloadAction',
                        ),
                        color: 'primary',
                        onClick: () => {
                            if (ready) {
                                void options.installUpdateNow();
                            } else {
                                void options.downloadUpdate();
                            }
                        },
                    },
                ],
            }).id;
        },
        { immediate: true },
    );
    onScopeDispose(removeOfferToast);

    let upToDateToastId: string | number | null = null;
    const removeUpToDateToast = () => {
        if (upToDateToastId !== null) {
            toast.remove(upToDateToastId);
            upToDateToastId = null;
        }
    };
    onScopeDispose(removeUpToDateToast);

    // One-time outcomes go to the window that claimed them: an up-to-date
    // manual check, a restart that was held to keep open work, and the update
    // this launch now runs.
    watch(
        () => options.updatesStatus.value,
        (status) => {
            if (status.phase !== 'no-update') {
                removeUpToDateToast();
            }
            if (status.requestedHere !== true) {
                return;
            }
            const version = status.version ?? t('updates.unknownVersion');
            if (status.phase === 'no-update' && status.origin === 'manual') {
                removeUpToDateToast();
                const customMessage =
                    options.updatesDialog.value.phase === 'no-update' ? options.updatesDialog.value.message : status.message;
                let toastId: string | number | null = null;
                toastId = presentNoticeToast({
                    tone: customMessage ? 'info' : 'success',
                    title: t(customMessage ? 'settings.updates' : 'updates.upToDateTitle'),
                    description: customMessage ?? t('updates.upToDateDescription', { version }),
                    onDismiss: () => {
                        if (upToDateToastId === toastId) {
                            upToDateToastId = null;
                        }
                    },
                });
                upToDateToastId = toastId;
            } else if (status.phase === 'downloaded' && status.reason === 'restart-held') {
                presentNoticeToast({
                    tone: 'warning',
                    title: t('updates.restartHeldTitle'),
                    description: updateReadyDescription(status, t),
                });
            } else if (status.phase === 'idle' && status.reason === 'update-applied') {
                presentNoticeToast({
                    tone: 'success',
                    title: t('updates.appliedTitle', { version }),
                    description: t('updates.appliedDescription'),
                });
            }
        },
        { immediate: true },
    );

    const updatesDialogTitle = computed(() => {
        if (options.updatesDialog.value.kind === 'ready') {
            return t('updates.readyTitle');
        }
        if (options.updatesDialog.value.kind === 'available') {
            return t('updates.availableTitle');
        }

        switch (options.updatesDialog.value.phase) {
            case 'available':
                return t('updates.availableTitle');
            case 'checking':
                return t('updates.checkingTitle');
            case 'downloading':
                return t('updates.downloadingTitle');
            case 'no-update':
                return t(options.updatesDialog.value.message ? 'settings.updates' : 'updates.upToDateTitle');
            case 'error':
                return t('updates.errorTitle');
            case 'unsupported':
                return t('updates.unsupportedTitle');
        }
    });

    const updatesDialogDescription = computed(() => {
        const version = options.updatesDialogVersion.value ?? t('updates.unknownVersion');

        if (options.updatesDialog.value.kind === 'ready') {
            return updateReadyDescription(options.updatesStatus.value, t);
        }
        if (options.updatesDialog.value.kind === 'available') {
            return t('updates.availableDescription', { version });
        }

        switch (options.updatesDialog.value.phase) {
            case 'available':
                return t('updates.availableDescription', { version });
            case 'checking':
                return t('updates.checkingDescription');
            case 'downloading': {
                const percent = Math.max(0, Math.round(options.updatesDialog.value.percent ?? 0));
                return t('updates.downloadingDescription', {
                    version,
                    percent,
                });
            }
            case 'no-update':
                return options.updatesDialog.value.message ?? t('updates.upToDateDescription', { version });
            case 'error':
                return t('updates.errorDescription', { message: options.updatesDialog.value.message ?? t('updates.unknownError') });
            case 'unsupported':
                return options.updatesDialog.value.message ?? t('updates.unsupportedDescription');
        }
    });

    // A check or download the user asked for that fails ends the dialog and is
    // told the way every failure is.
    whenever(
        () => options.updatesDialog.value.open && options.updatesDialog.value.phase === 'error',
        () => {
            const failure = options.updatesDialog.value.failure;
            const retryDownload = options.updatesDialog.value.reason === 'download-failed';
            const report = {
                title: updatesDialogTitle.value,
                description: updatesDialogDescription.value,
            };
            options.closeUpdatesDialog();
            if (failure) {
                presentFailureToast({
                    ...failure,
                    ...report,
                    ...(retryDownload
                        ? {
                              actions: [
                                  {
                                      label: t('common.retry'),
                                      color: 'neutral',
                                      variant: 'outline',
                                      onClick: () => void options.downloadUpdate(),
                                  },
                              ],
                          }
                        : {}),
                });
            } else {
                presentNoticeToast({
                    tone: 'warning',
                    ...report,
                });
            }
        },
    );

    return {
        handleDeferUpdate() {
            options.closeUpdatesDialog();
            void options.deferUpdate();
        },
        handleDownloadUpdate() {
            void options.downloadUpdate();
        },
        handleInstallUpdate() {
            void options.installUpdateNow();
        },
        handleSkipUpdate() {
            options.closeUpdatesDialog();
            void options.skipUpdateVersion();
        },
        updatesDialogDescription,
        updatesDialogTitle,
    };
};
