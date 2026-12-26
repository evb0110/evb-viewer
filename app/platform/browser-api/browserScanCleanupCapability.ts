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
import type { IEngineHold } from '@contracts/engine';
import { createScanSession } from '@document-store/scanSession';
import { requireDocumentRevisionToken } from '@contracts/documentRevision';
import { parseDocumentRef } from '@contracts/documentRef';
import { createBrowserDocumentRef } from '@app/platform/browser/browserDocumentRefs';
import { browserDocumentStore, getBrowserDocumentFileName } from '@app/platform/browserDocumentStore';
import { formatScanCleanupOutputName } from '@evb/scan-cleanup/core/formatScanCleanupOutputName';
import { onBrowserWorkingCopyClose } from '@app/platform/browser-api/browserWorkingCopyClose';
import { runBrowserEngine } from './runBrowserEngine';
import {
    adoptScanCleanupDocumentKey,
    loadScanCleanupDocumentEntry,
    loadScanCleanupPreferences,
    saveScanCleanupDocumentPreferences,
    saveScanCleanupPreferences,
    saveScanCleanupPreferencesPatch,
} from '@app/utils/browserScanCleanupPreferences';

export function getBrowserScanCleanupSupport(): IScanCleanupSupport {
    const engine = typeof Worker !== 'undefined' && typeof WebAssembly !== 'undefined';
    return { preview: engine, detection: engine, conversion: engine, calibration: engine };
}
const settingsListeners = new Set<Parameters<IScanCleanupCapability['onSettingsChanged']>[0]>();
/** The finished conversions their host still keeps, by output, until the session publishes or releases them. */
const holds = new WeakMap<Blob, { hold: IEngineHold; stored?: string }>();
const session = createScanSession<Blob>({
    async withInput(request, signal, use) {
        const token = requireDocumentRevisionToken(request.documentRevision);
        const { blob, instance, byteRevision } = await browserDocumentStore.readableRevision(request.sourcePdfPath, { token });
        signal.throwIfAborted();
        const result = await use(blob);
        await browserDocumentStore.assertDocumentRevisionCurrent(request.sourcePdfPath, token, {
            strict: true,
            expectedInstance: instance,
            ...(byteRevision === undefined ? {} : { expectedByteRevision: byteRevision }),
        });
        return result;
    },
    async run(job, inputs, signal, onProgress) {
        const { output, report, hold } = await runBrowserEngine(job, inputs, { signal, onProgress, hold: job.kind === 'scan-convert' });
        if (output && hold) {
            holds.set(output, { hold });
        }
        return { output, report };
    },
    async read(file, start, end) {
        return new Uint8Array(await file.slice(start, end).arrayBuffer());
    },
    async release(output, failed) {
        const held = holds.get(output);
        if (held) {
            await (failed ? held.hold.keep() : held.hold.release(held.stored ? { stored: held.stored } : 'discard'));
        }
    },
    async reserve(request) {
        return createBrowserDocumentRef(
            formatScanCleanupOutputName(
                getBrowserDocumentFileName(request.sourcePdfPath).replace(/\.[^.]+$/u, ''),
                !!(request.sourcePageNumbers || request.sourcePageRange),
            ),
        );
    },
    async publish(output, path) {
        const ref = parseDocumentRef(path);
        if (!ref) {
            throw new Error('Invalid scan document reference');
        }
        await browserDocumentStore.createStoredDocument(getBrowserDocumentFileName(ref), output, {
            mimeType: 'application/pdf',
            saveKind: 'pdf',
            kind: 'output',
            retention: 'transient',
            ref,
            memoryFallback: false,
            unsaved: true,
        });
        const held = holds.get(output);
        if (held) {
            held.stored = ref;
        }
    },
});
onBrowserWorkingCopyClose(async (ref) => session.close(ref));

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
    ...session.api,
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
    onSettingsChanged(listener) {
        settingsListeners.add(listener);
        return () => {
            settingsListeners.delete(listener);
        };
    },
};
