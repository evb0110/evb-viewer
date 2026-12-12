import { app, BrowserWindow } from 'electron';
import { join } from 'node:path';
import type { IpcMainInvokeEvent } from 'electron';
import { SCAN_CLEANUP_PLATFORM_FEATURE, type IScanCleanupEventMap } from '@contracts/scan-cleanup/scanCleanupPlatformFeature';
import type { TFeatureMainBindings } from '@contracts/platformFeature';
import { SCAN_CLEANUP_SETTINGS_FILE_NAME, type IScanCleanupSettingsChange } from '@contracts/scan-cleanup/scanCleanupSettings';
import {
    createScanCleanupDetectionService,
    defaultScanCleanupDetectionDependencies,
} from '@electron/features/scan-cleanup/scanCleanupDetectionDependencies';
import { createScanCleanupPageInputsService } from '@electron/features/scan-cleanup/scanCleanupPageInputs';
import {
    createScanCleanupService,
    recoverAndSweepAbandonedScanCleanupScratchDirs,
} from '@electron/features/scan-cleanup/createScanCleanupService';
import { createScanCleanupSettingsStore } from '@electron/features/scan-cleanup/createScanCleanupSettingsStore';
import { shutdownScanCleanupEngineClient } from '@electron/features/scan-cleanup/engine/scanCleanupEngineClient';
import { getAppTempDir } from '@electron/utils/appTempDir';
import { createLogger } from '@electron/utils/createLogger';
import { sendPlatformEvent } from '@electron/utils/sendPlatformEvent';

const detectionService = createScanCleanupDetectionService(defaultScanCleanupDetectionDependencies);
const pageInputsService = createScanCleanupPageInputsService({
    detection: detectionService,
    nativeDependencies: defaultScanCleanupDetectionDependencies,
});
const service = createScanCleanupService(undefined, {
    rasterRetention: detectionService.rasterRetention,
});
const settingsStore = createScanCleanupSettingsStore({
    filePath: join(app.getPath('userData'), SCAN_CLEANUP_SETTINGS_FILE_NAME),
    onSettingsChanged: broadcastGlobalPreferences,
});
const logger = createLogger('scan-cleanup-scratch');
const settingsLogger = createLogger('scan-cleanup-settings');

// A committed global write reaches every trusted window, the writer's included.
// Each renderer store rebases the fields it has no pending local edit for.
function broadcastGlobalPreferences(change: IScanCleanupSettingsChange) {
    for (const window of BrowserWindow.getAllWindows()) {
        sendPlatformEvent<IScanCleanupEventMap, 'scan-cleanup:settings:changed'>(
            window,
            SCAN_CLEANUP_PLATFORM_FEATURE.eventChannels.onSettingsChanged,
            change,
            (error) => settingsLogger.debug('Failed to send scan-cleanup settings change', { error: String(error) }),
        );
    }
}

void Promise.resolve()
    .then(() => recoverAndSweepAbandonedScanCleanupScratchDirs(getAppTempDir(), { log: (level, message) => logger[level](message) }))
    .catch((error) => logger.warn('Could not sweep scan-cleanup scratch directories at startup', { error: String(error) }));

let disposePromise: Promise<void> | null = null;

export function disposeScanCleanupMainBindings(): Promise<void> {
    disposePromise ??= (async () => {
        try {
            await pageInputsService.dispose();
            await detectionService.dispose();
        } finally {
            await shutdownScanCleanupEngineClient();
        }
    })();
    return disposePromise;
}

const featureBindings = {
    getPreviewPageFacts: (context, request) => pageInputsService.getPreviewPageFacts(context, request),
    readPreviewSourcePlane: (context, request) => pageInputsService.readPreviewSourcePlane(context, request),
    resolvePlacementAnchorCalibration: (context, request) => detectionService.resolvePlacementAnchorCalibration(context.sender, request),
    detectAll: (context, request) => detectionService.detectAll(context.sender, request),
    cancelDetection: (context, jobId, owner) => detectionService.cancelDetection(context.sender, jobId, owner),
    getDetectionJobState: (context, jobId, owner) => detectionService.getDetectionJobState(context.sender, jobId, owner),
    subscribeDetectionJob: (context, jobId, owner) => detectionService.subscribeDetectionJob(context.sender, jobId, owner),
    start: (context, request) => service.start(context.sender, request),
    cancel: (context, jobId, owner) => service.cancel(context.sender, jobId, owner),
    getJobState: (context, jobId, owner) => service.getState(context.sender, jobId, owner),
    subscribeJob: (context, jobId, owner) => service.subscribe(context.sender, jobId, owner),
    reconnectJob: (context, jobId, owner) => service.subscribe(context.sender, jobId, owner),
    pruneGeneratedOutputs: () => service.pruneGeneratedOutputs(),
    getSettings: (_context, request) => settingsStore.get(request),
    updateSettings: (_context, request) => settingsStore.update(request),
    getPendingCompletedOutputs: async (context) => [...(await service.getPendingCompletedOutputs(context.sender))],
    acknowledgeCompletedOutputs: (outputPaths) => service.acknowledgeCompletedOutputs(outputPaths),
} satisfies TFeatureMainBindings<typeof SCAN_CLEANUP_PLATFORM_FEATURE, IpcMainInvokeEvent>;

export const scanCleanupMainBindings = Object.assign(featureBindings, { disposeScanCleanupMainBindings });
