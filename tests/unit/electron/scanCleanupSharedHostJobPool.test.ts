import { mkdtemp, rm } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { describe, expect, it, vi } from 'vitest';
import { PdfRasterHostError, type IPdfRasterJob } from '@electron/pdf/pdfRasterHost';
import { createScanCleanupSharedHostJobPool } from '@electron/features/scan-cleanup/scanCleanupSharedHostJobPool';
import { getUnprovenNativeTerminationDetail } from '@electron/utils/nativeTerminationProof';

function createFakeRasterJob(
    stagedDir: string,
    options: {
        terminationProven?: boolean;
        uniqueReadBytesPerPage?: number;
        failOnPage?: { page: number; error: Error; markClosed?: boolean };
    } = {},
) {
    let closed = false;
    let activeRenders = 0;
    let maxConcurrentRenders = 0;
    let pagesRendered = 0;
    let uniqueReadBytes = 0;
    const closeSpy = vi.fn(async () => {
        closed = true;
        return {
            terminationProven: options.terminationProven ?? true,
            closeDurationMs: 1,
            scratchRemoved: true,
            stagedDir,
        };
    });
    const renderPageSpy = vi.fn(async (req: Parameters<IPdfRasterJob['renderPage']>[0]) => {
        activeRenders += 1;
        maxConcurrentRenders = Math.max(maxConcurrentRenders, activeRenders);
        await Promise.resolve();
        await Promise.resolve();
        activeRenders -= 1;
        if (options.failOnPage !== undefined && req.page === options.failOnPage.page) {
            if (options.failOnPage.markClosed === true) {
                closed = true;
            }
            throw options.failOnPage.error;
        }
        pagesRendered += 1;
        uniqueReadBytes += options.uniqueReadBytesPerPage ?? 0;
        return {
            seq: req.page,
            page: req.page,
            outputPath: join(stagedDir, `page-${String(req.page)}.ppm`),
            width: 100,
            height: 100,
            channels: 3 as const,
            format: 'P6' as const,
            bytes: 30_000,
            headerBytes: 15,
            renderDurationMs: 5,
            downloadDurationMs: 2,
            verifyDurationMs: 1,
            totalDurationMs: 10,
            rendererWorkingSetKb: null,
        };
    });
    const job: IPdfRasterJob = {
        jobId: 'fake-job',
        revisionId: 'rev-1',
        numPages: 10,
        rendererPid: 1234,
        rendererStartTime: '2026-12-10T00:00:00Z',
        engineIdentity: 'fake-engine',
        stagedDir,
        sourceWitness: { dev: '1', ino: '2', size: '100', mtimeNs: '3' },
        get isClosed() {
            return closed;
        },
        renderPage: renderPageSpy,
        getMetrics: () => ({
            jobId: 'fake-job',
            rendererPid: 1234,
            rendererStartTime: '2026-12-10T00:00:00Z',
            engineIdentity: 'fake-engine',
            rangeRequests: pagesRendered,
            aggregateReadBytes: uniqueReadBytes,
            uniqueReadBytes,
            pagesRendered,
            peakScratchReservedBytes: 0,
            peakRendererWorkingSetKb: 0,
            openDurationMs: 1,
            closeDurationMs: null,
            terminationProven: null,
        }),
        close: closeSpy,
        cleanupStagedOutputs: vi.fn(async () => undefined),
    };
    return {
        job,
        closeSpy,
        renderPageSpy,
        markClosed: () => {
            closed = true;
        },
        getMaxConcurrentRenders: () => maxConcurrentRenders,
    };
}

const witness = { dev: '1', ino: '2', size: '100', mtimeNs: '3' };

function makeOpenOpts(stagedDir: string, page: number, signal?: AbortSignal) {
    return {
        sourcePath: join(stagedDir, 'book.pdf'),
        revisionId: 'rev-1',
        expectedSourceWitness: witness,
        limitPreset: 'scanCleanupBasePreview' as const,
        limits: { maxPixels: 1_000_000 + page, maxDimensionPx: 4_000 },
        ...(signal === undefined ? {} : { signal }),
    };
}

function makeRenderRequest(page: number) {
    return {
        page,
        box: { xPoints: 0, yPoints: 0, widthPoints: 100, heightPoints: 100 },
        rotation: 0 as const,
        userUnit: 1,
        dpi: 150,
    };
}

