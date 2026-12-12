import type {
    IScanCleanupCapability,
    IScanCleanupOwnerContext,
    IScanCleanupStartRequest,
    TScanCleanupJobState,
    TScanCleanupStartResult,
    TScanCleanupSummary,
} from '@contracts/scan-cleanup/electronApiScanCleanup';
import { attachScanCleanupPageOverrideDefaults } from '@contracts/scan-cleanup/scanCleanupPageOverrides';
import { requireDocumentRevisionToken } from '@contracts/documentRevision';
import { BROWSER_PAGE_OPS_MAX_OUTPUT_BYTES, BROWSER_PAGE_OPS_MAX_REQUEST_BYTES } from '@contracts/browserPageOpsLimits';
import { REQUEST_HEADER } from '@contracts/browserPageOpsWasm.generated';
import type { TDocumentRef } from '@contracts/documentRef';
import { createJobId } from '@contracts/shared';
import { createEpochMs } from '@contracts/timestamps';
import { formatScanCleanupOutputName } from '@evb/scan-cleanup/core/formatScanCleanupOutputName';
import { getErrorMessage } from '@app/utils/error';
import { browserDocumentStore, getBrowserDocumentFileName } from '@app/platform/browserDocumentStore';
import { createBrowserDocumentRef } from '@app/platform/browser/browserDocumentRefs';
import { createBrowserScanCleanupJobRegistry } from '@app/platform/browser-api/createBrowserScanCleanupJobRegistry';
import type { createBrowserScanCleanupDetectionOwner } from '@app/platform/browser-api/createBrowserScanCleanupDetectionOwner';
import { classifyBrowserScanCleanupError } from '@app/platform/browser-api/classifyBrowserScanCleanupError';
import { borrowBrowserScanCleanupSource, readBoundedRevisionBlobBytes } from '@app/platform/browser-api/browserScanCleanupSources';
import { awaitWithAbort } from '@app/utils/asyncHelpers';

type TJobListener = Parameters<IScanCleanupCapability['onJobState']>[0];

interface IConversionResult {
    outputRef: TDocumentRef;
    summary: TScanCleanupSummary;
    partial: boolean;
}

const isPartial = (request: IScanCleanupStartRequest) => request.sourcePageNumbers !== undefined || request.sourcePageRange !== undefined;

const isLiveStatus = (status: TScanCleanupJobState['status']) =>
    status === 'queued' || status === 'running' || status === 'canceling' || status === 'handoff' || status === 'committing';

function withoutPageMetadata(progress: TScanCleanupJobState['progress']) {
    const {
        completedPageNumbers: _completedPageNumbers,
        completedPageNumbersTruncated: _completedPageNumbersTruncated,
        activePageNumbers: _activePageNumbers,
        activeSubPageStage: _activeSubPageStage,
        etaSeconds: _etaSeconds,
        ...rest
    } = progress;
    return rest;
}

/**
 * The window's Scan Cleanup conversions, as desktop's service runs them: one
 * job per start, its progress delivered to listeners, cancelable until it
 * commits its output, and completed with a new browser document the
 * workspace opens in a tab.
 */
