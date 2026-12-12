import type { IScanCleanupCapability } from '@contracts/scan-cleanup/electronApiScanCleanup';
import type { IScanCleanupSupport } from '@contracts/scan-cleanup/scanCleanupPlatformFeature';
import type { TRequestId } from '@contracts/shared';
import {
    createDefaultScanCleanupSettingsFile,
    isScanCleanupSourceSha256,
    type IScanCleanupGlobalPreferences,
    type IScanCleanupSettingsFile,
    type IScanCleanupSettingsReadRequest,
} from '@contracts/scan-cleanup/scanCleanupSettings';
import {
    canUseBrowserScanCleanupWorker,
    resetDrainingBrowserScanCleanupWorkers,
} from '@app/platform/browser-api/browserScanCleanupWorkerClient';
import { canUseBrowserPdfCombineWorker } from '@app/platform/browser-api/browserPdfCombineWorkerClient';
import { createBrowserScanCleanupConversionOwner } from '@app/platform/browser-api/createBrowserScanCleanupConversionOwner';
import {
    borrowBrowserScanCleanupSource,
    scanCleanupSourceKey,
    type TBrowserScanCleanupSourceBorrow,
} from '@app/platform/browser-api/browserScanCleanupSources';
import { resolveBrowserPreviewPageInput } from '@app/platform/browser-api/browserScanCleanupJob';
import { awaitWithAbort } from '@app/utils/asyncHelpers';
import { createBrowserScanCleanupDetectionOwner } from '@app/platform/browser-api/createBrowserScanCleanupDetectionOwner';
import { browserScanCleanupRasterCache } from '@app/platform/browser-api/browserScanCleanupRasterCache';
import { onBrowserWorkingCopyClose } from '@app/platform/browser-api/browserWorkingCopyClose';
import { createScanCleanupRendererPreview } from '@app/platform/browser-api/createScanCleanupRendererPreview';
import {
    adoptScanCleanupDocumentKey,
    loadScanCleanupDocumentEntry,
    loadScanCleanupPreferences,
    saveScanCleanupDocumentPreferences,
    saveScanCleanupPreferences,
    saveScanCleanupPreferencesPatch,
} from '@app/utils/browserScanCleanupPreferences';

/**
 * What the browser can run: the operations whose methods are implemented
 * here, on a runtime that can host the cleanup engine in a worker.
 */
export function getBrowserScanCleanupSupport(): IScanCleanupSupport {
    const engine = canUseBrowserScanCleanupWorker();
    return {
        preview: engine,
        detection: engine,
        calibration: engine,
        conversion: engine && canUseBrowserPdfCombineWorker(),
    };
}

const settingsListeners = new Set<Parameters<IScanCleanupCapability['onSettingsChanged']>[0]>();

// The source revision previews read, kept between pages until another
// revision is previewed or the preview releases it.
let previewSource: TBrowserScanCleanupSourceBorrow | null = null;

const detection = createBrowserScanCleanupDetectionOwner();
const conversion = createBrowserScanCleanupConversionOwner(detection);

const rendererPreview = createScanCleanupRendererPreview({
    prepareRequest: (request) => detection.resolvePreviewPagePlan(request),
    async openPage(request, signal) {
        signal.throwIfAborted();
        const { sourcePdfPath: ref, documentRevision: revision } = request;
        if (previewSource?.key !== scanCleanupSourceKey(ref, revision) || previewSource.stale) {
            previewSource?.release();
            previewSource = borrowBrowserScanCleanupSource(ref, revision);
        }
        const borrow = borrowBrowserScanCleanupSource(ref, revision);
        const detectionLease = detection.leasePreviewResultStore(request);
        try {
            const opened = await awaitWithAbort(borrow.opened, signal);
            signal.throwIfAborted();
            const pageInput = await resolveBrowserPreviewPageInput(request, opened, detectionLease?.store, signal);
            signal.throwIfAborted();
            return {
                plannedRequest: request,
                pageInput,
                release() {
                    detectionLease?.release();
                    borrow.release();
                },
            };
        } catch (error) {
            detectionLease?.release();
            borrow.release();
            throw error;
        }
    },
    onInvalidateRef(ref) {
        browserScanCleanupRasterCache.invalidateByRef(ref);
        if (previewSource?.ref === ref) {
            previewSource.release();
            previewSource = null;
        }
    },
});

