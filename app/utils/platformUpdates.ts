import type { TTranslationKey } from '@i18n-app';
import type { IAppUpdateChannelState, IAppUpdateStatus, IUpdatesCapability, TAppUpdateReason } from '@contracts/updatesPlatformFeature';
import { getPlatformAPI, usesSystemUpdateInstaller } from '@app/utils/platform';

export function getUpdatesCapability(): IUpdatesCapability | undefined {
    return getPlatformAPI().updates;
}

/** A platform without an updater, such as the hosted web app, has nothing to check. */
export function isUpdatesCapabilitySupported(status: IAppUpdateStatus) {
    // Eligibility can change when WebView or the current release changes.
    return (
        getUpdatesCapability() !== undefined &&
        (status.phase !== 'unsupported' || (status.reason === 'runtime-unsupported' && usesSystemUpdateInstaller()))
    );
}

type TTranslate = ReturnType<typeof useTypedI18n>['t'];

export function isReturningToStable(state: IAppUpdateChannelState | null | undefined) {
    return state?.channel === 'stable' && state.buildChannel === 'nightly';
}

export function usesPackageInstaller(status: IAppUpdateStatus) {
    return usesSystemUpdateInstaller() && status.androidPayload !== 'web';
}

export function updateReadyDescription(status: IAppUpdateStatus, t: TTranslate) {
    const version = status.version ?? t('updates.unknownVersion');
    if (status.reason === 'restart-held') {
        return t(usesPackageInstaller(status) ? 'updates.systemInstallHeld' : 'updates.restartHeldDescription');
    }
    if (!usesPackageInstaller(status)) {
        return t('updates.readyDescription', { version });
    }
    switch (status.reason) {
        case 'install-permission-denied':
            return t('updates.systemInstallPermission');
        case 'install-failed':
            return t('updates.systemInstallRetry');
        default:
            return t('updates.systemReadyDescription', { version });
    }
}

const updateReasonKeys = {
    'check-failed': 'updates.checkFailed',
    'check-timed-out': 'updates.checkTimedOut',
    'network-unavailable': 'updates.networkUnavailable',
    'feed-unavailable': 'updates.feedUnavailable',
    'download-failed': 'updates.downloadFailed',
    'install-failed': 'updates.installFailed',
    'install-not-confirmed': 'updates.installNotConfirmed',
    'install-permission-denied': 'updates.installPermissionDenied',
    'install-preparation-failed': 'updates.installPreparationFailed',
    'store-updates': 'updates.storeUpdates',
    'signed-build-required': 'updates.signedBuildRequired',
    'runtime-unsupported': 'updates.unsupportedDescription',
    'restart-held': 'updates.restartHeldDescription',
    'update-applied': 'updates.appliedDescription',
} as const satisfies Record<TAppUpdateReason, TTranslationKey>;

export function updateFailureDescription(status: IAppUpdateStatus, t: TTranslate) {
    if (status.reason === 'feed-unavailable') {
        return t('updates.feedUnavailable', { version: status.version ?? t('updates.unknownVersion') });
    }
    if (usesSystemUpdateInstaller()) {
        if (status.reason === 'install-permission-denied') {
            return t('updates.systemInstallPermission');
        }
        if (status.reason === 'install-failed') {
            return t('updates.installPreparationFailed');
        }
    }
    return t(
        status.reason
            ? updateReasonKeys[status.reason]
            : status.phase === 'unsupported'
              ? 'updates.unsupportedDescription'
              : 'updates.unknownError',
    );
}
