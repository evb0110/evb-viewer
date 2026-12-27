import { describe, expect, it, vi } from 'vitest';
import { createScanSession } from '@document-store/scanSession';
import { requireDocumentRef } from '@contracts/documentRef';
import { requirePageNumber } from '@contracts/pageNumbers';
import { requireRequestId } from '@contracts/shared';
import {
    createScanCleanupDetectionSignature,
    createScanCleanupMatchedSizeSignature,
} from '@contracts/scan-cleanup/createScanCleanupDetectionSignature';
import type {
    IScanCleanupCapability,
    IScanCleanupDetectionResult,
    IScanCleanupOptions,
    IScanCleanupPreviewRequest,
} from '@contracts/scan-cleanup/electronApiScanCleanup';

type TDetectionEvent = Parameters<Parameters<IScanCleanupCapability['onDetectionJobState']>[0]>[0];
type TJobEvent = Parameters<Parameters<IScanCleanupCapability['onJobState']>[0]>[0];

const DEFAULT_OPTIONS: IScanCleanupOptions = {
    preserveOriginalQuality: false,
    layoutMode: 'auto',
    outputMode: 'auto',
    thickness: 0,
    crop: true,
    matchPageSize: true,
    pageAlignment: 'ink',
    marginsMm: { leftMm: 5, topMm: 5, rightMm: 5, bottomMm: 5 },
    readingOrder: 'ltr',
    skipBlankPages: false,
    pageOverrides: {},
};

const HALF_VIEWPORT = {
    full: { xNormalized: 0, yNormalized: 0, widthNormalized: 0.5, heightNormalized: 0.5, rotationDegrees: 0 as const },
};

function encodeDetectionTable(records: readonly IScanCleanupDetectionResult[]): Uint8Array {
    const encoder = new TextEncoder();
    const encoded = records.map((record) => encoder.encode(JSON.stringify(record)));
    const tableBytes = (records.length + 1) * 8;
    const totalBytes = tableBytes + encoded.reduce((sum, item) => sum + item.byteLength, 0);
    const out = new Uint8Array(totalBytes);
    const view = new DataView(out.buffer);
    let cursor = tableBytes;
    view.setBigUint64(0, BigInt(cursor), true);
    for (let index = 0; index < encoded.length; index += 1) {
        out.set(encoded[index]!, cursor);
        cursor += encoded[index]!.byteLength;
        view.setBigUint64((index + 1) * 8, BigInt(cursor), true);
    }
    return out;
}

function makeDetectionRecord(pageNumber: number, blank = false): IScanCleanupDetectionResult {
    const brandedPage = requirePageNumber(pageNumber);
    return {
        pageNumber: brandedPage,
        revision: 1,
        classification: 'single-uncut-page',
        confidence: 0.95,
        cutterXPx: null,
        tier1Verdict: 'single-uncut-page',
        reconciled: false,
        clusterAgreement: 0,
        ...(blank ? { recommendedOutputModeReason: 'blank' as const } : {}),
        documentPrior: null,
        sourcePageMetadata: {
            pageNumber: brandedPage,
            xPoints: 0,
            yPoints: 0,
            widthPoints: 612,
            heightPoints: 792,
            rotation: 0,
            sourceDpi: 300,
            renderBox: 'cropbox',
        },
    };
}

function makePreviewReport(rawLength: number, outputLength: number) {
    return {
        totalPages: 2,
        rawLength,
        rawWidthPx: 100,
        rawHeightPx: 100,
        pageMetadata: {
            sourcePageIndex: 0,
            layoutClassification: 'single-uncut-page',
            layoutConfidence: 0.95,
            cutterXPx: null,
            rotationDegrees: 0,
            excluded: false,
            blankOutputsSkipped: 0,
            outputCount: 1,
        },
        outputs: [
            {
                length: outputLength,
                metadata: {
                    half: 'full',
                    layoutClassification: 'single-uncut-page',
                    layoutConfidence: 0.95,
                    cutterXPx: null,
                    sourceRegion: { xPx: 0, yPx: 0, widthPx: 100, heightPx: 100 },
                    contentBox: null,
                    appliedMargins: { leftPx: 0, topPx: 0, rightPx: 0, bottomPx: 0 },
                    canvasScope: 'page',
                    resamplePasses: 0,
                    outputMode: 'bw',
                    rotationDegrees: 0,
                    inputWidthPx: 100,
                    inputHeightPx: 100,
                    outputWidthPx: 100,
                    outputHeightPx: 100,
                    canvasWidthPx: 100,
                    canvasHeightPx: 100,
                    placementOffsetXPx: 0,
                    placementOffsetYPx: 0,
                    renderDpi: 150,
                    skewApplied: false,
                    forwardTransform: null,
                    inverseTransform: null,
                    warnings: [],
                    warningEvents: [],
                },
            },
        ],
    };
}

