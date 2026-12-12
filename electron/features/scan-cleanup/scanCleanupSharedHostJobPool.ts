import { rm } from 'node:fs/promises';
import {
    openPdfRasterJob,
    PdfRasterHostError,
    type IOpenPdfRasterJobOptions,
    type IPdfRasterCloseResult,
    type IPdfRasterJob,
} from '@electron/pdf/pdfRasterHost';
import { markUnprovenNativeTermination } from '@electron/utils/nativeTerminationProof';

/**
 * Proactively recycle a pooled `pdfRasterHost` job once its cumulative unique
 * PDF byte reads reach half of the default 128 MiB per-job range budget so
 * large multi-page books do not trip `RANGE_LIMIT_EXCEEDED` mid-run.
 */
const SHARED_HOST_RECYCLE_UNIQUE_BYTES = 64 * 1024 * 1024;

export interface IScanCleanupSharedHostJobPool {
    /**
     * Drop-in `openRasterJob` implementation that reuses a single underlying
     * `pdfRasterHost` job for matching non-derived renders and serializes
     * page renders cleanly until `dispose()`.
     */
    readonly openRasterJob: typeof openPdfRasterJob;
    /** Closes any open pooled `pdfRasterHost` job and verifies termination. */
    dispose(reason?: string): Promise<void>;
}

/**
 * Lazily opens and serializes reuse of a single `pdfRasterHost` job across a
 * multi-page Scan Cleanup detection or batch run so pages that decline Op 47 do
 * not spawn a fresh hidden Chromium renderer per page.
 */
