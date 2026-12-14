import { usesSystemUpdateInstaller } from '@app/utils/platform';
import { updateReadyDescription } from '@app/utils/platformUpdates';
import { clamp } from 'es-toolkit/math';
import type { IAppUpdateStatus } from '@contracts/updatesPlatformFeature';
import { formatBytes } from '@app/utils/formatters';

export type TUpdateStatusKind = 'checking' | 'available' | 'preparing' | 'downloading' | 'ready' | 'restarting' | 'failed';

export interface IUpdateStatusPresentation {
    kind: TUpdateStatusKind | null;
    actionable: boolean;
    icon: string;
    label: string;
    tooltip: string;
    announcement: string;
    downloadPercent: string | null;
}

type TTranslate = ReturnType<typeof useTypedI18n>['t'];
type TLocale = ReturnType<typeof useTypedI18n>['locale'];

export function resolveUpdateStatusKind(status: IAppUpdateStatus): TUpdateStatusKind | null {
    switch (status.phase) {
        case 'checking':
            return status.origin === 'manual' ? 'checking' : null;
        case 'available':
            return 'available';
        case 'downloading':
            return status.percent === null ? 'preparing' : 'downloading';
        case 'downloaded':
            return 'ready';
        case 'installing':
            return 'restarting';
        case 'error':
            return status.reason === 'download-failed' && status.version ? 'failed' : null;
        default:
            return null;
    }
}

export function resolveUpdateStatusPresentation(status: IAppUpdateStatus, t: TTranslate, locale: TLocale): IUpdateStatusPresentation {
    const kind = resolveUpdateStatusKind(status);
    if (kind === null) {
        return {
            kind: null,
            actionable: false,
            icon: '',
            label: '',
            tooltip: '',
            announcement: '',
            downloadPercent: null,
        };
    }

    const version = status.version ?? t('updates.unknownVersion');
    const percent = clamp(Math.round(status.percent ?? 0), 0, 100);

    switch (kind) {
        case 'checking': {
            const label = t('updates.checkingStatus');
            return {
                kind,
                actionable: false,
                icon: 'i-ph-circle-notch',
                label,
                tooltip: label,
                announcement: label,
                downloadPercent: null,
            };
        }
        case 'available':
            return {
                kind,
                actionable: true,
                icon: 'i-ph-download-simple',
                label: t('updates.availableTitle'),
                tooltip: t('updates.toolbarAvailableTooltip', { version }),
                announcement: t('updates.availableTitle'),
                downloadPercent: null,
            };
        case 'preparing': {
            const label = t('updates.preparingStatus');
            return {
                kind,
                actionable: false,
                icon: 'i-ph-circle-notch',
                label,
                tooltip: label,
                announcement: label,
                downloadPercent: null,
            };
        }
        case 'downloading': {
            const label = t('updates.downloadingTitle');
            const detail = t('updates.downloadingStatus', { version, percent });
            const tooltip = status.bytes
                ? `${detail} · ${t('updates.downloadedBytes', {
                      transferred: formatBytes(status.bytes.transferred, { t, locale }),
                      total: formatBytes(status.bytes.total, { t, locale }),
                  })}`
                : detail;
            return {
                kind,
                actionable: false,
                icon: 'i-ph-circle-notch',
                label,
                tooltip,
                announcement: label,
                downloadPercent: `${percent}%`,
            };
        }
        case 'ready':
            return {
                kind,
                actionable: true,
                icon: 'i-ph-arrows-clockwise',
                label: t(usesSystemUpdateInstaller() ? 'updates.systemInstallAction' : 'updates.restartStatus'),
                tooltip: usesSystemUpdateInstaller() ? updateReadyDescription(status, t) : t('updates.toolbarReadyTooltip', { version }),
                announcement: t('updates.readyTitle'),
                downloadPercent: null,
            };
        case 'restarting': {
            const label = t(usesSystemUpdateInstaller() ? 'updates.systemInstalling' : 'updates.restartingStatus');
            return {
                kind,
                actionable: false,
                icon: 'i-ph-circle-notch',
                label,
                tooltip: label,
                announcement: label,
                downloadPercent: null,
            };
        }
        case 'failed':
            return {
                kind,
                actionable: true,
                icon: 'i-ph-warning',
                label: t('updates.retryStatus'),
                tooltip: t('updates.toolbarDownloadFailedTooltip', { version }),
                announcement: t('updates.errorTitle'),
                downloadPercent: null,
            };
    }
}