describe('createScanSession indexed detection, preview bases, and conversion publication', () => {
    it('keeps measured detection when document margins change', () => {
        const options = structuredClone(DEFAULT_OPTIONS);
        const detection = createScanCleanupDetectionSignature(options);
        const matched = createScanCleanupMatchedSizeSignature(options);
        options.marginsMm = { leftMm: 4, topMm: 6, rightMm: 15, bottomMm: 0 };
        expect(createScanCleanupDetectionSignature(options)).toBe(detection);
        expect(createScanCleanupMatchedSizeSignature(options)).not.toBe(matched);
    });

    it('reads indexed u64 detection records, counts blanks, and keeps calibration records until the session closes', async () => {
        const recordFile = encodeDetectionTable([makeDetectionRecord(1, false), makeDetectionRecord(2, true)]);
        const released: Uint8Array[] = [];
        const session = createScanSession<Uint8Array>({
            async withInput(_request, _signal, use) {
                return use(new Uint8Array([37, 80, 68, 70]));
            },
            async run(job, _inputs, _signal, onProgress) {
                expect(job.kind).toBe('scan-detect');
                onProgress(1, 2);
                onProgress(2, 2);
                return {
                    output: recordFile,
                    report: {
                        pageCount: 2,
                        placementAnchorSummary: {
                            schemaVersion: 2,
                            sampleCount: 0,
                            referenceHeightPoints: 0,
                            toleranceNormalized: 0,
                            topEdgeNormalized: 0,
                            clusters: [],
                        },
                    },
                };
            },
            async read(file, start, end) {
                return file.subarray(start, end);
            },
            async release(file) {
                released.push(file);
            },
            async reserve() {
                return '/out.pdf';
            },
            async publish() {},
        });

        const states: TDetectionEvent[] = [];
        session.api.onDetectionJobState((state) => states.push(state));

        const started = await session.api.detectAll({
            sourcePdfPath: requireDocumentRef('/docs/scan.pdf'),
            ownerId: 'owner-1',
            documentRevision: 'rev-1',
            options: DEFAULT_OPTIONS,
        });
        expect(started.started).toBe(true);

        await vi.waitFor(() => expect(states.at(-1)?.status).toBe('completed'));
        const completed = states.at(-1)!;
        expect(completed).toMatchObject({
            status: 'completed',
            resultCount: 2,
            blankPageCount: 1,
        });
        if (completed.status !== 'completed') {
            throw new Error('Expected completed detection state');
        }
        expect(completed.results.map((record) => record.pageNumber)).toEqual([1, 2]);
        expect(completed.detectionResultStoreId).toBe(completed.jobId);
        expect(released).toEqual([]);
        const second = await session.api.detectAll({
            sourcePdfPath: requireDocumentRef('/docs/scan.pdf'),
            ownerId: 'owner-1',
            documentRevision: 'rev-1',
            options: DEFAULT_OPTIONS,
        });
        await vi.waitFor(() => expect(states.at(-1)).toMatchObject({ jobId: second.jobId, status: 'completed' }));
        const owner = { ownerId: 'owner-1', documentRevision: 'rev-1' };
        expect(await session.api.getDetectionJobState(started.jobId, owner)).toBeNull();
        expect(await session.api.getDetectionJobState(second.jobId, owner)).toMatchObject({ status: 'completed' });
        expect(released).toEqual([recordFile]);
        session.close();
        expect(released).toEqual([recordFile, recordFile]);
    });

    it('rejects stale detail bases across unknown, wrong page/owner/source/revision, and delivers raw previews once', async () => {
        const rawBytes = new Uint8Array([1, 2, 3, 4]);
        const cleanedBytes = new Uint8Array([5, 6, 7, 8, 9]);

        const runSpy = vi.fn<Parameters<typeof createScanSession<Uint8Array>>[0]['run']>(async (job) => {
            if (job.kind === 'scan-convert' && job.options.previewStage === 'raw') {
                return {
                    output: rawBytes,
                    report: {
                        pageCount: 2,
                        preview: { totalPages: 2, rawLength: rawBytes.byteLength, rawWidthPx: 10, rawHeightPx: 20, outputs: [] },
                    },
                };
            }
            return {
                output: cleanedBytes,
                report: { pageCount: 2, preview: makePreviewReport(0, cleanedBytes.byteLength) },
            };
        });
        const released: Uint8Array[] = [];
        const session = createScanSession<Uint8Array>({
            async withInput(_request, _signal, use) {
                return use(new Uint8Array([1]));
            },
            run: runSpy,
            async read(file, start, end) {
                return file.subarray(start, end);
            },
            async release(file) {
                released.push(file);
            },
            async reserve() {
                return '/out.pdf';
            },
            async publish() {},
        });

        const rawEvents: Uint8Array[] = [];
        session.api.onPreviewRaw((event) => rawEvents.push(event.rawImageData));

        let seq = 0;
        const makeReq = (overrides: Partial<IScanCleanupPreviewRequest> = {}): IScanCleanupPreviewRequest => ({
            requestId: requireRequestId(`req-${String(++seq)}`),
            sourcePdfPath: requireDocumentRef('/docs/scan.pdf'),
            ownerId: 'owner-1',
            documentRevision: 'rev-1',
            pageNumber: requirePageNumber(1),
            options: DEFAULT_OPTIONS,
            visible: true,
            ...overrides,
        });

        const stale = { canceled: true, staleBase: true };
        await expect(
            session.api.preview(makeReq({ detail: { basePreviewId: 'unknown', viewports: HALF_VIEWPORT, outputMode: 'bw' } })),
        ).resolves.toEqual(stale);

        const base = await session.api.preview(makeReq());
        expect(base.canceled).not.toBe(true);
        const basePreviewId = base.canceled ? '' : base.basePreviewId!;
        expect(basePreviewId).toBeTruthy();
        expect(rawEvents).toEqual([rawBytes]);

        await expect(
            session.api.preview(
                makeReq({
                    pageNumber: requirePageNumber(2),
                    detail: { basePreviewId, viewports: HALF_VIEWPORT, outputMode: 'bw' },
                }),
            ),
        ).resolves.toEqual(stale);
        await expect(
            session.api.preview(
                makeReq({
                    ownerId: 'owner-2',
                    detail: { basePreviewId, viewports: HALF_VIEWPORT, outputMode: 'bw' },
                }),
            ),
        ).resolves.toEqual(stale);
        await expect(
            session.api.preview(
                makeReq({
                    sourcePdfPath: requireDocumentRef('/docs/other.pdf'),
                    detail: { basePreviewId, viewports: HALF_VIEWPORT, outputMode: 'bw' },
                }),
            ),
        ).resolves.toEqual(stale);
        await expect(
            session.api.preview(
                makeReq({
                    documentRevision: 'rev-2',
                    detail: { basePreviewId, viewports: HALF_VIEWPORT, outputMode: 'bw' },
                }),
            ),
        ).resolves.toEqual(stale);
        expect(runSpy).toHaveBeenCalledTimes(2);

        // Matching detail request runs and omits rawImageData.
        const detail = await session.api.preview(makeReq({ detail: { basePreviewId, viewports: HALF_VIEWPORT, outputMode: 'bw' } }));
        expect(detail.canceled).not.toBe(true);
        expect(runSpy).toHaveBeenCalledTimes(3);
        expect(rawEvents).toHaveLength(1);
        expect(released).toHaveLength(3);

        // Another lifecycle's base does not evict this lifecycle's current base.
        const otherBase = await session.api.preview(makeReq({ ownerId: 'owner-2', sourcePdfPath: requireDocumentRef('/docs/other.pdf') }));
        expect(otherBase.canceled).not.toBe(true);
        const stillCurrent = await session.api.preview(makeReq({ detail: { basePreviewId, viewports: HALF_VIEWPORT, outputMode: 'bw' } }));
        expect(stillCurrent.canceled).not.toBe(true);
        expect(runSpy).toHaveBeenCalledTimes(6);

        // A newer base in the same lifecycle replaces the previous base, making old detail ids stale.
        const replacedBase = await session.api.preview(makeReq({ options: { ...DEFAULT_OPTIONS, pageAlignment: 'center' } }));
        expect(replacedBase.canceled).not.toBe(true);
        const replacedBaseId = replacedBase.canceled ? '' : replacedBase.basePreviewId!;
        expect(replacedBaseId).not.toBe(basePreviewId);
        await expect(
            session.api.preview(makeReq({ detail: { basePreviewId, viewports: HALF_VIEWPORT, outputMode: 'bw' } })),
        ).resolves.toEqual(stale);
        const detailOnReplacement = await session.api.preview(
            makeReq({ detail: { basePreviewId: replacedBaseId, viewports: HALF_VIEWPORT, outputMode: 'bw' } }),
        );
        expect(detailOnReplacement.canceled).not.toBe(true);
        expect(runSpy).toHaveBeenCalledTimes(9);

        // Soft cancel keeps the current base; invalidating raw cache clears it for that lifecycle only.
        await session.api.cancelPreview({
            ownerId: 'owner-1',
            documentRevision: 'rev-1',
            sourcePdfPath: requireDocumentRef('/docs/scan.pdf'),
            invalidateRawCache: false,
        });
        const detailAfterSoftCancel = await session.api.preview(
            makeReq({ detail: { basePreviewId: replacedBaseId, viewports: HALF_VIEWPORT, outputMode: 'bw' } }),
        );
        expect(detailAfterSoftCancel.canceled).not.toBe(true);
        await session.api.cancelPreview({
            ownerId: 'owner-1',
            documentRevision: 'rev-1',
            sourcePdfPath: requireDocumentRef('/docs/scan.pdf'),
            invalidateRawCache: true,
        });
        await expect(
            session.api.preview(makeReq({ detail: { basePreviewId: replacedBaseId, viewports: HALF_VIEWPORT, outputMode: 'bw' } })),
        ).resolves.toEqual(stale);
        const otherBaseId = otherBase.canceled ? '' : otherBase.basePreviewId!;
        const otherDetail = await session.api.preview(
            makeReq({
                ownerId: 'owner-2',
                sourcePdfPath: requireDocumentRef('/docs/other.pdf'),
                detail: { basePreviewId: otherBaseId, viewports: HALF_VIEWPORT, outputMode: 'bw' },
            }),
        );
        expect(otherDetail.canceled).not.toBe(true);
    });

    it('refuses start with unavailable detection store, publishes completed output, and cancels active jobs', async () => {
        const published: Array<{ output: Uint8Array; path: string }> = [];
        const outputPdf = new Uint8Array([37, 80, 68, 70, 45, 49, 46, 55]);
        const gate = Promise.withResolvers<void>();
        let callIndex = 0;

        const session = createScanSession<Uint8Array>({
            async withInput(_request, _signal, use) {
                return use(new Uint8Array([1]));
            },
            async run(_job, _inputs, signal, onProgress) {
                callIndex += 1;
                if (callIndex === 2) {
                    onProgress(0, 2);
                    await new Promise<void>((_resolve, reject) => {
                        signal.addEventListener('abort', () => reject(new DOMException('Canceled', 'AbortError')), { once: true });
                        void gate.promise;
                    });
                }
                onProgress(1, 1);
                return {
                    output: outputPdf,
                    report: {
                        pageCount: 1,
                        summary: {
                            inputPages: 1,
                            outputPages: 1,
                            spreadsSplit: 0,
                            offcutsDiscarded: 0,
                            deskewSkipped: 0,
                            cropSkipped: 0,
                            excludedPages: 0,
                            blankPagesSkipped: 0,
                            warnings: [],
                            warningEvents: [],
                        },
                    },
                };
            },
            async read(file, start, end) {
                return file.subarray(start, end);
            },
            async release() {},
            async reserve() {
                return '/docs/scan-cleaned.pdf';
            },
            async publish(output, path) {
                published.push({ output, path });
            },
        });

        const missingStore = await session.api.start({
            sourcePdfPath: requireDocumentRef('/docs/scan.pdf'),
            ownerId: 'owner-1',
            documentRevision: 'rev-1',
            options: DEFAULT_OPTIONS,
            detectionResultStoreId: 'missing-id',
        });
        expect(missingStore).toMatchObject({ started: false, errorCode: 'detection-results-unavailable' });

        const states: TJobEvent[] = [];
        session.api.onJobState((state) => states.push(state));

        const started = await session.api.start({
            sourcePdfPath: requireDocumentRef('/docs/scan.pdf'),
            ownerId: 'owner-1',
            documentRevision: 'rev-1',
            options: DEFAULT_OPTIONS,
        });
        expect(started.started).toBe(true);
        await vi.waitFor(() => expect(states.at(-1)?.status).toBe('completed'));
        expect(published).toEqual([{ output: outputPdf, path: '/docs/scan-cleaned.pdf' }]);

        const second = await session.api.start({
            sourcePdfPath: requireDocumentRef('/docs/scan.pdf'),
            ownerId: 'owner-1',
            documentRevision: 'rev-1',
            options: DEFAULT_OPTIONS,
        });
        expect(second.started).toBe(true);
        await vi.waitFor(() => expect(states.some((s) => s.jobId === second.jobId && s.status === 'running')).toBe(true));
        await expect(session.api.cancel(second.jobId, { ownerId: 'owner-1', documentRevision: 'rev-1' })).resolves.toBe(true);
        await vi.waitFor(() => expect(states.findLast((s) => s.jobId === second.jobId)?.status).toBe('canceled'));
        gate.resolve();
    });

    it('emits onPreviewRaw before cleaned rendering completes and drops canceled cleaned output', async () => {
        const rawBytes = new Uint8Array([137, 80, 78, 71, 13, 10, 26, 10, 1]);
        const cleanedBytes = new Uint8Array([137, 80, 78, 71, 13, 10, 26, 10, 2]);
        const cleanedGate = Promise.withResolvers<void>();
        const cleanedStarted = Promise.withResolvers<void>();
        const events: string[] = [];

        const session = createScanSession<Uint8Array>({
            async withInput(_request, _signal, use) {
                return use(new Uint8Array([1]));
            },
            async run(job, _inputs, signal) {
                if (job.kind === 'scan-convert' && job.options.previewStage === 'raw') {
                    events.push('raw-run');
                    return {
                        output: rawBytes,
                        report: {
                            pageCount: 2,
                            preview: { totalPages: 2, rawLength: rawBytes.byteLength, rawWidthPx: 10, rawHeightPx: 20, outputs: [] },
                        },
                    };
                }
                events.push('cleaned-start');
                cleanedStarted.resolve();
                await new Promise<void>((resolve, reject) => {
                    signal.addEventListener('abort', () => reject(signal.reason), { once: true });
                    void cleanedGate.promise.then(resolve);
                });
                events.push('cleaned-finish');
                return {
                    output: cleanedBytes,
                    report: { pageCount: 2, preview: makePreviewReport(0, cleanedBytes.byteLength) },
                };
            },
            async read(file, start, end) {
                return file.subarray(start, end);
            },
            async release() {},
            async reserve() {
                return '/out.pdf';
            },
            async publish() {},
        });

        const rawEvents: Uint8Array[] = [];
        session.api.onPreviewRaw((event) => {
            events.push('raw-emitted');
            rawEvents.push(event.rawImageData);
        });

        const req: IScanCleanupPreviewRequest = {
            requestId: requireRequestId('req-held'),
            sourcePdfPath: requireDocumentRef('/docs/scan.pdf'),
            ownerId: 'owner-1',
            documentRevision: 'rev-1',
            pageNumber: requirePageNumber(1),
            options: DEFAULT_OPTIONS,
            visible: true,
        };
        const previewPromise = session.api.preview(req);
        await cleanedStarted.promise;

        // Original preview must already be emitted while cleaned rendering is held.
        expect(rawEvents).toEqual([rawBytes]);
        expect(events).toEqual(['raw-run', 'raw-emitted', 'cleaned-start']);

        // Canceling while cleaned rendering is held drops the cleaned result.
        await expect(
            session.api.cancelPreview({
                sourcePdfPath: req.sourcePdfPath,
                ownerId: req.ownerId,
                documentRevision: req.documentRevision,
            }),
        ).resolves.toBe(true);
        await expect(previewPromise).resolves.toEqual({ canceled: true });
        cleanedGate.resolve();
    });

    it('emits matchedSizeReview with session identity on completed detection and base preview, never detail tiles', async () => {
        const recordFile = encodeDetectionTable([makeDetectionRecord(1, false), makeDetectionRecord(2, false)]);
        const rawBytes = new Uint8Array([1, 2, 3, 4]);
        const cleanedBytes = new Uint8Array([5, 6, 7, 8, 9]);

        const rawReview = {
            appliedPolicy: 'cropped-matched' as const,
            originalPapers: [null, null],
            settled: true,
            targetWidthPoints: 130,
            targetHeightPoints: 135,
            referenceWidthPoints: 100,
            referenceHeightPoints: 99,
            entries: [
                {
                    pageNumber: 1,
                    half: 'whole' as const,
                    axes: 'height' as const,
                    role: 'sets-size' as const,
                    widthPoints: 115,
                    heightPoints: 135,
                },
                {
                    pageNumber: 20,
                    half: 'whole' as const,
                    axes: 'width' as const,
                    role: 'sets-size' as const,
                    widthPoints: 130,
                    heightPoints: 125,
                },
            ],
            totalCount: 2,
        };

        const previewReview = {
            ...rawReview,
            originalPapers: [
                [
                    [642, 677],
                    [595.2, 841.92],
                ],
                null,
            ],
        };
        const session = createScanSession<Uint8Array>({
            async withInput(_request, _signal, use) {
                return use(new Uint8Array([37, 80, 68, 70]));
            },
            async run(job) {
                if (job.kind === 'scan-detect') {
                    return {
                        output: recordFile,
                        report: {
                            pageCount: 2,
                            placementAnchorSummary: {
                                schemaVersion: 2,
                                sampleCount: 0,
                                referenceHeightPoints: 0,
                                toleranceNormalized: 0,
                                topEdgeNormalized: 0,
                                clusters: [],
                            },
                            matchedSizeReview: rawReview,
                        },
                    };
                }
                if (job.options.previewStage === 'raw') {
                    return {
                        output: rawBytes,
                        report: {
                            pageCount: 2,
                            preview: { totalPages: 2, rawLength: rawBytes.byteLength, rawWidthPx: 10, rawHeightPx: 20, outputs: [] },
                        },
                    };
                }
                const isDetail = Boolean((job.options.review as { detail?: unknown } | undefined)?.detail);
                return {
                    output: cleanedBytes,
                    report: {
                        pageCount: 2,
                        preview: makePreviewReport(0, cleanedBytes.byteLength),
                        ...(isDetail ? {} : { matchedSizeReview: previewReview }),
                    },
                };
            },
            async read(file, start, end) {
                return file.subarray(start, end);
            },
            async release() {},
            async reserve() {
                return '/out.pdf';
            },
            async publish() {},
        });

        const states: TDetectionEvent[] = [];
        session.api.onDetectionJobState((state) => states.push(state));
        await session.api.detectAll({
            sourcePdfPath: requireDocumentRef('/docs/mixed.pdf'),
            ownerId: 'owner-b4',
            documentRevision: 'rev-b4',
            options: DEFAULT_OPTIONS,
        });
        await vi.waitFor(() => expect(states.at(-1)?.status).toBe('completed'));
        const completed = states.at(-1)!;
        if (completed.status !== 'completed') {
            throw new Error('Expected completed detection state');
        }
        expect(completed.matchedSizeReview).toMatchObject({
            identity: { ownerId: 'owner-b4', documentRevision: 'rev-b4' },
            appliedPolicy: 'cropped-matched',
            originalPapers: [null, null],
            settled: true,
            targetWidthPoints: 130,
            targetHeightPoints: 135,
            totalCount: 2,
        });
        expect(completed.matchedSizeReview?.entries.map((e) => [e.pageNumber, e.axes, e.role])).toEqual([
            [1, 'height', 'sets-size'],
            [20, 'width', 'sets-size'],
        ]);

        const detectionResultStoreId = completed.detectionResultStoreId;
        if (!detectionResultStoreId) {
            throw new Error('Expected detectionResultStoreId');
        }
        const base = await session.api.preview({
            requestId: requireRequestId('b4-base'),
            sourcePdfPath: requireDocumentRef('/docs/mixed.pdf'),
            ownerId: 'owner-b4',
            documentRevision: 'rev-b4',
            pageNumber: requirePageNumber(1),
            options: DEFAULT_OPTIONS,
            detectionResultStoreId,
            layoutDetectionComplete: true,
            visible: true,
        });
        expect(base.canceled).not.toBe(true);
        if (base.canceled) {
            throw new Error('Expected base preview');
        }
        expect(base.matchedSizeReview?.identity).toEqual(completed.matchedSizeReview?.identity);
        expect(base.matchedSizeReview?.originalPapers).toEqual(previewReview.originalPapers);
        expect(base.matchedSizeReview?.entries).toEqual(completed.matchedSizeReview?.entries);

        const detail = await session.api.preview({
            requestId: requireRequestId('b4-detail'),
            sourcePdfPath: requireDocumentRef('/docs/mixed.pdf'),
            ownerId: 'owner-b4',
            documentRevision: 'rev-b4',
            pageNumber: requirePageNumber(1),
            options: DEFAULT_OPTIONS,
            detail: { basePreviewId: base.basePreviewId!, viewports: HALF_VIEWPORT, outputMode: 'bw' },
            visible: true,
        });
        expect(detail.canceled).not.toBe(true);
        if (!detail.canceled) {
            expect(detail.matchedSizeReview).toBeUndefined();
        }
        session.close();
    });

    it('honors Cancel accepted between engine completion and commit without publishing, and refuses Cancel once committing', async () => {
        const outputPdf = new Uint8Array([37, 80, 68, 70, 45, 49, 46, 55]);
        const postRunCheckEntered = Promise.withResolvers<void>();
        const releasePostRunCheck = Promise.withResolvers<void>();
        const publishEntered = Promise.withResolvers<void>();
        const releasePublish = Promise.withResolvers<void>();
        const published: string[] = [];
        const released: Uint8Array[] = [];
        let runNumber = 0;

        const session = createScanSession<Uint8Array>({
            async withInput(_request, _signal, use) {
                const current = ++runNumber;
                const result = await use(new Uint8Array([1]));
                if (current === 1) {
                    postRunCheckEntered.resolve();
                    await releasePostRunCheck.promise;
                }
                return result;
            },
            async run(_job, _inputs, _signal, onProgress) {
                onProgress(1, 1);
                return {
                    output: outputPdf,
                    report: {
                        pageCount: 1,
                        summary: {
                            inputPages: 1,
                            outputPages: 1,
                            spreadsSplit: 0,
                            offcutsDiscarded: 0,
                            deskewSkipped: 0,
                            cropSkipped: 0,
                            excludedPages: 0,
                            blankPagesSkipped: 0,
                            warnings: [],
                            warningEvents: [],
                        },
                    },
                };
            },
            async read(file, start, end) {
                return file.subarray(start, end);
            },
            async release(file) {
                released.push(file);
            },
            async reserve() {
                return '/docs/b5-cleaned.pdf';
            },
            async publish(_output, path) {
                publishEntered.resolve();
                await releasePublish.promise;
                published.push(path);
            },
        });

        const states: TJobEvent[] = [];
        session.api.onJobState((state) => states.push(state));
        const owner = { ownerId: 'owner-b5', documentRevision: 'rev-b5' };

        // Case 1: Cancel during post-engine revision check (before committing) must prevent publish.
        const first = await session.api.start({
            sourcePdfPath: requireDocumentRef('/docs/scan.pdf'),
            ...owner,
            options: DEFAULT_OPTIONS,
        });
        expect(first.started).toBe(true);
        await postRunCheckEntered.promise;
        await expect(session.api.cancel(first.jobId, owner)).resolves.toBe(true);
        releasePostRunCheck.resolve();

        await vi.waitFor(() => expect(states.findLast((s) => s.jobId === first.jobId)?.status).toBe('canceled'));
        const firstStatuses = states.filter((s) => s.jobId === first.jobId).map((s) => s.status);
        expect(firstStatuses).not.toContain('committing');
        expect(firstStatuses).not.toContain('completed');
        expect(published).toEqual([]);
        expect(released).toEqual([outputPdf]);

        // Case 2: Once committing has begun, Cancel must be refused and publication finishes.
        const second = await session.api.start({
            sourcePdfPath: requireDocumentRef('/docs/scan.pdf'),
            ...owner,
            options: DEFAULT_OPTIONS,
        });
        expect(second.started).toBe(true);
        await publishEntered.promise;
        await expect(session.api.cancel(second.jobId, owner)).resolves.toBe(false);
        releasePublish.resolve();
        await vi.waitFor(() => expect(states.findLast((s) => s.jobId === second.jobId)?.status).toBe('completed'));
        expect(published).toEqual(['/docs/b5-cleaned.pdf']);
    });
});
