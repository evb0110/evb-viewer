import { mkdtemp, rm, stat, writeFile } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { afterEach, describe, expect, it, vi } from 'vitest';
import { createScanCleanupHostRasterBatchRenderer } from '@electron/features/scan-cleanup/public/createScanCleanupRasterBatchRenderer';
import { markUnprovenNativeTermination } from '@electron/utils/nativeTerminationProof';

const PPM = Buffer.concat([Buffer.from('P6\n1 1\n255\n', 'ascii'), Buffer.from([12, 34, 56])]);
const roots: string[] = [];

afterEach(async () => {
    await Promise.all(
        roots.splice(0).map((root) =>
            rm(root, {
                force: true,
                recursive: true,
            }),
        ),
    );
});

describe('scan cleanup host raster batch renderer', () => {
    it('renders host raster batches one verified file at a time, bounds 1,024-page scratch, allows single 160 MP P6 within 1 GiB, rolls back on failure, and keeps scratch on K1 unproven abort', async () => {
        const root = await mkdtemp(join(tmpdir(), 'scan-cleanup-host-batch-'));
        roots.push(root);

        // 1. 1,024-page logical window cannot retain 1,024 large P6 files (> 1 GiB) on disk.
        const rejectBatch = createScanCleanupHostRasterBatchRenderer({
            getAvailableScratchBytes: async () => 16 * 1024 * 1024 * 1024,
            renderHostPage: vi.fn(),
        });
        const largeWindowTargets = Array.from({ length: 1_024 }, (_, index) => ({
            pageNumber: index + 1,
            outputPath: join(root, `win-${String(index + 1)}.ppm`),
            limits: {
                expectedWidthPx: 800,
                expectedHeightPx: 1_000,
                maxDimensionPx: 10_000,
                maxPixels: 10_000_000,
            },
        }));
        await expect(
            rejectBatch({
                dpi: 150,
                log: vi.fn(),
                signal: new AbortController().signal,
                sourcePdfPath: join(root, 'source.pdf'),
                targets: largeWindowTargets,
            }),
        ).rejects.toMatchObject({ code: 'insufficient-scratch' });

        // 2. Single 160 MP B&W render (10,000 x 16,000 = 480 MB P6) is admitted within 1 GiB scratch budget.
        let single160Calls = 0;
        const single160Batch = createScanCleanupHostRasterBatchRenderer({
            getAvailableScratchBytes: async () => 1024 * 1024 * 1024,
            renderHostPage: vi.fn(async (req) => {
                single160Calls += 1;
                await writeFile(req.outputPath, PPM);
                return {
                    backend: 'host' as const,
                    grid: 'cropbox' as const,
                    box: { xPoints: 0, yPoints: 0, widthPoints: 100, heightPoints: 160 },
                    rotation: 0 as const,
                    userUnit: 1,
                    physicalDpi: req.physicalDpi,
                    width: 10_000,
                    height: 16_000,
                    format: 'ppm' as const,
                };
            }),
        });
        const single160Res = await single160Batch({
            dpi: 300,
            log: vi.fn(),
            signal: new AbortController().signal,
            sourcePdfPath: join(root, 'clean160.pdf'),
            targets: [
                {
                    pageNumber: 1,
                    outputPath: join(root, 'single-160mp.ppm'),
                    limits: {
                        expectedWidthPx: 10_000,
                        expectedHeightPx: 16_000,
                        maxDimensionPx: 32_768,
                        maxPixels: 160_000_000,
                    },
                },
            ],
        });
        expect(single160Calls).toBe(1);
        expect(single160Res).toEqual([{ pageNumber: 1, width: 10_000, height: 16_000 }]);

        // 3. All-or-nothing rollback removes page 1 when page 2 fails normally.
        const page1Path = join(root, 'rollback-1.ppm');
        const page2Path = join(root, 'rollback-2.ppm');
        const renderedPages: number[] = [];
        const rollbackBatch = createScanCleanupHostRasterBatchRenderer({
            getAvailableScratchBytes: async () => 1024 * 1024 * 1024,
            renderHostPage: vi.fn(async (req) => {
                if (req.pageNumber === 1) {
                    await writeFile(req.outputPath, PPM);
                    return {
                        backend: 'exact-scan' as const,
                        grid: 'cropbox' as const,
                        box: { xPoints: 0, yPoints: 0, widthPoints: 10, heightPoints: 10 },
                        rotation: 0 as const,
                        userUnit: 1,
                        physicalDpi: 150,
                        width: 1,
                        height: 1,
                        format: 'ppm' as const,
                    };
                }
                throw new Error('page 2 failed');
            }),
        });
        await expect(
            rollbackBatch({
                dpi: 150,
                log: vi.fn(),
                signal: new AbortController().signal,
                sourcePdfPath: join(root, 'source.pdf'),
                onPageRendered: (page) => renderedPages.push(page),
                targets: [
                    {
                        pageNumber: 1,
                        outputPath: page1Path,
                        limits: { expectedWidthPx: 1, expectedHeightPx: 1, maxDimensionPx: 100, maxPixels: 10_000 },
                    },
                    {
                        pageNumber: 2,
                        outputPath: page2Path,
                        limits: { expectedWidthPx: 1, expectedHeightPx: 1, maxDimensionPx: 100, maxPixels: 10_000 },
                    },
                ],
            }),
        ).rejects.toThrow('page 2 failed');
        expect(renderedPages).toEqual([1]);
        await expect(stat(page1Path)).rejects.toMatchObject({ code: 'ENOENT' });

        // 4. K1 unproven termination on page 2 retains page 1 scratch until late proof resolves true.
        const k1Page1Path = join(root, 'k1-1.ppm');
        const k1Page2Path = join(root, 'k1-2.ppm');
        const lateProof = Promise.withResolvers<boolean>();
        const k1Batch = createScanCleanupHostRasterBatchRenderer({
            getAvailableScratchBytes: async () => 1024 * 1024 * 1024,
            renderHostPage: vi.fn(async (req, opts) => {
                if (req.pageNumber === 1) {
                    await writeFile(req.outputPath, PPM);
                    return {
                        backend: 'host' as const,
                        grid: 'cropbox' as const,
                        box: { xPoints: 0, yPoints: 0, widthPoints: 10, heightPoints: 10 },
                        rotation: 0 as const,
                        userUnit: 1,
                        physicalDpi: 150,
                        width: 1,
                        height: 1,
                        format: 'ppm' as const,
                    };
                }
                opts?.onTerminationProof?.(lateProof.promise);
                throw markUnprovenNativeTermination(new Error('batch publish teardown unproven'), 'host teardown unproven');
            }),
        });
        await expect(
            k1Batch({
                dpi: 150,
                log: vi.fn(),
                signal: new AbortController().signal,
                sourcePdfPath: join(root, 'source.pdf'),
                targets: [
                    {
                        pageNumber: 1,
                        outputPath: k1Page1Path,
                        limits: { expectedWidthPx: 1, expectedHeightPx: 1, maxDimensionPx: 100, maxPixels: 10_000 },
                    },
                    {
                        pageNumber: 2,
                        outputPath: k1Page2Path,
                        limits: { expectedWidthPx: 1, expectedHeightPx: 1, maxDimensionPx: 100, maxPixels: 10_000 },
                    },
                ],
            }),
        ).rejects.toThrow('batch publish teardown unproven');
        // Scratch stays intact while proof is pending.
        expect((await stat(k1Page1Path)).isFile()).toBe(true);
        lateProof.resolve(true);
        await vi.waitFor(async () => {
            await expect(stat(k1Page1Path)).rejects.toMatchObject({ code: 'ENOENT' });
        });

        // 5. S2: Page 2 renders successfully into host staging, then job.close() fails K1 TERMINATION_UNPROVEN ->
        //    page 2 MUST NOT be published at targetPath, host staging MUST be preserved, and page 1 waits for late proof.
        const { renderScanCleanupHostPage } = await import('@electron/features/scan-cleanup/scanCleanupHostRaster');
        const { PdfRasterHostError } = await import('@electron/pdf/pdfRasterHost');
        const s2SourcePdf = join(root, 's2-source.pdf');
        await writeFile(s2SourcePdf, '%PDF-1.7\n');
        const s2Page1Path = join(root, 's2-page-1.ppm');
        const s2Page2Path = join(root, 's2-page-2.ppm');
        const s2Page1Staged = join(root, 's2-staged-1.ppm');
        const s2Page2Staged = join(root, 's2-staged-2.ppm');
        const s2LateProof = Promise.withResolvers<boolean>();
        let s2Page1CleanupCalled = false;
        let s2Page2CleanupCalled = false;
        const s2Batch = createScanCleanupHostRasterBatchRenderer({
            getAvailableScratchBytes: async () => 1024 * 1024 * 1024,
            renderHostPage: (req, opts) =>
                renderScanCleanupHostPage(req, {
                    ...opts,
                    pageOpsWasmPath: null,
                    openRasterJob: vi.fn(async () => {
                        const isPage2 = req.pageNumber === 2;
                        const stagedPath = isPage2 ? s2Page2Staged : s2Page1Staged;
                        return {
                            jobId: `s2-job-${String(req.pageNumber)}`,
                            revisionId: 'rev-s2',
                            numPages: 2,
                            rendererPid: 1234,
                            rendererStartTime: '1000',
                            engineIdentity: 'pdfjs-test',
                            stagedDir: root,
                            sourceWitness: { dev: '1', ino: '1', size: '9', mtimeNs: '1' },
                            renderPage: vi.fn(async () => {
                                await writeFile(stagedPath, PPM);
                                return {
                                    seq: 1,
                                    page: req.pageNumber,
                                    outputPath: stagedPath,
                                    width: 1,
                                    height: 1,
                                    channels: 3 as const,
                                    format: 'P6' as const,
                                    bytes: PPM.byteLength,
                                    headerBytes: 11,
                                    renderDurationMs: 1,
                                    downloadDurationMs: 1,
                                    verifyDurationMs: 1,
                                    totalDurationMs: 3,
                                    rendererWorkingSetKb: null,
                                };
                            }),
                            getMetrics: vi.fn(),
                            close: vi.fn(async (closeOpts?: { keepStagedOutputs?: boolean }) => {
                                expect(closeOpts?.keepStagedOutputs).toBe(true);
                                if (isPage2) {
                                    opts?.onTerminationProof?.(s2LateProof.promise);
                                    throw new PdfRasterHostError('close', 'TERMINATION_UNPROVEN', 'page 2 close unproven');
                                }
                                return {
                                    terminationProven: true,
                                    closeDurationMs: 1,
                                    scratchRemoved: false,
                                    stagedDir: root,
                                };
                            }),
                            cleanupStagedOutputs: vi.fn(async () => {
                                if (isPage2) {
                                    s2Page2CleanupCalled = true;
                                } else {
                                    s2Page1CleanupCalled = true;
                                }
                            }),
                        };
                    }) as never,
                }),
        });

        const pageGeometriesByPage = new Map([
            [1, { pageNumber: 1, xPoints: 0, yPoints: 0, widthPoints: 0.48, heightPoints: 0.48, rotation: 0, userUnit: 1 }],
            [2, { pageNumber: 2, xPoints: 0, yPoints: 0, widthPoints: 0.48, heightPoints: 0.48, rotation: 0, userUnit: 1 }],
        ]);
        await expect(
            s2Batch({
                dpi: 150,
                log: vi.fn(),
                signal: new AbortController().signal,
                sourcePdfPath: s2SourcePdf,
                pageGeometriesByPage,
                targets: [
                    {
                        pageNumber: 1,
                        outputPath: s2Page1Path,
                        limits: { expectedWidthPx: 1, expectedHeightPx: 1, maxDimensionPx: 100, maxPixels: 10_000 },
                    },
                    {
                        pageNumber: 2,
                        outputPath: s2Page2Path,
                        limits: { expectedWidthPx: 1, expectedHeightPx: 1, maxDimensionPx: 100, maxPixels: 10_000 },
                    },
                ],
            }),
        ).rejects.toThrow('page 2 close unproven');

        // Page 1 completed & cleaned its staging; page 1 published target stays intact until late proof resolves.
        expect(s2Page1CleanupCalled).toBe(true);
        expect((await stat(s2Page1Path)).isFile()).toBe(true);
        // Page 2 MUST NOT have been published to targetPath, and its host staging MUST be preserved (K1).
        await expect(stat(s2Page2Path)).rejects.toMatchObject({ code: 'ENOENT' });
        expect((await stat(s2Page2Staged)).isFile()).toBe(true);
        expect(s2Page2CleanupCalled).toBe(false);

        s2LateProof.resolve(true);
        await vi.waitFor(async () => {
            await expect(stat(s2Page1Path)).rejects.toMatchObject({ code: 'ENOENT' });
        });
    });
});