export function createBrowserScanCleanupConversionOwner(detection: ReturnType<typeof createBrowserScanCleanupDetectionOwner>) {
    const listeners = new Set<TJobListener>();
    const announce: TJobListener = (event) => {
        for (const listener of [...listeners]) {
            listener(event);
        }
    };
    const sourceByJob = new Map<
        string,
        {
            ref: string;
            owner: IScanCleanupOwnerContext;
        }
    >();
    const jobs = createBrowserScanCleanupJobRegistry<TScanCleanupJobState, IConversionResult>({
        terminal: {
            completed: (latest, result) => ({
                jobId: latest.jobId,
                status: 'completed',
                outputPdfPath: result.outputRef,
                summary: result.summary,
                partial: result.partial,
                progress: {
                    ...withoutPageMetadata(latest.progress),
                    stage: 'handoff',
                    completedUnits: result.summary.inputPages,
                    totalUnits: result.summary.inputPages,
                    percent: 100,
                },
                updatedAtMs: createEpochMs(),
            }),
            canceled: (latest) => ({
                jobId: latest.jobId,
                status: 'canceled',
                progress: latest.progress,
                updatedAtMs: createEpochMs(),
            }),
            failed: (latest, error) => ({
                jobId: latest.jobId,
                status: 'failed',
                progress: latest.progress,
                error: getErrorMessage(error),
                errorCode: classifyBrowserScanCleanupError(error),
                updatedAtMs: createEpochMs(),
            }),
        },
        canceling: (latest) => ({
            jobId: latest.jobId,
            status: 'canceling',
            progress: latest.progress,
            updatedAtMs: createEpochMs(),
        }),
        cancelable: (latest) => latest.status !== 'committing',
        onState: announce,
        onRetired: announce,
    });

    const run = async (
        request: IScanCleanupStartRequest,
        output: {
            ref: TDocumentRef;
            name: string;
        },
        lease: ReturnType<typeof detection.leaseResultStore>,
        context: Parameters<Parameters<typeof jobs.start>[0]['run']>[0],
    ): Promise<IConversionResult> => {
        const { signal } = context;
        const publish = (status: 'running' | 'committing', progress: TScanCleanupJobState['progress']) => {
            context.publish({
                jobId: context.latest().jobId,
                status,
                progress,
                updatedAtMs: createEpochMs(),
            });
        };
        const borrow = borrowBrowserScanCleanupSource(request.sourcePdfPath, request.documentRevision);
        try {
            const source = await awaitWithAbort(borrow.opened, signal);
            const token = requireDocumentRevisionToken(request.documentRevision);
            const { runBrowserScanCleanupConversion, BrowserScanCleanupEngineChangedError } =
                await import('@app/platform/browser-api/runBrowserScanCleanupConversion');
            const {
                detectionResultStoreId: _detectionResultStoreId,
                ownerId: _ownerId,
                documentRevision: _documentRevision,
                ...pipelineRequest
            } = request;
            const result = await runBrowserScanCleanupConversion({
                request: {
                    ...pipelineRequest,
                    outputPdfPath: '',
                    ...(lease === null ? {} : { detectionResultStore: lease.store }),
                },
                source,
                readSource: async () => {
                    signal.throwIfAborted();
                    await source.assertCurrent?.();
                    const { blob, instance, byteRevision } = await browserDocumentStore.readableRevision(request.sourcePdfPath, { token });
                    signal.throwIfAborted();
                    const bytes = await readBoundedRevisionBlobBytes(
                        blob,
                        BROWSER_PAGE_OPS_MAX_REQUEST_BYTES - REQUEST_HEADER.bytes,
                        request.sourcePdfPath,
                    );
                    signal.throwIfAborted();
                    await browserDocumentStore.assertDocumentRevisionCurrent(request.sourcePdfPath, token, {
                        strict: true,
                        expectedInstance: instance,
                        ...(byteRevision === undefined ? {} : { expectedByteRevision: byteRevision }),
                    });
                    await source.assertCurrent?.();
                    return bytes;
                },
                signal,
                onProgress: (progress) => publish('running', progress),
            }).catch((error: unknown) => {
                // A retry inspects the source again under the engine now loaded.
                if (error instanceof BrowserScanCleanupEngineChangedError) {
                    borrow.retire();
                }
                throw error;
            });
            // The output is read from the run's scratch documents until it is stored.
            try {
                signal.throwIfAborted();
                // Past this point the output is being published; a cancel would
                // leave the workspace without the document it is about to open.
                publish('committing', context.latest().progress);
                await browserDocumentStore.createStoredDocument(output.name, result.pdf, {
                    mimeType: 'application/pdf',
                    saveKind: 'pdf',
                    kind: 'output',
                    retention: 'transient',
                    ref: output.ref,
                    // An output the run wrote into store files, or one past the in-memory ceiling (a revision joined
                    // to its stored source by reference), is refused by a full store rather than copied into memory.
                    memoryFallback: !result.writesFiles && result.pdf.size <= BROWSER_PAGE_OPS_MAX_OUTPUT_BYTES,
                });
            } finally {
                await result.release();
            }
            return {
                outputRef: output.ref,
                summary: result.summary,
                partial: isPartial(request),
            };
        } finally {
            borrow.release();
        }
    };

    const owned = (jobId: string, owner: IScanCleanupOwnerContext) => jobs.get(jobId, owner);

    return {
        onJobState(listener: TJobListener) {
            listeners.add(listener);
            return () => {
                listeners.delete(listener);
            };
        },
        start(request: IScanCleanupStartRequest): Promise<TScanCleanupStartResult> {
            attachScanCleanupPageOverrideDefaults(
                request.options.pageOverrides,
                request.options.pageOverrideDefaults,
                request.options.marginsMm,
            );
            const jobId = createJobId('scan-cleanup');
            // Admission holds the detection results the run reads, so later
            // maintenance cannot evict them between start and the first page.
            const lease =
                request.detectionResultStoreId === undefined ? null : detection.leaseResultStore(request.detectionResultStoreId, request);
            if (request.detectionResultStoreId !== undefined && lease === null) {
                return Promise.resolve({
                    started: false,
                    jobId,
                    error: 'Detection results are no longer available for this document',
                    errorCode: 'detection-results-unavailable',
                });
            }
            // The output ref is reserved now and stored only at commit, so no
            // placeholder document exists for a run that does not complete.
            const name = formatScanCleanupOutputName(
                getBrowserDocumentFileName(request.sourcePdfPath).replace(/\.[^.]+$/u, ''),
                isPartial(request),
            );
            const output = {
                ref: createBrowserDocumentRef(name),
                name,
            };
            sourceByJob.set(jobId, {
                ref: request.sourcePdfPath,
                owner: request,
            });
            const { settled } = jobs.start({
                jobId,
                owner: request,
                initial: {
                    jobId,
                    status: 'queued',
                    progress: {
                        stage: 'queued',
                        completedUnits: 0,
                        totalUnits: 1,
                        percent: 0,
                    },
                    updatedAtMs: createEpochMs(),
                },
                run: (context) => run(request, output, lease, context),
            });
            void settled.finally(() => {
                sourceByJob.delete(jobId);
                lease?.release();
            });
            return Promise.resolve({
                started: true,
                jobId,
                outputPdfPath: output.ref,
            });
        },
        cancel(jobId: string, owner: IScanCleanupOwnerContext) {
            const state = owned(jobId, owner);
            if (state === null || !isLiveStatus(state.status)) {
                return Promise.resolve(false);
            }
            return Promise.resolve(jobs.cancel(jobId, owner, 'Scan cleanup canceled') === 'canceled');
        },
        getJobState(jobId: string, owner: IScanCleanupOwnerContext) {
            return Promise.resolve(owned(jobId, owner));
        },
        /** A closed source ends its conversions that have not begun publishing. */
        closeSource(ref: TDocumentRef) {
            for (const [jobId, job] of sourceByJob) {
                if (job.ref === ref) {
                    jobs.cancel(jobId, job.owner, 'Scan cleanup source closed');
                }
            }
        },
    };
}
