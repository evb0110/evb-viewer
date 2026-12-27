import { app, BrowserWindow } from 'electron';
import { join } from 'node:path';
import type { IpcMainInvokeEvent } from 'electron';
import { SCAN_CLEANUP_PLATFORM_FEATURE, type IScanCleanupEventMap } from '@contracts/scan-cleanup/scanCleanupPlatformFeature';
import type { TFeatureMainBindings } from '@contracts/platformFeature';
import { SCAN_CLEANUP_SETTINGS_FILE_NAME, type IScanCleanupSettingsChange } from '@contracts/scan-cleanup/scanCleanupSettings';
import { open, rm, rename, mkdtemp } from 'node:fs/promises';
import { dirname } from 'node:path';
import type { WebContents } from 'electron';
import { createScanSession } from '@document-store/scanSession';
import { requireDocumentRevisionToken } from '@contracts/documentRevision';
import { runDesktopEngine } from '@electron/engine';
import {
    assertWorkingCopyRevisionCurrent,
    getWorkingCopyBackingEntry,
    isWorkingCopyOriginalPathRegistered,
    isPinnedDocumentRevisionRef,
    onOpenDocumentClosed,
    runWithWorkingCopyReadBacking,
} from '@electron/file-access/documentStore';
import { allowOpenPath } from '@electron/file-access/openPathCapabilities';
import {
    createScanCleanupGeneratedOutputPath,
    getScanCleanupOutputRoot,
    getPendingScanCleanupCompletedOutputs,
    acknowledgeScanCleanupCompletedOutputs,
    recordScanCleanupCompletedOutput,
    pruneScanCleanupGeneratedOutputs,
} from '@electron/features/scan-cleanup/public/generatedOutputs';
import { createCompletedOutputClaims } from '@electron/features/scan-cleanup/completedOutputClaims';
import { createScanCleanupSettingsStore } from '@electron/features/scan-cleanup/createScanCleanupSettingsStore';

import { getAppTempDir } from '@electron/utils/appTempDir';
import { createLogger } from '@electron/utils/createLogger';
import { withResumableEngineScratch } from '@electron/utils/engineCheckpoints';
import { sendPlatformEvent } from '@electron/utils/sendPlatformEvent';

const settingsStore = createScanCleanupSettingsStore({
    filePath: join(app.getPath('userData'), SCAN_CLEANUP_SETTINGS_FILE_NAME),
    onSettingsChanged: broadcastGlobalPreferences,
});
const completedOutputClaims = createCompletedOutputClaims();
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

