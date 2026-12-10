import {describe, expect, it, vi} from 'vitest';
import type {IPdfRasterJob} from '@electron/pdf/pdfRasterHost';
import {createScanCleanupSharedHostJobPool} from '@electron/features/scan-cleanup/scanCleanupSharedHostJobPool';

function createFakeRasterJob(overrides: Partial<IPdfRasterJob> = {}) {
    let closed = false;
    let activeRenders = 0;
    let maxConcurrentRenders = 0;
    const closeSpy = vi.fn(async () => {
        closed = true;
        return {
            terminationProven: true,
            closeDurationMs: 1,
            scratchRemoved: true,
            stagedDir: '/tmp/fake-staged',
        };
    });
    const renderPageSpy = vi.fn(async (req: Parameters<IPdfRasterJob['renderPage']>[0]) => {
        activeRenders += 1;
        maxConcurrentRenders = Math.max(maxConcurrentRenders, activeRenders);
        await Promise.resolve();
        await Promise.resolve();
        activeRenders -= 1;
        return {
            seq: req.page,
            page: req.page,
            outputPath: `/tmp/fake-staged/page-${String(req.page)}.ppm`,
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
        stagedDir: '/tmp/fake-staged',
        sourceWitness: {dev: '1', ino: '2', size: '100', mtimeNs: '3'},
        get isClosed() {
            return closed;
        },
        renderPage: renderPageSpy,
        getMetrics: () => ({
            jobId: 'fake-job',
            rendererPid: 1234,
            rendererStartTime: '2026-12-10T00:00:00Z',
            engineIdentity: 'fake-engine',
            rangeRequests: 0,
            aggregateReadBytes: 0,
            uniqueReadBytes: 0,
            pagesRendered: renderPageSpy.mock.calls.length,
            peakScratchReservedBytes: 0,
            peakRendererWorkingSetKb: 0,
            openDurationMs: 1,
            closeDurationMs: null,
            terminationProven: null,
        }),
        close: closeSpy,
        cleanupStagedOutputs: vi.fn(async () => undefined),
        ...overrides,
    };
    return {
        job,
        closeSpy,
        renderPageSpy,
        getMaxConcurrentRenders: () => maxConcurrentRenders,
    };
}

describe('createScanCleanupSharedHostJobPool', () => {
    it('reuses a single underlying pdfRasterHost job and serializes concurrent page renders until dispose', async () => {
        const fake = createFakeRasterJob();
        const openSpy = vi.fn(async () => fake.job);
        const pool = createScanCleanupSharedHostJobPool({openRasterJob: openSpy});

        const witness = {dev: '1', ino: '2', size: '100', mtimeNs: '3'};
        const renderOne = async (page: number) => {
            const job = await pool.openRasterJob({
                sourcePath: '/tmp/book.pdf',
                revisionId: 'rev-1',
                expectedSourceWitness: witness,
                limitPreset: 'scanCleanupBasePreview',
                limits: {maxPixels: 1_000_000 + page, maxDimensionPx: 4_000},
            });
            await job.renderPage({
                page,
                box: {xPoints: 0, yPoints: 0, widthPoints: 100, heightPoints: 100},
                rotation: 0,
                userUnit: 1,
                dpi: 150,
            });
            const closeRes = await job.close({keepStagedOutputs: true});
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
    });
});
