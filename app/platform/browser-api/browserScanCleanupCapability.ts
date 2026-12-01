import {isAbortError} from '@contracts/isAbortError';
import type {
    IScanCleanupCapability,
    IScanCleanupPreviewRequest,
    IScanCleanupRawPreviewEvent,
    TScanCleanupPreviewWireResult,
} from '@contracts/scan-cleanup/electronApiScanCleanup';
import type {IScanCleanupSupport} from '@contracts/scan-cleanup/scanCleanupPlatformFeature';
import type {TRequestId} from '@contracts/shared';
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
import {canUseBrowserPdfCombineWorker} from '@app/platform/browser-api/browserPdfCombineWorkerClient';
import {createBrowserScanCleanupConversionOwner} from '@app/platform/browser-api/createBrowserScanCleanupConversionOwner';
import {
    borrowBrowserScanCleanupSource,
    scanCleanupSourceKey,
    type TBrowserScanCleanupSourceBorrow,
} from '@app/platform/browser-api/browserScanCleanupSources';
import {awaitWithAbort} from '@app/utils/asyncHelpers';
import {createBrowserScanCleanupDetectionOwner} from '@app/platform/browser-api/createBrowserScanCleanupDetectionOwner';
import {browserScanCleanupRasterCache} from '@app/platform/browser-api/browserScanCleanupRasterCache';
import {onBrowserWorkingCopyClose} from '@app/platform/browser-api/browserWorkingCopyClose';
import {
    adoptScanCleanupDocumentKey,
    loadScanCleanupDocumentEntry,
    loadScanCleanupPreferences,
    saveScanCleanupDocumentPreferences,
    saveScanCleanupPreferences,
    saveScanCleanupPreferencesPatch,
} from '@app/utils/browserScanCleanupPreferences';
import type {IBrowserScanCleanupPreviewBase, IBrowserScanCleanupPreviewRendering} from '@app/platform/browser-api/browserScanCleanupJob';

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

type TPreviewResult = Extract<TScanCleanupPreviewWireResult, {pageMetadata: unknown}>;

/** One piece of preview work this capability owns, and how to retire it. */
interface IPreviewWork {
    /** The `basePreviewId` a base this work renders is named by. */
    id: string;
    identity: string;
    ownerId: string;
    ref: string;
    revision: string;
    pageNumber: number;
    controller: AbortController;
    promise: Promise<IBrowserScanCleanupPreviewRendering>;
}

interface IRetainedBase {
    id: string;
    /** The planned base request a detail replays with its own viewport. */
    request: IScanCleanupPreviewRequest;
    ownerId: string;
    ref: string;
    revision: string;
    pageNumber: number;
    value: IBrowserScanCleanupPreviewBase;
}

const previewRawListeners = new Set<(event: IScanCleanupRawPreviewEvent) => void>();
const settingsListeners = new Set<Parameters<IScanCleanupCapability['onSettingsChanged']>[0]>();

// The capability is the one owner of preview work in this window: one base
// render, one detail render over it, and the last base a detail can refine.
let base: IPreviewWork | null = null;
let detail: IPreviewWork | null = null;
let retainedBase: IRetainedBase | null = null;
// The source revision previews read, kept between pages until another
// revision is previewed or the preview releases it.
let previewSource: TBrowserScanCleanupSourceBorrow | null = null;

// Preview requests and cancellations claim the preview slot in the order
// they arrive, even when a request first reads its page plan from detection.
// The chain covers only the claim, never the render.
let previewAdmission: Promise<unknown> = Promise.resolve();
function admitPreview<T>(claim: () => Promise<T> | T): Promise<T> {
    const claimed = previewAdmission.then(claim);
    previewAdmission = claimed.then(
        () => undefined,
        () => undefined,
    );
    return claimed;
}

const detection = createBrowserScanCleanupDetectionOwner();
const conversion = createBrowserScanCleanupConversionOwner(detection);
// A closed document ends its detection and releases what its previews hold:
// their work, the base a detail would refine, and its source snapshot.
onBrowserWorkingCopyClose(async (ref) => {
    browserScanCleanupRasterCache.invalidateByRef(ref);
    detection.closeSource(ref);
    conversion.closeSource(ref);
    const retiring = await admitPreview(() => {
        const claimed = [base, detail].filter((work) => work !== null && work.ref === ref);
        if (base?.ref === ref) {
            base = null;
        }
        if (detail?.ref === ref) {
            detail = null;
        }
        if (retainedBase?.ref === ref) {
            retainedBase = null;
        }
        if (previewSource?.ref === ref) {
            previewSource.release();
            previewSource = null;
        }
        return claimed;
    });
    await Promise.all(retiring.map(retire));
});