function createSession(sender: WebContents) {
    const session = createScanSession<string>({
        async withInput(request, signal, use) {
            const ref = request.sourcePdfPath;
            const pinned = isPinnedDocumentRevisionRef(ref, sender.id);
            const current = async () => {
                signal.throwIfAborted();
                if (pinned) {
                    if (!isPinnedDocumentRevisionRef(ref, sender.id)) {
                        throw new Error('Scan input released');
                    }
                } else {
                    await assertWorkingCopyRevisionCurrent(ref, requireDocumentRevisionToken(request.documentRevision), sender.id);
                }
            };
            await current();
            return runWithWorkingCopyReadBacking(
                ref,
                async (input, unchanged) => {
                    const result = await use(input);
                    await current();
                    await unchanged();
                    return result;
                },
                { ownerWebContentsId: sender.id },
            );
        },
        async run(job, inputs, signal, onProgress) {
            if (job.kind === 'scan-convert' && job.options.calibrate === true) {
                const result = await runDesktopEngine(job, inputs, { signal, onProgress });
                return { output: null, report: result.report };
            }
            const resumable = job.kind === 'scan-detect' || (job.kind === 'scan-convert' && job.options.preview === undefined);
            // reserve() creates the output root. Stage final exports on the
            // same volume for atomic publication after the revision check.
            const root = job.kind === 'scan-convert' && job.options.preview === undefined ? getScanCleanupOutputRoot() : getAppTempDir();
            const dir = await mkdtemp(join(root, 'scan-job-'));
            try {
                const outputPath = join(dir, 'result');
                const execute = (scratch?: string) =>
                    runDesktopEngine(job, inputs, {
                        outputPath,
                        ...(scratch ? { scratch } : {}),
                        signal,
                        onProgress,
                    });
                const result = resumable ? await withResumableEngineScratch(job, inputs, execute, { signal }) : await execute();
                if (result.output !== outputPath) {
                    throw new Error('Scan job did not publish its output');
                }
                return result;
            } catch (error) {
                await rm(dir, { recursive: true, force: true });
                throw error;
            }
        },
        async read(path, start, end) {
            const file = await open(path, 'r');
            try {
                const data = new Uint8Array(end - start);
                let offset = 0;
                while (offset < data.length) {
                    const { bytesRead } = await file.read(data, offset, data.length - offset, start + offset);
                    if (!bytesRead) {
                        throw new Error('Truncated scan record');
                    }
                    offset += bytesRead;
                }
                return data;
            } finally {
                await file.close();
            }
        },
        release: (path) => rm(dirname(path), { recursive: true, force: true }),
        async reserve(request) {
            const entry = getWorkingCopyBackingEntry(request.sourcePdfPath, sender.id);
            if (!entry && !isPinnedDocumentRevisionRef(request.sourcePdfPath, sender.id)) {
                throw new Error('Unknown scan source');
            }
            return createScanCleanupGeneratedOutputPath(
                entry?.originalPath ?? request.sourcePdfPath,
                !!(request.sourcePageNumbers || request.sourcePageRange),
            );
        },
        async publish(output, path) {
            await rename(output, path);
            // This window opens its own result, so no other window may take it from the journal first.
            // One that closed during the rename has released its claims already; its result stays claimable.
            if (!sender.isDestroyed()) {
                allowOpenPath(path, sender);
                completedOutputClaims.claim(path, sender.id);
            }
            await recordScanCleanupCompletedOutput(path).catch((error: unknown) => logger.warn('Could not journal completed scan', error));
        },
    });
    const channels = SCAN_CLEANUP_PLATFORM_FEATURE.eventChannels;
    const send = <K extends keyof IScanCleanupEventMap & string>(channel: K, payload: IScanCleanupEventMap[K]) =>
        !sender.isDestroyed() &&
        sendPlatformEvent<IScanCleanupEventMap, K>(BrowserWindow.fromWebContents(sender), channel, payload, (error) =>
            logger.debug('Scan event failed', error),
        );
    session.api.onDetectionJobState((state) => send(channels.onDetectionJobState, state));
    session.api.onJobState((state) => send(channels.onJobState, state));
    session.api.onPreviewRaw((raw) => send(channels.onPreviewRaw, raw));
    return session;
}
const sessions = new Map<number, ReturnType<typeof createSession>>();
const unsubscribeDocumentClose = onOpenDocumentClosed(({ ref }) => {
    for (const session of sessions.values()) {
        session.close(ref);
    }
});
function api({ sender }: Pick<IpcMainInvokeEvent, 'sender'>) {
    let session = sessions.get(sender.id);
    if (!session) {
        session = createSession(sender);
        const id = sender.id;
        sessions.set(id, session);
        sender.once('destroyed', () => {
            session?.close();
            completedOutputClaims.release(id);
            sessions.delete(id);
        });
    }
    return session.api;
}
export async function disposeScanCleanupMainBindings() {
    unsubscribeDocumentClose();
    for (const session of sessions.values()) {
        session.close();
    }
    sessions.clear();
}
const featureBindings = {
    preview: (context, request) => api(context).preview(request),
    cancelPreview: (context, request) => api(context).cancelPreview(request),
    resolvePlacementAnchorCalibration: (context, request) => api(context).resolvePlacementAnchorCalibration(request),
    detectAll: (context, request) => api(context).detectAll(request),
    start: (context, request) => api(context).start(request),
    cancelDetection: (context, jobId, owner) => api(context).cancelDetection(jobId, owner),
    getDetectionJobState: (context, jobId, owner) => api(context).getDetectionJobState(jobId, owner),
    subscribeDetectionJob: (context, jobId, owner) => api(context).subscribeDetectionJob(jobId, owner),
    cancel: (context, jobId, owner) => api(context).cancel(jobId, owner),
    getJobState: (context, jobId, owner) => api(context).getJobState(jobId, owner),
    subscribeJob: (context, jobId, owner) => api(context).subscribeJob(jobId, owner),
    reconnectJob: (context, jobId, owner) => api(context).reconnectJob(jobId, owner),
    pruneGeneratedOutputs: () => pruneScanCleanupGeneratedOutputs({ isOutputLive: isWorkingCopyOriginalPathRegistered }),
    getPendingCompletedOutputs: async (context) => {
        const { sender } = context;
        const pending = await getPendingScanCleanupCompletedOutputs();
        if (sender.isDestroyed()) {
            return [];
        }
        // The session releases this window's claims when it closes.
        api(context);
        const paths = pending.filter((path) => completedOutputClaims.claim(path, sender.id));
        for (const path of paths) {
            allowOpenPath(path, sender);
        }
        return paths;
    },
    acknowledgeCompletedOutputs: (paths) => acknowledgeScanCleanupCompletedOutputs(paths),
    getSettings: (_context, request) => settingsStore.get(request),
    updateSettings: (_context, request) => settingsStore.update(request),
} satisfies TFeatureMainBindings<typeof SCAN_CLEANUP_PLATFORM_FEATURE, IpcMainInvokeEvent>;

export const scanCleanupMainBindings = Object.assign(featureBindings, { disposeScanCleanupMainBindings });
