import type { TScanCleanupProgress } from '@contracts/scan-cleanup/electronApiScanCleanup';
import { SCAN_CLEANUP_SUB_PAGE_STAGES } from '@contracts/scan-cleanup/nativeProtocolV3';
import type { TTranslateFn } from '@i18n-app';
import { formatElapsedClock } from '@app/utils/progressFormatting';
import {
    type IScanCleanupActivity,
    type IScanCleanupActivityCount,
    resolveScanCleanupRunActivity,
    SCAN_CLEANUP_ACTIVITY_DETAILS,
} from '@app/modules/scan-cleanup/runtime/resolveScanCleanupActivity';

export const resolveScanCleanupCancelStateKey = (finishing: boolean, cancelRequested: boolean) =>
    finishing ? 'scanCleanup.finishing' : cancelRequested ? 'scanCleanup.canceling' : null;

export const formatScanCleanupActivityCount = (count: IScanCleanupActivityCount, t: TTranslateFn) =>
    count.total === undefined
        ? t('scanCleanup.activity.rechecked', { count: count.completed })
        : t('scanCleanup.runCount', {
              completed: count.completed,
              total: count.total,
          });

/** The work left in the current step, as the job itself measured it. */
export const formatScanCleanupEta = (etaSeconds: number, t: TTranslateFn) =>
    etaSeconds >= 60
        ? t('scanCleanup.activity.etaMinutes', { minutes: Math.max(1, Math.ceil(etaSeconds / 60)) })
        : t('scanCleanup.activity.etaSeconds', { seconds: Math.max(1, Math.ceil(etaSeconds / 5) * 5) });

/** A clock reading such as 0:07 or 1:02:30; digits need no translation. */
export const formatScanCleanupDuration = formatElapsedClock;

/** The widest time text for the active clock mode, so ticking never shifts the line without reserving unused ETA width. */
export const resolveScanCleanupTimeWidestText = (
    t: TTranslateFn,
    options?: {
        hasEta?: boolean | undefined;
        etaSeconds?: number | undefined;
    },
) => {
    const elapsed = t('scanCleanup.activity.elapsed', { time: '88:88' });
    if (options?.hasEta === false) {
        return elapsed;
    }
    const maxMinutes = options?.etaSeconds !== undefined && options.etaSeconds >= 60 * 100 ? 999 : 99;
    return [
        `88:88 · ${t('scanCleanup.activity.etaMinutes', { minutes: maxMinutes })}`,
        `88:88 · ${t('scanCleanup.activity.etaSeconds', { seconds: 55 })}`,
        elapsed,
    ].reduce((widest, candidate) => (candidate.length > widest.length ? candidate : widest));
};

/** The widest live stage label across activity details and sub-page stages. */
export const resolveScanCleanupStageWidestText = (t: TTranslateFn) =>
    [
        ...SCAN_CLEANUP_ACTIVITY_DETAILS.map((detail) => t(`scanCleanup.activity.detail.${detail}`)),
        ...SCAN_CLEANUP_SUB_PAGE_STAGES.map((stage) => t(`scanCleanup.activity.subPageStage.${stage}`)),
    ].reduce((widest, candidate) => (candidate.length > widest.length ? candidate : widest), '');

export const formatScanCleanupActivityStatus = (activity: IScanCleanupActivity, t: TTranslateFn) => {
    const detail = t(`scanCleanup.activity.detail.${activity.detail}`);
    return activity.count === null
        ? detail
        : t('scanCleanup.runStatus', {
              phase: detail,
              counter: formatScanCleanupActivityCount(activity.count, t),
          });
};

/**
 * One sentence for a run seen from outside the workspace, such as the reader
 * toolbar's scan cleanup button.
 */
export const formatScanCleanupProgress = (
    progress: Pick<TScanCleanupProgress, 'stage' | 'completedUnits' | 'totalUnits'> & Partial<TScanCleanupProgress>,
    t: TTranslateFn,
) => {
    const activity = resolveScanCleanupRunActivity({
        waitingForDetection: false,
        starting: false,
        progress: {
            percent: 0,
            ...progress,
        },
        committing: false,
    });
    return { text: formatScanCleanupActivityStatus(activity, t) };
};
