// Shared UI lifecycle for one renderer. Job inputs and output artifacts stay
// on their owning host. Only the requested record ranges cross this boundary.
import type {
    IScanCleanupCapability,
    IScanCleanupDetectionRequest,
    IScanCleanupDetectionResult,
    IScanCleanupOwnerContext,
    IScanCleanupPreviewRequest,
    IScanCleanupStartRequest,
    TScanCleanupDetectionJobState,
    TScanCleanupJobState,
    TScanCleanupProgress,
} from '@contracts/scan-cleanup/electronApiScanCleanup';
import {
    SCAN_CLEANUP_PLACEMENT_ANCHOR_SUMMARY_SCHEMA,
    type IScanCleanupPlacementAnchorSummary,
} from '@contracts/scan-cleanup/decodeScanCleanupPlacementAnchorSummary';
import { SCAN_CLEANUP_SUMMARY_SCHEMA } from '@contracts/scan-cleanup/ipc';
import { SCAN_CLEANUP_PLACEMENT_ANCHORS_SCHEMA } from '@contracts/scan-cleanup/ipcRequestCodecs';
import {
    createScanCleanupDetectionSignature,
    createScanCleanupMatchedSizeSignature,
    createScanCleanupPlacementAnchorCalibrationSignature,
} from '@contracts/scan-cleanup/createScanCleanupDetectionSignature';
import {
    SCAN_CLEANUP_MATCHED_SIZE_REVIEW_SCHEMA,
    type IScanCleanupMatchedSizeReview,
} from '@contracts/scan-cleanup/scanCleanupMatchedSizeReview';
import { selectScanCleanupPageReviewEvidence } from '@contracts/scan-cleanup/scanCleanupPageReviewEvidence';
import { createJobId } from '@contracts/shared';
import { createEpochMs } from '@contracts/timestamps';
import {
    SCAN_DETECTION_RECORD_SCHEMA,
    decodeNativeScanCleanupPreviewPageMetadataJson,
    decodeNativeScanCleanupPreviewOutputMetadataJson,
} from '@contracts/scan-cleanup/nativeArtifactCodecs';
import * as v from 'valibot';

type TRequest = IScanCleanupDetectionRequest;
type TProgress = (done: number, total: number) => void;
type TScanJob =
    | { kind: 'scan-detect'; options: { settings: TRequest['options'] } }
    | {
          kind: 'scan-convert';
          options: {
              settings: TRequest['options'];
              detection: boolean;
              calibrate?: boolean;
              review?: object;
              preview?: number;
              previewStage?: 'raw' | 'cleaned';
              pages?: number[];
              range?: [number, number];
          };
      };