describe('createScanCleanupSharedHostJobPool', () => {
    it('reuses a single underlying pdfRasterHost job and serializes concurrent page renders until dispose', async () => {
        const tempDir = await mkdtemp(join(tmpdir(), 'evb-shared-host-pool-'));
        try {
            const fake = createFakeRasterJob(tempDir);
            const openSpy = vi.fn(async () => fake.job);
            const pool = createScanCleanupSharedHostJobPool({ openRasterJob: openSpy });

            const renderOne = async (page: number) => {
                const job = await pool.openRasterJob(makeOpenOpts(tempDir, page));
                await job.renderPage(makeRenderRequest(page));
                const closeRes = await job.close({ keepStagedOutputs: true });
                expect(closeRes.terminationProven).toBe(true);
                await job.cleanupStagedOutputs();
            };

            await Promise.all([renderOne(1), renderOne(2), renderOne(3)]);

            expect(openSpy).toHaveBeenCalledTimes(1);
            expect(fake.renderPageSpy).toHaveBeenCalledTimes(3);
            expect(fake.getMaxConcurrentRenders()).toBe(1);
            expect(fake.closeSpy).not.toHaveBeenCalled();

            await pool.dispose('done');
            expect(fake.closeSpy).toHaveBeenCalledTimes(1);
        } finally {
            await rm(tempDir, { recursive: true, force: true });
        }
    });

    it('recycles proactively at the unique-read budget and retries once on RANGE_LIMIT_EXCEEDED after prior pages', async () => {
        const tempDir = await mkdtemp(join(tmpdir(), 'evb-shared-host-pool-'));
        try {
            const first = createFakeRasterJob(tempDir, {
                uniqueReadBytesPerPage: 10,
                failOnPage: {
                    page: 2,
                    error: new PdfRasterHostError('range', 'RANGE_LIMIT_EXCEEDED', 'budget exceeded'),
                },
            });
            const second = createFakeRasterJob(tempDir, { uniqueReadBytesPerPage: 120 });
            const third = createFakeRasterJob(tempDir, { uniqueReadBytesPerPage: 10 });
            const jobs = [first.job, second.job, third.job];
            const openSpy = vi.fn(async () => jobs.shift()!);
            const pool = createScanCleanupSharedHostJobPool({
                openRasterJob: openSpy,
                recycleUniqueBytes: 100,
            });

            const j1 = await pool.openRasterJob(makeOpenOpts(tempDir, 1));
            await j1.renderPage(makeRenderRequest(1));
            await j1.close();

            // Page 2 hits RANGE_LIMIT_EXCEEDED on the reused job -> pool recycles and retries on `second`.
            const j2 = await pool.openRasterJob(makeOpenOpts(tempDir, 2));
            await j2.renderPage(makeRenderRequest(2));
            await j2.close();

            expect(first.closeSpy).toHaveBeenCalledTimes(1);
            expect(second.renderPageSpy).toHaveBeenCalledTimes(1);

            // Page 3 sees `second` at 120 >= 100 unique bytes -> recycles proactively to `third`.
            const j3 = await pool.openRasterJob(makeOpenOpts(tempDir, 3));
            await j3.renderPage(makeRenderRequest(3));
            await j3.close();

            expect(second.closeSpy).toHaveBeenCalledTimes(1);
            expect(third.renderPageSpy).toHaveBeenCalledTimes(1);
            expect(openSpy).toHaveBeenCalledTimes(3);

            await pool.dispose('done');
            expect(third.closeSpy).toHaveBeenCalledTimes(1);
        } finally {
            await rm(tempDir, { recursive: true, force: true });
        }
    });

    it('preserves unproven termination on revoked jobs and still closes during dispose after pool abort', async () => {
        const tempDir = await mkdtemp(join(tmpdir(), 'evb-shared-host-pool-'));
        try {
            const poolAbort = new AbortController();
            const fake = createFakeRasterJob(tempDir, {
                terminationProven: false,
                failOnPage: {
                    page: 2,
                    error: new PdfRasterHostError('render', 'RENDERER_CRASHED', 'crashed'),
                    markClosed: true,
                },
            });
            const openSpy = vi.fn(async () => fake.job);
            const pool = createScanCleanupSharedHostJobPool({
                openRasterJob: openSpy,
                signal: poolAbort.signal,
            });

            const j1 = await pool.openRasterJob(makeOpenOpts(tempDir, 1));
            await j1.renderPage(makeRenderRequest(1));
            await j1.close();

            const j2 = await pool.openRasterJob(makeOpenOpts(tempDir, 2));
            await expect(j2.renderPage(makeRenderRequest(2))).rejects.toThrow('crashed');
            await j2.close();

            poolAbort.abort(new Error('user canceled'));
            let disposeError: unknown;
            try {
                await pool.dispose('canceled');
            } catch (error) {
                disposeError = error;
            }
            expect(fake.closeSpy).toHaveBeenCalledTimes(1);
            expect(getUnprovenNativeTerminationDetail(disposeError)).toBeDefined();
        } finally {
            await rm(tempDir, { recursive: true, force: true });
        }
    });

    it('honors per-page abort during startup without canceling the reused job later', async () => {
        const tempDir = await mkdtemp(join(tmpdir(), 'evb-shared-host-pool-'));
        try {
            const fake = createFakeRasterJob(tempDir);
            let receivedSignal: AbortSignal | undefined;
            const openSpy = vi.fn(async (opts: Parameters<IPdfRasterJob['close']>[0] & { signal?: AbortSignal }) => {
                receivedSignal = opts.signal;
                return fake.job;
            });
            const pool = createScanCleanupSharedHostJobPool({ openRasterJob: openSpy as never });

            const page1Abort = new AbortController();
            const j1 = await pool.openRasterJob(makeOpenOpts(tempDir, 1, page1Abort.signal));
            await j1.renderPage(makeRenderRequest(1));
            await j1.close();

            // Aborting page 1's timer after open completes must not abort the pooled job's signal.
            page1Abort.abort(new Error('page 1 timer cleaned up'));
            expect(receivedSignal?.aborted).toBe(false);

            await pool.dispose('done');
            expect(fake.closeSpy).toHaveBeenCalledTimes(1);
        } finally {
            await rm(tempDir, { recursive: true, force: true });
        }
    });
});
