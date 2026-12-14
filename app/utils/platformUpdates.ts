import type { IAppUpdateStatus, IUpdatesCapability } from '@contracts/updatesPlatformFeature';
import { getPlatformAPI, usesSystemUpdateInstaller } from '@app/utils/platform';

export function getUpdatesCapability(): IUpdatesCapability | undefined {
    return getPlatformAPI().updates;
}

/** A platform without an updater, such as the hosted web app, has nothing to check. */
export function isUpdatesCapabilitySupported(status: IAppUpdateStatus) {
    return getUpdatesCapability() !== undefined && status.phase !== 'unsupported';
}

type TTranslate = ReturnType<typeof useTypedI18n>['t'];

export function updateReadyDescription(status: IAppUpdateStatus, t: TTranslate) {
    const version = status.version ?? t('updates.unknownVersion');
    if (!usesSystemUpdateInstaller()) {
        return t('updates.readyDescription', { version });
    }
    switch (status.reason) {
        case 'install-permission-denied':
            return t('updates.systemInstallPermission');
        case 'install-failed':
            return t('updates.systemInstallRetry');
        case 'restart-held':
            return t('updates.restartHeldDescription');
        default:
            return t('updates.systemReadyDescription', { version });
    }
}