/** What makes two base previews the same picture; a detail adds only its viewport. */
function baseIdentity(request: IScanCleanupPreviewRequest) {
    const {requestId: _requestId, visible: _visible, detail: _detail, ...identity} = request;
    return JSON.stringify(identity);
}

async function retire(work: IPreviewWork | null) {
    if (work === null) {
        return;
    }
    work.controller.abort(new DOMException('Scan cleanup preview was superseded.', 'AbortError'));
    await work.promise.catch(() => undefined);
}

function startWork(
    request: IScanCleanupPreviewRequest,
    identity: string,
    run: (signal: AbortSignal) => Promise<IBrowserScanCleanupPreviewRendering>,
): IPreviewWork {
    const controller = new AbortController();
    return {
        id: crypto.randomUUID(),
        identity,
        ownerId: request.ownerId,
        ref: request.sourcePdfPath,
        revision: request.documentRevision,
        pageNumber: request.pageNumber,
        controller,
        promise: run(controller.signal),
    };
}

async function renderPreview(request: IScanCleanupPreviewRequest, signal: AbortSignal, detailBase: IBrowserScanCleanupPreviewBase | null) {
    const {renderBrowserScanCleanupWorkspacePreview} = await import('@app/platform/browser-api/browserScanCleanupJob');
    signal.throwIfAborted();
    const {sourcePdfPath: ref, documentRevision: revision} = request;
    // The window keeps the revision open; each render borrows it as well.
    if (previewSource?.key !== scanCleanupSourceKey(ref, revision) || previewSource.stale) {
        previewSource?.release();
        previewSource = borrowBrowserScanCleanupSource(ref, revision);
    }
    const borrow = borrowBrowserScanCleanupSource(ref, revision);
    return awaitWithAbort(borrow.opened, signal)
        .then((opened) => {
            signal.throwIfAborted();
            return renderBrowserScanCleanupWorkspacePreview({
                request,
                source: opened,
                signal,
                base: detailBase,
                emitRaw: (event) => {
                    if (signal.aborted) {
                        return;
                    }
                    for (const listener of [...previewRawListeners]) {
                        listener(event);
                    }
                },
            });
        })
        .finally(() => borrow.release());
}

function settled(work: IPreviewWork, requestId: TRequestId): Promise<TScanCleanupPreviewWireResult> {
    return work.promise.then(
        (rendering) => ({
            ...(rendering.result as TPreviewResult),
            requestId,
            ...(rendering.base === null ? {} : {basePreviewId: work.id}),
        }),
        (error: unknown) => {
            if (work.controller.signal.aborted || isAbortError(error)) {
                return {canceled: true as const};
            }
            throw error;
        },
    );
}

async function previewBase(request: IScanCleanupPreviewRequest, identity: string): Promise<TScanCleanupPreviewWireResult> {
    if (base?.identity === identity && !base.controller.signal.aborted) {
        // The same picture is already being rendered; both callers share it.
        return settled(base, request.requestId);
    }
    // The newest request owns the slot from the moment it arrives, so a later
    // request or a cancel retires it even while it waits for older work to end.
    const previousBase = base;
    const previousDetail = detail;
    const work = startWork(request, identity, async (signal) => {
        await Promise.all([retire(previousBase), retire(previousDetail)]);
        signal.throwIfAborted();
        return renderPreview(request, signal, null);
    });
    base = work;
    detail = null;
    void work.promise
        .then(
            (rendering) => {
                if (base !== work || rendering.base === null) {
                    return;
                }
                retainedBase = {
                    id: work.id,
                    request,
                    ownerId: request.ownerId,
                    ref: request.sourcePdfPath,
                    revision: request.documentRevision,
                    pageNumber: request.pageNumber,
                    value: rendering.base,
                };
            },
            () => undefined,
        )
        .finally(() => {
            if (base === work) {
                base = null;
            }
        });
    return settled(work, request.requestId);
}