interface IScanPort<T> {
    withInput<R>(request: TRequest, signal: AbortSignal, use: (input: T) => Promise<R>): Promise<R>;
    run(
        job: TScanJob,
        inputs: readonly T[],
        signal: AbortSignal,
        onProgress: TProgress,
    ): Promise<{
        output: T | null;
        report: {
            pageCount: number;
            summary?: unknown;
            preview?: unknown;
            placementAnchorSummary?: unknown;
            placementAnchors?: unknown;
            matchedSizeReview?: unknown;
        };
    }>;
    read(input: T, start: number, end: number): Promise<Uint8Array>;
    /** Ends a file. `failed`: a finished one could not be handed on, and a host that kept its own copy delivers that. */
    release(input: T, failed?: boolean): Promise<void>;
    reserve(request: IScanCleanupStartRequest): Promise<string>;
    publish(output: T, path: string): Promise<void>;
}
interface IState<S> {
    request: TRequest;
    controller: AbortController;
    state: S;
}
interface IRecords<T> {
    file: T;
    count: number;
    request: TRequest;
    calibration?: {
        signature: string;
        summary: IScanCleanupPlacementAnchorSummary;
    };
}
const rawObjectSchema = v.record(v.string(), v.unknown());
function parseCalibrationSummary(raw: unknown, request: TRequest): IScanCleanupPlacementAnchorSummary {
    const payload = v.parse(rawObjectSchema, raw);
    return v.parse(SCAN_CLEANUP_PLACEMENT_ANCHOR_SUMMARY_SCHEMA, {
        ...payload,
        identity: {
            documentRevision: request.documentRevision,
            detectionSignature: createScanCleanupDetectionSignature(request.options),
            calibrationSignature: createScanCleanupPlacementAnchorCalibrationSignature(request.options),
        },
    });
}
function parseMatchedSizeReview(raw: unknown, request: TRequest, settled: boolean): IScanCleanupMatchedSizeReview | undefined {
    if (raw === undefined || raw === null) {
        return undefined;
    }
    const payload = v.parse(rawObjectSchema, raw);
    return v.parse(SCAN_CLEANUP_MATCHED_SIZE_REVIEW_SCHEMA, {
        ...payload,
        settled,
        identity: {
            ownerId: request.ownerId,
            documentRevision: request.documentRevision,
            matchedSizeSignature: createScanCleanupMatchedSizeSignature(request.options),
        },
    });
}
const lengthSchema = v.pipe(v.number(), v.safeInteger(), v.minValue(1));
const nonNegativeLengthSchema = v.pipe(v.number(), v.safeInteger(), v.minValue(0));
const rawPreviewSchema = v.object({
    totalPages: lengthSchema,
    rawLength: lengthSchema,
    rawWidthPx: lengthSchema,
    rawHeightPx: lengthSchema,
});
const previewSchema = v.object({
    totalPages: lengthSchema,
    rawLength: nonNegativeLengthSchema,
    rawWidthPx: lengthSchema,
    rawHeightPx: lengthSchema,
    pageMetadata: v.pipe(
        v.unknown(),
        v.transform((value) => decodeNativeScanCleanupPreviewPageMetadataJson(JSON.stringify(value))),
    ),
    outputs: v.array(
        v.object({
            length: lengthSchema,
            metadata: v.pipe(
                v.unknown(),
                v.transform((value) => decodeNativeScanCleanupPreviewOutputMetadataJson(JSON.stringify(value))),
            ),
        }),
    ),
});
function owns(a: IScanCleanupOwnerContext, b: IScanCleanupOwnerContext) {
    return a.ownerId === b.ownerId && a.documentRevision === b.documentRevision;
}
function lifecycleKey(request: Pick<IScanCleanupOwnerContext, 'ownerId'> & { sourcePdfPath: string }) {
    return `${request.ownerId}\0${request.sourcePdfPath}`;
}
function progress(stage: TScanCleanupProgress['stage'], completedUnits = 0, totalUnits = 1): TScanCleanupProgress {
    return { stage, completedUnits, totalUnits, percent: totalUnits ? (100 * completedUnits) / totalUnits : 0 };
}
export function createScanSession<T>(port: IScanPort<T>) {
    const detections = new Map<string, IState<TScanCleanupDetectionJobState>>();
    const runs = new Map<string, IState<TScanCleanupJobState>>();
    const records = new Map<string, IRecords<T>>();
    const bases = new Map<string, IScanCleanupPreviewRequest>();
    const previews = new Map<string, { request: IScanCleanupPreviewRequest; controller: AbortController }>();
    const onDetection = new Set<Parameters<IScanCleanupCapability['onDetectionJobState']>[0]>();
    const onRun = new Set<Parameters<IScanCleanupCapability['onJobState']>[0]>();
    const onRaw = new Set<Parameters<IScanCleanupCapability['onPreviewRaw']>[0]>();
    function lookup(request: TRequest & { detectionResultStoreId?: string }) {
        const entry = records.get(request.detectionResultStoreId ?? '');
        return entry &&
            owns(entry.request, request) &&
            entry.request.sourcePdfPath === request.sourcePdfPath &&
            createScanCleanupDetectionSignature(entry.request.options) === createScanCleanupDetectionSignature(request.options)
            ? entry
            : undefined;
    }
    async function range(entry: IRecords<T>, first: number, end: number) {
        const bytes = await port.read(entry.file, first * 8, (end + 1) * 8);
        const index = new DataView(bytes.buffer, bytes.byteOffset, bytes.byteLength);
        const offset = (i: number) => Number(index.getBigUint64((i - first) * 8, true));
        const start = offset(first);
        if (!Number.isSafeInteger(start) || start < (entry.count + 1) * 8) {
            throw new Error('Invalid scan record table');
        }
        for (let i = first; i < end; i += 1) {
            const next = offset(i + 1);
            if (!Number.isSafeInteger(next) || next <= offset(i) || next - offset(i) > 32 * 1024 * 1024) {
                throw new Error('Invalid scan record length');
            }
        }
        const data = await port.read(entry.file, start, offset(end));
        const decoder = new TextDecoder();
        const results: IScanCleanupDetectionResult[] = [];
        for (let i = first; i < end; i += 1) {
            const record = v.parse(
                SCAN_DETECTION_RECORD_SCHEMA,
                JSON.parse(decoder.decode(data.subarray(offset(i) - start, offset(i + 1) - start))),
            );
            if (record.pageNumber !== i + 1) {
                throw new Error('Scan record page mismatch');
            }
            results.push(record);
        }
        return results;
    }
    async function executeReport(request: TRequest, job: TScanJob, entry: IRecords<T>, signal: AbortSignal) {
        return port.withInput(request, signal, async (input) => {
            signal.throwIfAborted();
            const { output, report } = await port.run(job, [input, entry.file], signal, () => {});
            if (output !== null) {
                await port.release(output);
            }
            signal.throwIfAborted();
            return report;
        });
    }
    function retireOwnedRecords(ownerId: string, sourcePdfPath: string, keepJobId: string) {
        for (const [id, existing] of records) {
            if (id !== keepJobId && existing.request.ownerId === ownerId && existing.request.sourcePdfPath === sourcePdfPath) {
                records.delete(id);
                detections.delete(id);
                void port.release(existing.file).catch((error: unknown) => console.error('Could not remove scan records', error));
            }
        }
    }
    async function execute(request: TRequest, job: TScanJob, entry: IRecords<T> | undefined, signal: AbortSignal, notify: TProgress) {
        let artifact: T | null = null;
        try {
            const result = await port.withInput(request, signal, async (input) => {
                signal.throwIfAborted();
                const { output, report } = await port.run(job, entry ? [input, entry.file] : [input], signal, notify);
                if (output === null) {
                    throw new Error('Missing scan output');
                }
                artifact = output;
                signal.throwIfAborted();
                return { file: output, report };
            });
            signal.throwIfAborted();
            return result;
        } catch (error) {
            if (artifact !== null) {
                await port.release(artifact, !signal.aborted);
            }
            throw error;
        }
    }
    function owned<S>(map: Map<string, IState<S>>, id: string, owner: IScanCleanupOwnerContext) {
        const entry = map.get(id);
        return entry && owns(entry.request, owner) ? entry : undefined;
    }
    function cancel(job: IState<TScanCleanupJobState | TScanCleanupDetectionJobState> | undefined) {
        if (!job || !['queued', 'running'].includes(job.state.status)) {
            return Promise.resolve(false);
        }
        job.controller.abort();
        return Promise.resolve(true);
    }
    function close(ref?: string) {
        for (const [id, base] of bases) {
            if (ref === undefined || base.sourcePdfPath === ref) {
                bases.delete(id);
            }
        }
        for (const map of [runs, detections, previews]) {
            for (const [key, job] of map) {
                if (ref === undefined || job.request.sourcePdfPath === ref) {
                    job.controller.abort();
                    map.delete(key);
                }
            }
        }
        for (const [id, entry] of records) {
            if (ref === undefined || entry.request.sourcePdfPath === ref) {
                records.delete(id);
                void port.release(entry.file).catch((error: unknown) => console.error('Could not remove scan records', error));
            }
        }
    }
    const getJobState: IScanCleanupCapability['getJobState'] = async (id, owner) => owned(runs, id, owner)?.state ?? null;
    const getDetectionJobState: IScanCleanupCapability['getDetectionJobState'] = async (id, owner) =>
        owned(detections, id, owner)?.state ?? null;
    const api: Required<
        Pick<
            IScanCleanupCapability,
            | 'preview'
            | 'cancelPreview'
            | 'onPreviewRaw'
            | 'detectAll'
            | 'cancelDetection'
            | 'subscribeDetectionJob'
            | 'getDetectionJobState'
            | 'onDetectionJobState'
            | 'start'
            | 'cancel'
            | 'getJobState'
            | 'subscribeJob'
            | 'reconnectJob'
            | 'onJobState'
            | 'resolvePlacementAnchorCalibration'
        >
    > = {
        getJobState,
        subscribeJob: getJobState,
        reconnectJob: getJobState,
        getDetectionJobState,
        subscribeDetectionJob: getDetectionJobState,
        onJobState(listener) {
            onRun.add(listener);
            return () => onRun.delete(listener);
        },
        onDetectionJobState(listener) {
            onDetection.add(listener);
            return () => onDetection.delete(listener);
        },
        onPreviewRaw(listener) {
            onRaw.add(listener);
            return () => onRaw.delete(listener);
        },
        cancelDetection: (id, owner) => cancel(owned(detections, id, owner)),
        cancel: (id, owner) => cancel(owned(runs, id, owner)),
        async detectAll(request) {
            const jobId = createJobId('scan-detect');
            const controller = new AbortController();
            const { signal } = controller;
            const job: IState<TScanCleanupDetectionJobState> = {
                controller,
                request,
                state: { jobId, status: 'queued', results: [], progress: progress('queued'), updatedAtMs: createEpochMs() },
            };
            detections.set(jobId, job);
            function emit(state: TScanCleanupDetectionJobState) {
                if (!detections.has(jobId)) {
                    return;
                }
                job.state = state;
                for (const listener of onDetection) {
                    listener(state);
                }
            }
            void (async () => {
                const { file, report } = await execute(
                    request,
                    { kind: 'scan-detect', options: { settings: request.options } },
                    undefined,
                    signal,
                    (done, total) =>
                        emit({
                            jobId,
                            status: 'running',
                            progress: progress('detecting', done, total),
                            results: [],
                            updatedAtMs: createEpochMs(),
                        }),
                );
                try {
                    const count = report.pageCount;
                    const placementAnchorSummary = parseCalibrationSummary(report.placementAnchorSummary, request);
                    const matchedSizeReview = parseMatchedSizeReview(report.matchedSizeReview, request, true);
                    const entry: IRecords<T> = {
                        file,
                        count,
                        request,
                        calibration: {
                            signature: placementAnchorSummary.identity.calibrationSignature,
                            summary: placementAnchorSummary,
                        },
                    };
                    const results: IScanCleanupDetectionResult[] = [];
                    let blankPageCount = 0;
                    const reviewEvidence = [];
                    for (let i = 0; i < count; i += 128) {
                        signal.throwIfAborted();
                        const chunk = await range(entry, i, Math.min(i + 128, count));
                        for (const result of chunk) {
                            if (result.recommendedOutputModeReason === 'blank') {
                                blankPageCount += 1;
                            }
                            const evidence = selectScanCleanupPageReviewEvidence(result);
                            if (evidence) {
                                reviewEvidence.push(evidence);
                            }
                        }
                        if (count <= 1024 || i < 256) {
                            results.push(...chunk);
                        }
                    }
                    signal.throwIfAborted();
                    retireOwnedRecords(request.ownerId, request.sourcePdfPath, jobId);
                    records.set(jobId, entry);
                    emit({
                        jobId,
                        status: 'completed',
                        progress: progress('detecting', count, count),
                        results,
                        resultCount: count,
                        blankPageCount,
                        reviewEvidence,
                        ...(matchedSizeReview === undefined ? {} : { matchedSizeReview }),
                        placementAnchorSummary,
                        detectionResultStoreId: jobId,
                        updatedAtMs: createEpochMs(),
                    });
                } finally {
                    if (!records.has(jobId)) {
                        await port.release(file);
                    }
                }
            })().catch((error: unknown) => {
                emit({
                    ...job.state,
                    updatedAtMs: createEpochMs(),
                    ...(signal.aborted
                        ? { status: 'canceled' as const }
                        : { status: 'failed' as const, error: String(error), errorCode: 'internal' as const }),
                });
            });
            return { started: true, jobId };
        },
        async resolvePlacementAnchorCalibration(request) {
            const entry = lookup(request);
            if (!entry) {
                throw new Error('Detection results unavailable');
            }
            const signature = createScanCleanupPlacementAnchorCalibrationSignature(request.options);
            if (entry.calibration?.signature === signature && request.pageNumber === undefined) {
                return {
                    summary: entry.calibration.summary,
                    placementAnchors: {},
                };
            }
            const cached = entry.calibration?.signature === signature ? entry.calibration.summary : undefined;
            const report = await executeReport(
                request,
                {
                    kind: 'scan-convert',
                    options: {
                        settings: request.options,
                        detection: true,
                        calibrate: true,
                        ...(request.pageNumber === undefined ? {} : { pages: [request.pageNumber] }),
                        ...(cached === undefined ? {} : { review: { placementAnchorSummary: cached } }),
                    },
                },
                entry,
                new AbortController().signal,
            );
            const summary = parseCalibrationSummary(report.placementAnchorSummary, request);
            entry.calibration = { signature, summary };
            const placementAnchors =
                request.pageNumber === undefined || report.placementAnchors === undefined
                    ? {}
                    : v.parse(SCAN_CLEANUP_PLACEMENT_ANCHORS_SCHEMA, report.placementAnchors);
            return { summary, placementAnchors };
        },
        async cancelPreview(request) {
            if (request.invalidateRawCache) {
                bases.delete(lifecycleKey(request));
            }
            let canceled = false;
            for (const { request: active, controller } of previews.values()) {
                if (
                    owns(active, request) &&
                    active.sourcePdfPath === request.sourcePdfPath &&
                    !request.retainPages?.includes(active.pageNumber)
                ) {
                    controller.abort();
                    canceled = true;
                }
            }
            return canceled;
        },
        async preview(request) {
            const controller = new AbortController();
            const { signal } = controller;
            const detail = request.detail;
            const base = detail ? bases.get(lifecycleKey(request)) : undefined;
            if (
                detail &&
                (!base || base.requestId !== detail.basePreviewId || !owns(base, request) || base.pageNumber !== request.pageNumber)
            ) {
                return { canceled: true, staleBase: true };
            }
            const original = base ?? request;
            const entry = lookup(original);
            const n = request.pageNumber;
            previews.set(request.requestId, { request, controller });
            try {
                const calibrationSignature = entry ? createScanCleanupPlacementAnchorCalibrationSignature(original.options) : undefined;
                const placementAnchorSummary =
                    entry?.calibration && entry.calibration.signature === calibrationSignature ? entry.calibration.summary : undefined;
                const review = {
                    detail,
                    layoutDetectionComplete: original.layoutDetectionComplete ?? Boolean(entry),
                    documentPrior: original.documentPrior,
                    sourcePageMetadataByPage: { [n]: original.sourcePageMetadata },
                    layoutByPage: original.layoutByPage,
                    pagePlanEvidenceByPage: original.pagePlanEvidence
                        ? { ...original.pagePlanEvidenceByPage, [n]: original.pagePlanEvidence }
                        : original.pagePlanEvidenceByPage,
                    outputModeRecommendations: { [n]: original.outputModeRecommendation },
                    placementAnchorsByPage: original.placementAnchors ? { [n]: original.placementAnchors } : undefined,
                    ...(placementAnchorSummary ? { placementAnchorSummary } : {}),
                    softAlphaForegroundRecommendations: { [n]: original.softAlphaForegroundRecommendation },
                };
                let streamedRaw:
                    | {
                          ownerId: string;
                          documentRevision: string;
                          requestId: IScanCleanupPreviewRequest['requestId'];
                          pageNumber: IScanCleanupPreviewRequest['pageNumber'];
                          totalPages: number;
                          rawImageData: Uint8Array;
                          rawWidthPx: number;
                          rawHeightPx: number;
                      }
                    | undefined;
                if (!detail) {
                    const { file: rawFile, report: rawReport } = await execute(
                        request,
                        {
                            kind: 'scan-convert',
                            options: { settings: original.options, preview: n, previewStage: 'raw', detection: !!entry, review },
                        },
                        entry,
                        signal,
                        () => {},
                    );
                    try {
                        const rawPreview = v.parse(rawPreviewSchema, rawReport.preview);
                        const rawImageData = await port.read(rawFile, 0, rawPreview.rawLength);
                        signal.throwIfAborted();
                        streamedRaw = {
                            ownerId: request.ownerId,
                            documentRevision: request.documentRevision,
                            requestId: request.requestId,
                            pageNumber: n,
                            totalPages: rawPreview.totalPages,
                            rawImageData,
                            rawWidthPx: rawPreview.rawWidthPx,
                            rawHeightPx: rawPreview.rawHeightPx,
                        };
                        for (const listener of onRaw) {
                            listener(streamedRaw);
                        }
                    } finally {
                        await port.release(rawFile);
                    }
                }
                const { file, report } = await execute(
                    request,
                    {
                        kind: 'scan-convert',
                        options: { settings: original.options, preview: n, previewStage: 'cleaned', detection: !!entry, review },
                    },
                    entry,
                    signal,
                    () => {},
                );
                try {
                    const preview = v.parse(previewSchema, report.preview);
                    const raw = streamedRaw ?? {
                        ownerId: request.ownerId,
                        documentRevision: request.documentRevision,
                        requestId: request.requestId,
                        pageNumber: n,
                        totalPages: preview.totalPages,
                        rawWidthPx: preview.rawWidthPx,
                        rawHeightPx: preview.rawHeightPx,
                    };
                    signal.throwIfAborted();
                    let start = preview.rawLength;
                    const outputs = [];
                    for (const { metadata, length } of preview.outputs) {
                        if (metadata.outputMode === 'auto') {
                            throw new Error('Unresolved scan mode');
                        }
                        outputs.push({
                            metadata: {
                                ...metadata,
                                outputMode: metadata.outputMode,
                                matchedCanvasOpticalContentLeftPx: metadata.matchedCanvasOpticalContentLeftPx ?? null,
                                matchedCanvasOpticalContentRightPx: metadata.matchedCanvasOpticalContentRightPx ?? null,
                            },
                            imageData: await port.read(file, start, start + length),
                        });
                        start += length;
                    }
                    signal.throwIfAborted();
                    if (detail) {
                        return { ...raw, outputs, pageMetadata: preview.pageMetadata };
                    }
                    const matchedSizeReview = parseMatchedSizeReview(
                        report.matchedSizeReview,
                        original,
                        original.layoutDetectionComplete ?? Boolean(entry),
                    );
                    bases.set(lifecycleKey(request), request);
                    return {
                        ...raw,
                        outputs,
                        pageMetadata: preview.pageMetadata,
                        basePreviewId: request.requestId,
                        ...(matchedSizeReview === undefined ? {} : { matchedSizeReview }),
                    };
                } finally {
                    await port.release(file);
                }
            } catch (error) {
                if (signal.aborted) {
                    return { canceled: true };
                }
                throw error;
            } finally {
                previews.delete(request.requestId);
            }
        },
        async start(request) {
            const jobId = createJobId('scan-cleanup');
            const entry = lookup(request);
            if (request.detectionResultStoreId && !entry) {
                return { started: false, jobId, errorCode: 'detection-results-unavailable', error: 'Detection results unavailable' };
            }
            const outputPdfPath = await port.reserve(request);
            const controller = new AbortController();
            const { signal } = controller;
            const job: IState<TScanCleanupJobState> = {
                request,
                controller,
                state: { jobId, status: 'queued', progress: progress('queued'), updatedAtMs: createEpochMs() },
            };
            runs.set(jobId, job);
            function emit(state: TScanCleanupJobState) {
                if (!runs.has(jobId)) {
                    return;
                }
                job.state = state;
                for (const listener of onRun) {
                    listener(state);
                }
            }
            void (async () => {
                const pages = request.sourcePageNumbers;
                const range = request.sourcePageRange;
                const {
                    layoutByPage,
                    documentPriorByPage,
                    sourcePageMetadataByPage,
                    outputModeRecommendations,
                    placementAnchorsByPage,
                    placementAnchorSummary: requestPlacementAnchorSummary,
                    pagePlanEvidenceByPage,
                    softAlphaForegroundRecommendations,
                } = request;
                const calibrationSignature = entry ? createScanCleanupPlacementAnchorCalibrationSignature(request.options) : undefined;
                const placementAnchorSummary =
                    requestPlacementAnchorSummary ??
                    (entry?.calibration && entry.calibration.signature === calibrationSignature ? entry.calibration.summary : undefined);
                const { file, report } = await execute(
                    request,
                    {
                        kind: 'scan-convert',
                        options: {
                            settings: request.options,
                            detection: !!entry,
                            review: {
                                layoutByPage,
                                documentPriorByPage,
                                sourcePageMetadataByPage,
                                outputModeRecommendations,
                                placementAnchorsByPage,
                                ...(placementAnchorSummary ? { placementAnchorSummary } : {}),
                                pagePlanEvidenceByPage,
                                softAlphaForegroundRecommendations,
                            },
                            ...(pages ? { pages } : {}),
                            ...(range ? { range: [range.startPageNumber, range.endPageNumber] } : {}),
                        },
                    },
                    entry,
                    signal,
                    (done, total) =>
                        emit({ jobId, status: 'running', progress: progress('rendering', done, total), updatedAtMs: createEpochMs() }),
                );
                let published = false;
                try {
                    signal.throwIfAborted();
                    const summary = v.parse(SCAN_CLEANUP_SUMMARY_SCHEMA, report.summary);
                    const finished = progress('handoff', summary.inputPages, summary.inputPages);
                    signal.throwIfAborted();
                    emit({ jobId, status: 'committing', progress: finished, updatedAtMs: createEpochMs() });
                    await port.publish(file, outputPdfPath);
                    published = true;
                    emit({
                        jobId,
                        status: 'completed',
                        summary,
                        partial: !!pages || !!range,
                        outputPdfPath,
                        progress: finished,
                        updatedAtMs: createEpochMs(),
                    });
                } finally {
                    await port.release(file, !published && !signal.aborted);
                }
            })().catch((error: unknown) =>
                emit({
                    ...job.state,
                    updatedAtMs: createEpochMs(),
                    ...(signal.aborted
                        ? { status: 'canceled' as const }
                        : { status: 'failed' as const, error: String(error), errorCode: 'internal' as const }),
                }),
            );
            return { started: true, jobId, outputPdfPath };
        },
    };
    return { api, close };
}