// A closed document ends its detection and releases what its previews hold:
// their work, the base a detail would refine, and its source snapshot.
onBrowserWorkingCopyClose(async (ref) => {
    browserScanCleanupRasterCache.invalidateByRef(ref);
    detection.closeSource(ref);
    conversion.closeSource(ref);
    await rendererPreview.retireByRef(ref, true);
});

async function readSettings(request: IScanCleanupSettingsReadRequest = {}): Promise<IScanCleanupSettingsFile> {
    const file = createDefaultScanCleanupSettingsFile();
    file.settings = loadScanCleanupPreferences();
    const documentKey = await adoptScanCleanupDocumentKey(request.sourceSha256, request.legacyDocumentKey);
    const entry = documentKey === null ? undefined : loadScanCleanupDocumentEntry(documentKey);
    if (entry !== undefined && isScanCleanupSourceSha256(request.sourceSha256)) {
        file.documentOverrides[request.sourceSha256.toLowerCase()] = entry;
    }
    return file;
}

function announceSettings(settings: IScanCleanupGlobalPreferences, requestId: TRequestId | undefined) {
    for (const listener of [...settingsListeners]) {
        listener({
            settings,
            ...(requestId === undefined ? {} : { requestId }),
        });
    }
}

export const browserScanCleanupCapability: IScanCleanupCapability = {
    getSupport: getBrowserScanCleanupSupport,
    preview: (request) => rendererPreview.preview(request),
    resolvePlacementAnchorCalibration: (request) => detection.resolvePlacementAnchorCalibration(request),
    cancelPreview: (request) => rendererPreview.cancelPreview(request),
    detectAll: (request) => detection.detectAll(request),
    cancelDetection: (jobId, owner) => detection.cancelDetection(jobId, owner),
    getDetectionJobState: (jobId, owner) => detection.getDetectionJobState(jobId, owner),
    subscribeDetectionJob: (jobId, owner) => detection.subscribeDetectionJob(jobId, owner),
    start(request) {
        // Retire any in-flight preview for this document and terminate its draining
        // worker so a conversion never stalls behind a retiring preview slot.
        void rendererPreview.retireByRef(request.sourcePdfPath, false).then(() => {
            resetDrainingBrowserScanCleanupWorkers();
        });
        return conversion.start(request);
    },
    cancel: (jobId, owner) => conversion.cancel(jobId, owner),
    getJobState: (jobId, owner) => conversion.getJobState(jobId, owner),
    subscribeJob: (jobId, owner) => conversion.getJobState(jobId, owner),
    reconnectJob: (jobId, owner) => conversion.getJobState(jobId, owner),
    pruneGeneratedOutputs() {
        return Promise.resolve(0);
    },
    getPendingCompletedOutputs() {
        return Promise.resolve([]);
    },
    acknowledgeCompletedOutputs() {
        return Promise.resolve();
    },
    getSettings: readSettings,
    async updateSettings(request) {
        if (request.settings !== undefined && request.settingsPatch !== undefined) {
            throw new Error('Scan-cleanup settings and settingsPatch cannot be supplied together');
        }
        let settings: IScanCleanupGlobalPreferences | null = null;
        if (request.settings !== undefined) {
            settings = await saveScanCleanupPreferences(request.settings);
        }
        if (request.settingsPatch !== undefined) {
            settings = await saveScanCleanupPreferencesPatch(request.settingsPatch);
        }
        if (request.document !== undefined) {
            await saveScanCleanupDocumentPreferences(
                await adoptScanCleanupDocumentKey(request.document.sourceSha256, request.document.legacyDocumentKey),
                request.document.patch,
            );
        }
        if (settings !== null) {
            announceSettings(settings, request.requestId);
        }
        return readSettings(request.document);
    },
    onPreviewRaw: (listener) => rendererPreview.onPreviewRaw(listener),
    onJobState: (listener) => conversion.onJobState(listener),
    onDetectionJobState: (listener) => detection.onDetectionJobState(listener),
    onSettingsChanged(listener) {
        settingsListeners.add(listener);
        return () => {
            settingsListeners.delete(listener);
        };
    },
};