/** A detail refines the retained base it names, replaying that base's planned request. */
function previewDetail(
    request: IScanCleanupPreviewRequest,
    viewport: NonNullable<IScanCleanupPreviewRequest['detail']>,
): Promise<TScanCleanupPreviewWireResult> {
    const retained = retainedBase;
    if (
        retained?.id !== viewport.basePreviewId ||
        retained.ownerId !== request.ownerId ||
        retained.ref !== request.sourcePdfPath ||
        retained.revision !== request.documentRevision ||
        retained.pageNumber !== request.pageNumber ||
        (viewport.outputMode !== 'mixed' && retained.value.outputMode !== viewport.outputMode)
    ) {
        return Promise.resolve({canceled: true, staleBase: true});
    }
    const previousDetail = detail;
    const work = startWork(request, retained.id, async (signal) => {
        await retire(previousDetail);
        signal.throwIfAborted();
        return renderPreview({...retained.request, requestId: request.requestId, detail: viewport}, signal, retained.value);
    });
    detail = work;
    void work.promise
        .finally(() => {
            if (detail === work) {
                detail = null;
            }
        })
        .catch(() => undefined);
    return settled(work, request.requestId);
}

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
            ...(requestId === undefined ? {} : {requestId}),
        });
    }
}

export const browserScanCleanupCapability: IScanCleanupCapability = {
    getSupport: getBrowserScanCleanupSupport,
    preview(request) {
        // The browser declines speculative neighbour previews: they would
        // occupy the one engine the visible page needs. A visible base or a
        // detail over it is the only work admitted.
        if (request.visible !== true && request.detail === undefined) {
            return Promise.resolve({canceled: true});
        }
        return admitPreview(async () => {
            if (request.detail !== undefined) {
                return {settled: previewDetail(request, request.detail)};
            }
            const planned = await detection.resolvePreviewPagePlan(request);
            return {settled: previewBase(planned, baseIdentity(planned))};
        }).then(({settled}) => settled);
    },
    resolvePlacementAnchorCalibration: (request) => detection.resolvePlacementAnchorCalibration(request),
    async cancelPreview(request) {
        const retiring = await admitPreview(() => {
            // A navigation keeps the work for the pages it still shows, as the
            // desktop owner does, so a visible page rescheduled while it renders
            // joins its running render instead of starting a second one.
            const retires = (work: IPreviewWork | IRetainedBase | null) =>
                work !== null &&
                work.ownerId === request.ownerId &&
                work.ref === request.sourcePdfPath &&
                (request.invalidateRawCache === true ||
                    work.revision !== request.documentRevision ||
                    !(request.retainPages ?? []).some((page) => page === work.pageNumber));
            const claimed = [base, detail].filter(retires);
            if (retires(base)) {
                base = null;
            }
            if (retires(detail)) {
                detail = null;
            }
            if (retires(retainedBase)) {
                retainedBase = null;
            }
            return claimed;
        });
        await Promise.all(retiring.map(retire));
        if (request.invalidateRawCache === true) {
            browserScanCleanupRasterCache.invalidateByRef(request.sourcePdfPath);
        }
        if (request.invalidateRawCache === true && base === null && detail === null) {
            previewSource?.release();
            previewSource = null;
        }
        return retiring.length > 0;
    },
    detectAll: (request) => detection.detectAll(request),
    cancelDetection: (jobId, owner) => detection.cancelDetection(jobId, owner),
    getDetectionJobState: (jobId, owner) => detection.getDetectionJobState(jobId, owner),
    subscribeDetectionJob: (jobId, owner) => detection.subscribeDetectionJob(jobId, owner),
    start(request) {
        // Retire any in-flight preview for this document and terminate its draining
        // worker so a conversion never stalls behind a retiring preview slot.
        void admitPreview(() => {
            const claimed = [base, detail].filter((work) => work !== null && work.ref === request.sourcePdfPath);
            if (base?.ref === request.sourcePdfPath) {
                base = null;
            }
            if (detail?.ref === request.sourcePdfPath) {
                detail = null;
            }
            return claimed;
        }).then(async (retiring) => {
            await Promise.all(retiring.map(retire));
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
    onPreviewRaw(listener) {
        previewRawListeners.add(listener);
        return () => {
            previewRawListeners.delete(listener);
        };
    },
    onJobState: (listener) => conversion.onJobState(listener),
    onDetectionJobState: (listener) => detection.onDetectionJobState(listener),
    onSettingsChanged(listener) {
        settingsListeners.add(listener);
        return () => {
            settingsListeners.delete(listener);
        };
    },
};