export function createScanCleanupSharedHostJobPool(poolOptions?: {
    signal?: AbortSignal | undefined;
    openRasterJob?: typeof openPdfRasterJob | undefined;
    recycleUniqueBytes?: number | undefined;
}): IScanCleanupSharedHostJobPool {
    const baseOpenJob = poolOptions?.openRasterJob ?? openPdfRasterJob;
    const recycleUniqueBytes = poolOptions?.recycleUniqueBytes ?? SHARED_HOST_RECYCLE_UNIQUE_BYTES;
    let active: { key: string; job: IPdfRasterJob; reusable: boolean } | null = null;
    let disposed = false;
    let lockTail: Promise<void> = Promise.resolve();

    const closeJobAndVerify = async (job: IPdfRasterJob, reason: string, canceled = false) => {
        const closeResult = await job.close({
            keepStagedOutputs: false,
            ...(canceled ? { canceled: true } : {}),
            reason,
        });
        if (closeResult.terminationProven !== true) {
            const detail = `Hidden PDF raster renderer exit was not proven (${reason})`;
            throw markUnprovenNativeTermination(new Error(detail), detail);
        }
    };

    const closeActive = async (reason: string) => {
        if (active === null) {
            return;
        }
        const { job } = active;
        active = null;
        await closeJobAndVerify(job, reason);
    };

    const acquireSlot = async (signal: AbortSignal | undefined, ignorePoolAbort = false): Promise<() => void> => {
        signal?.throwIfAborted();
        if (!ignorePoolAbort) {
            poolOptions?.signal?.throwIfAborted();
        }
        const prev = lockTail;
        let release!: () => void;
        lockTail = new Promise<void>((resolve) => {
            release = resolve;
        });
        await prev;
        try {
            signal?.throwIfAborted();
            if (!ignorePoolAbort) {
                poolOptions?.signal?.throwIfAborted();
            }
        } catch (error) {
            release();
            throw error;
        }
        return release;
    };

    const openUnderlyingJob = async (
        sharedOpenOpts: Omit<IOpenPdfRasterJobOptions, 'limits' | 'signal'>,
        startupSignal: AbortSignal | undefined,
    ): Promise<IPdfRasterJob> => {
        startupSignal?.throwIfAborted();
        poolOptions?.signal?.throwIfAborted();
        // Honor the calling page's startup timeout/abort only while opening
        // the hidden host; once opened, detach it so per-page timeout cleanup
        // never cancels subsequent pages sharing this job.
        const startupController = new AbortController();
        const onStartupAbort = () => {
            startupController.abort(startupSignal?.reason);
        };
        if (startupSignal !== undefined) {
            if (startupSignal.aborted) {
                startupController.abort(startupSignal.reason);
            } else {
                startupSignal.addEventListener('abort', onStartupAbort, { once: true });
            }
        }
        const jobSignal =
            poolOptions?.signal === undefined ? startupController.signal : AbortSignal.any([poolOptions.signal, startupController.signal]);
        let opened: IPdfRasterJob;
        try {
            opened = await baseOpenJob({
                ...sharedOpenOpts,
                signal: jobSignal,
            });
        } finally {
            startupSignal?.removeEventListener('abort', onStartupAbort);
        }
        if (startupController.signal.aborted) {
            await closeJobAndVerify(opened, 'Scan cleanup shared raster startup aborted', true);
            startupSignal?.throwIfAborted();
            throw startupController.signal.reason ?? new Error('Scan cleanup shared raster startup aborted');
        }
        return opened;
    };

    const openPooledJob: typeof openPdfRasterJob = async (openOpts: IOpenPdfRasterJobOptions): Promise<IPdfRasterJob> => {
        if (openOpts.derivedView !== undefined) {
            return baseOpenJob(openOpts);
        }
        const releaseSlot = await acquireSlot(openOpts.signal);
        let released = false;
        const releaseOnce = () => {
            if (!released) {
                released = true;
                releaseSlot();
            }
        };

        const { limits: _perPageLimits, signal: perPageSignal, ...sharedOpenOpts } = openOpts;
        const witness = openOpts.expectedSourceWitness;
        const witnessKey =
            witness === undefined ? '' : `${String(witness.dev)}:${String(witness.ino)}:${String(witness.size)}:${String(witness.mtimeNs)}`;
        const key = `${openOpts.sourcePath}\u0000${openOpts.revisionId ?? ''}\u0000${witnessKey}\u0000${openOpts.limitPreset ?? ''}`;

        let underlying: IPdfRasterJob;
        try {
            if (disposed) {
                throw new Error('Scan cleanup shared host raster pool is disposed');
            }
            if (
                active !== null &&
                (active.key !== key ||
                    !active.reusable ||
                    active.job.isClosed === true ||
                    active.job.getMetrics().uniqueReadBytes >= recycleUniqueBytes)
            ) {
                await closeActive('Scan cleanup shared raster job recycled');
            }
            if (active === null) {
                const opened = await openUnderlyingJob(sharedOpenOpts, perPageSignal);
                active = { key, job: opened, reusable: true };
            }
            underlying = active.job;
        } catch (error) {
            releaseOnce();
            throw error;
        }

        let lastStagedPath: string | null = null;
        const markUnreusableIfClosed = () => {
            // Keep `active` populated so recycle/dispose still invokes
            // `job.close()` and verifies renderer termination proof.
            if (active?.job === underlying && underlying.isClosed === true) {
                active.reusable = false;
            }
        };
        const cleanupLastStaged = async () => {
            if (lastStagedPath !== null) {
                const pathToRemove = lastStagedPath;
                lastStagedPath = null;
                await rm(pathToRemove, { force: true }).catch(() => undefined);
            }
        };

        const leasedJob: IPdfRasterJob = {
            get jobId() {
                return underlying.jobId;
            },
            get revisionId() {
                return underlying.revisionId;
            },
            get numPages() {
                return underlying.numPages;
            },
            get rendererPid() {
                return underlying.rendererPid;
            },
            get rendererStartTime() {
                return underlying.rendererStartTime;
            },
            get engineIdentity() {
                return underlying.engineIdentity;
            },
            get stagedDir() {
                return underlying.stagedDir;
            },
            get sourceWitness() {
                return underlying.sourceWitness;
            },
            get isClosed() {
                return released || underlying.isClosed === true;
            },
            ...(underlying.probePage === undefined
                ? {}
                : {
                      probePage: async (request) => {
                          try {
                              return await underlying.probePage!(request);
                          } catch (error) {
                              markUnreusableIfClosed();
                              throw error;
                          }
                      },
                  }),
            renderPage: async (request) => {
                const hadPriorPages = underlying.getMetrics().pagesRendered > 0;
                try {
                    const result = await underlying.renderPage(request);
                    lastStagedPath = result.outputPath;
                    return result;
                } catch (error) {
                    markUnreusableIfClosed();
                    if (hadPriorPages && !disposed && error instanceof PdfRasterHostError && error.code === 'RANGE_LIMIT_EXCEEDED') {
                        await closeActive('Scan cleanup shared raster job range budget reached');
                        const reopened = await openUnderlyingJob(sharedOpenOpts, perPageSignal);
                        active = { key, job: reopened, reusable: true };
                        underlying = reopened;
                        try {
                            const retryResult = await underlying.renderPage(request);
                            lastStagedPath = retryResult.outputPath;
                            return retryResult;
                        } catch (retryError) {
                            markUnreusableIfClosed();
                            throw retryError;
                        }
                    }
                    throw error;
                }
            },
            getMetrics: () => underlying.getMetrics(),
            close: async (closeOpts = {}): Promise<IPdfRasterCloseResult> => {
                markUnreusableIfClosed();
                if (closeOpts.keepStagedOutputs !== true) {
                    await cleanupLastStaged();
                    releaseOnce();
                }
                return {
                    terminationProven: true,
                    closeDurationMs: 0,
                    scratchRemoved: false,
                    stagedDir: underlying.stagedDir,
                };
            },
            cleanupStagedOutputs: async () => {
                markUnreusableIfClosed();
                await cleanupLastStaged();
                releaseOnce();
            },
        };
        return leasedJob;
    };

    return {
        openRasterJob: openPooledJob,
        dispose: async (reason = 'Scan cleanup shared host raster pool disposed'): Promise<void> => {
            disposed = true;
            const releaseSlot = await acquireSlot(undefined, true);
            try {
                await closeActive(reason);
            } finally {
                releaseSlot();
            }
        },
    };
}
