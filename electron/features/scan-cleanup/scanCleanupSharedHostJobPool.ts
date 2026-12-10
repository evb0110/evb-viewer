import {rm} from 'node:fs/promises';
import {openPdfRasterJob, type IOpenPdfRasterJobOptions, type IPdfRasterCloseResult, type IPdfRasterJob} from '@electron/pdf/pdfRasterHost';
import {markUnprovenNativeTermination} from '@electron/utils/nativeTerminationProof';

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
}): IScanCleanupSharedHostJobPool {
    const baseOpenJob = poolOptions?.openRasterJob ?? openPdfRasterJob;
    let active: {key: string; job: IPdfRasterJob} | null = null;
    let disposed = false;
    let lockTail: Promise<void> = Promise.resolve();

    const closeActive = async (reason: string) => {
        if (active === null) {
            return;
        }
        const {job} = active;
        active = null;
        const closeResult = await job.close({
            keepStagedOutputs: false,
            reason,
        });
        if (closeResult.terminationProven !== true) {
            const detail = `Hidden PDF raster renderer exit was not proven (${reason})`;
            throw markUnprovenNativeTermination(new Error(detail), detail);
        }
    };

    const acquireSlot = async (signal: AbortSignal | undefined): Promise<() => void> => {
        signal?.throwIfAborted();
        poolOptions?.signal?.throwIfAborted();
        const prev = lockTail;
        let release!: () => void;
        lockTail = new Promise<void>((resolve) => {
            release = resolve;
        });
        await prev;
        try {
            signal?.throwIfAborted();
            poolOptions?.signal?.throwIfAborted();
        } catch (error) {
            release();
            throw error;
        }
        return release;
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

        let underlying: IPdfRasterJob;
        try {
            if (disposed) {
                throw new Error('Scan cleanup shared host raster pool is disposed');
            }
            const witness = openOpts.expectedSourceWitness;
            const witnessKey =
                witness === undefined
                    ? ''
                    : `${String(witness.dev)}:${String(witness.ino)}:${String(witness.size)}:${String(witness.mtimeNs)}`;
            const key = `${openOpts.sourcePath}\u0000${openOpts.revisionId ?? ''}\u0000${witnessKey}\u0000${openOpts.limitPreset ?? ''}`;
            if (active !== null && (active.key !== key || active.job.isClosed === true)) {
                await closeActive('Scan cleanup shared raster job recycled');
            }
            if (active === null) {
                // Omit per-page tightened `limits` so pages with slightly varying
                // dimensions within the same `limitPreset` share one open host job;
                // each page still enforces its own bounds in `renderScanCleanupHostPage`.
                const {limits: _perPageLimits, signal: _perPageSignal, ...sharedOpenOpts} = openOpts;
                const opened = await baseOpenJob({
                    ...sharedOpenOpts,
                    ...(poolOptions?.signal === undefined ? {} : {signal: poolOptions.signal}),
                });
                active = {key, job: opened};
            }
            underlying = active.job;
        } catch (error) {
            releaseOnce();
            throw error;
        }

        let lastStagedPath: string | null = null;
        const clearIfClosed = () => {
            if (active?.job === underlying && underlying.isClosed === true) {
                active = null;
            }
        };
        const cleanupLastStaged = async () => {
            if (lastStagedPath !== null) {
                const pathToRemove = lastStagedPath;
                lastStagedPath = null;
                await rm(pathToRemove, {force: true}).catch(() => undefined);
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
                              clearIfClosed();
                              throw error;
                          }
                      },
                  }),
            renderPage: async (request) => {
                try {
                    const result = await underlying.renderPage(request);
                    lastStagedPath = result.outputPath;
                    return result;
                } catch (error) {
                    clearIfClosed();
                    throw error;
                }
            },
            getMetrics: () => underlying.getMetrics(),
            close: async (closeOpts = {}): Promise<IPdfRasterCloseResult> => {
                clearIfClosed();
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
                clearIfClosed();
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
            const releaseSlot = await acquireSlot(undefined);
            try {
                await closeActive(reason);
            } finally {
                releaseSlot();
            }
        },
    };
}
