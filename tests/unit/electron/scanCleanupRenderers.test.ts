import { beforeEach, describe, expect, it, onTestFinished, vi } from 'vitest';
import { join } from 'node:path';
import { tmpdir } from 'node:os';
import type * as FsPromises from 'node:fs/promises';
import { decodePng as decode } from '@scripts/lib/raster-io-codec.mjs';
import type * as RasterLayerDimensions from '@evb/scan-cleanup/core/rasterLayerDimensions';
import { createScanCleanupRenderers } from '@evb/scan-cleanup/adapters/createScanCleanupRenderers';

const mocks = vi.hoisted(() => ({
    readPngDimensions: vi.fn(),
    readPpmDimensions: vi.fn(),
    rm: vi.fn(),
    stat: vi.fn(),
    writePngFromPpm: vi.fn(),
}));

vi.mock('@evb/scan-cleanup/core/rasterLayerDimensions', () => ({
    readPngDimensions: mocks.readPngDimensions,
    readPpmDimensions: mocks.readPpmDimensions,
    writePngFromPpm: mocks.writePngFromPpm,
}));
vi.mock('node:fs/promises', async () => {
    const actual = await vi.importActual<typeof FsPromises>('node:fs/promises');
    return {
        ...actual,
        rm: mocks.rm,
        stat: mocks.stat,
    };
});

describe('createScanCleanupRenderers', () => {
    beforeEach(() => {
        vi.clearAllMocks();
        mocks.rm.mockResolvedValue(undefined);
        mocks.stat.mockResolvedValue({ isFile: () => true });
        mocks.readPngDimensions.mockResolvedValue({
            width: 1,
            height: 1,
            isColor: true,
        });
        mocks.readPpmDimensions.mockResolvedValue({
            width: 1,
            height: 1,
            isColor: true,
        });
        mocks.writePngFromPpm.mockResolvedValue({
            width: 1,
            height: 1,
        });
    });

    // Poppler's PNG writer is fixed at maximum zlib compression, which costs a
    // smooth scanned page tens of seconds. A PNG caller gets Poppler's PPM
    // pixels, losslessly, from the app's fast encode.
    it('renders a PNG caller through Poppler PPM and keeps every pixel', async () => {
        const actualFs = await vi.importActual<typeof FsPromises>('node:fs/promises');
        const actualRaster = await vi.importActual<typeof RasterLayerDimensions>('@evb/scan-cleanup/core/rasterLayerDimensions');
        mocks.writePngFromPpm.mockImplementation(actualRaster.writePngFromPpm);
        mocks.rm.mockImplementation(actualFs.rm);
        const root = await actualFs.mkdtemp(join(tmpdir(), 'scan-cleanup-renderers-'));
        try {
            const runCommand = vi.fn(async (_binary: string, args: string[]) => {
                await actualFs.writeFile(
                    `${args.at(-1)!}.ppm`,
                    Buffer.concat([Buffer.from('P6\n2 1\n255\n', 'ascii'), Buffer.from([200, 10, 20, 30, 40, 250])]),
                );
                return {
                    exitCode: 0,
                    stderr: '',
                    stdout: '',
                };
            });
            const { renderPage } = createScanCleanupRenderers(runCommand);
            const controller = new AbortController();

            await renderPage(
                { pdftoppmBinary: '/bin/pdftoppm' },
                vi.fn(),
                1,
                '/tmp/source.pdf',
                join(root, 'page.png'),
                300,
                undefined,
                controller.signal,
                undefined,
                {
                    expectedWidthPx: 2,
                    expectedHeightPx: 1,
                    maxDimensionPx: 100,
                    maxPixels: 100,
                },
            );

            expect(runCommand).toHaveBeenCalledWith(
                '/bin/pdftoppm',
                ['-cropbox', '-r', '300', '-f', '1', '-l', '1', '-singlefile', '/tmp/source.pdf', join(root, 'page')],
                expect.objectContaining({ signal: controller.signal }),
            );
            const image = decode(await actualFs.readFile(join(root, 'page.png')));
            expect({
                width: image.width,
                height: image.height,
                channels: image.channels,
                pixels: [...image.data],
            }).toEqual({
                width: 2,
                height: 1,
                channels: 3,
                pixels: [200, 10, 20, 30, 40, 250],
            });
            await expect(actualFs.stat(join(root, 'page.ppm'))).rejects.toMatchObject({ code: 'ENOENT' });
        } finally {
            await actualFs.rm(root, {
                force: true,
                recursive: true,
            });
        }
    });

    it('preserves a command failure when partial-output removal also fails', async () => {
        const rendererError = new Error('pdftoppm failed after opening the output');
        const runCommand = vi.fn().mockRejectedValue(rendererError);
        mocks.rm.mockRejectedValue(new Error('cleanup failed'));
        const { renderPage } = createScanCleanupRenderers(runCommand);

        await expect(renderPage({ pdftoppmBinary: '/bin/pdftoppm' }, vi.fn(), 1, '/tmp/source.pdf', '/tmp/page.png', 300)).rejects.toBe(
            rendererError,
        );
    });

    // Poppler writes the PPM a PNG is encoded from. A render that fails after
    // writing part of it must not leave that file behind its PNG caller.
    it('removes both partial raster files after a failed render', async () => {
        const fs = await vi.importActual<typeof FsPromises>('node:fs/promises');
        mocks.rm.mockImplementation(fs.rm);
        const root = await fs.mkdtemp(join(tmpdir(), 'scan-cleanup-partial-'));
        try {
            const png = join(root, 'page.png');
            const ppm = join(root, 'page.ppm');
            const failure = new Error('render failed after writing pixels');
            const runCommand = async () => {
                await fs.writeFile(png, 'partial PNG');
                await fs.writeFile(ppm, 'partial PPM');
                throw failure;
            };
            const { renderPage } = createScanCleanupRenderers(runCommand);
            await expect(renderPage({ pdftoppmBinary: '/bin/pdftoppm' }, vi.fn(), 1, '/source.pdf', png, 300)).rejects.toBe(failure);
            expect(await fs.readdir(root)).toEqual([]);
        } finally {
            await fs.rm(root, {
                force: true,
                recursive: true,
            });
        }
    });

    it.each([false, true])('publishes exact PPM bytes or removes an oversized output (oversized=%s)', async (oversized) => {
        const fs = await vi.importActual<typeof FsPromises>('node:fs/promises');
        const raster = await vi.importActual<typeof RasterLayerDimensions>('@evb/scan-cleanup/core/rasterLayerDimensions');
        mocks.rm.mockImplementation(fs.rm);
        mocks.stat.mockImplementation(fs.stat);
        mocks.readPpmDimensions.mockImplementation(raster.readPpmDimensions);
        const root = await fs.mkdtemp(join(tmpdir(), 'scan-cleanup-ppm-'));
        try {
            const output = join(root, 'page.ppm');
            const bytes = Buffer.concat([Buffer.from('P6\n2 1\n255\n'), Buffer.from([200, 10, 20, 30, 40, 250])]);
            const runCommand = async (_command: string, args: string[]) => {
                await fs.writeFile(`${args.at(-1)!}.ppm`, bytes);
                return {
                    exitCode: 0,
                    stdout: '',
                    stderr: '',
                };
            };
            const { renderPagePpm } = createScanCleanupRenderers(runCommand, {
                maxDimensionPx: oversized ? 1 : 10,
                maxPixels: oversized ? 1 : 10,
            });
            const result = renderPagePpm({ pdftoppmBinary: '/bin/pdftoppm' }, vi.fn(), 1, '/source.pdf', output, 300);
            if (oversized) {
                await expect(result).rejects.toThrow('PPM raster 2x1 exceeds limits');
                await expect(fs.stat(output)).rejects.toMatchObject({ code: 'ENOENT' });
            } else {
                await result;
                expect(await fs.readFile(output)).toEqual(bytes);
                expect(await raster.readPpmDimensions(output)).toMatchObject({
                    width: 2,
                    height: 1,
                });
            }
        } finally {
            await fs.rm(root, {
                force: true,
                recursive: true,
            });
        }
    });
});

describe('scanCleanupHostRaster (P2-10)', () => {
    const actualFsPromise = vi.importActual<typeof FsPromises>('node:fs/promises');
    const actualDimsPromise = vi.importActual<typeof RasterLayerDimensions>('@evb/scan-cleanup/core/rasterLayerDimensions');

    beforeEach(async () => {
        const actualFs = await actualFsPromise;
        const actualDims = await actualDimsPromise;
        vi.clearAllMocks();
        mocks.rm.mockImplementation((...args: Parameters<typeof actualFs.rm>) => actualFs.rm(...args));
        mocks.stat.mockImplementation((...args: Parameters<typeof actualFs.stat>) => actualFs.stat(...args));
        mocks.readPpmDimensions.mockImplementation((...args: Parameters<typeof actualDims.readPpmDimensions>) =>
            actualDims.readPpmDimensions(...args),
        );
        mocks.writePngFromPpm.mockImplementation((...args: Parameters<typeof actualDims.writePngFromPpm>) =>
            actualDims.writePngFromPpm(...args),
        );
    });

    it('resolves fractional CropBox, partial intersection, non-unit UserUnit, off-crop MediaBox derived view, and single-offset ROI edge checks', async () => {
        const actualFs = await actualFsPromise;
        const { composeScanCleanupHostRasterRoi, resolveScanCleanupHostPageGeometry } =
            await import('@evb/scan-cleanup/core/policy/scanCleanupRasterPolicy');
        const { renderScanCleanupHostPage } = await import('@electron/features/scan-cleanup/scanCleanupHostRaster');

        // 1. Non-unit UserUnit=2, physical DPI 72 passed ONCE (never doubled to 144).
        const userUnitPlan = resolveScanCleanupHostPageGeometry(
            {
                pageNumber: 1,
                xPoints: 0,
                yPoints: 0,
                widthPoints: 100,
                heightPoints: 50,
                rotation: 0,
                userUnit: 2,
            },
            72,
        );
        expect(userUnitPlan.physicalDpi).toBe(72);
        expect(userUnitPlan.userUnit).toBe(2);
        expect(userUnitPlan.expectedWidthPx).toBe(200);
        expect(userUnitPlan.expectedHeightPx).toBe(100);

        // 2. Fractional CropBox strictly inside MediaBox stays on 'cropbox' grid.
        const fractionalPlan = resolveScanCleanupHostPageGeometry(
            {
                pageNumber: 1,
                mediaXPoints: 0,
                mediaYPoints: 0,
                mediaWidthPoints: 200,
                mediaHeightPoints: 100,
                xPoints: 10.3,
                yPoints: 10.7,
                widthPoints: 100.4,
                heightPoints: 50.2,
                rotation: 0,
                userUnit: 1,
            },
            72,
        );
        expect(fractionalPlan.grid).toBe('cropbox');
        expect(fractionalPlan.box).toEqual({ xPoints: 10.3, yPoints: 10.7, widthPoints: 100.4, heightPoints: 50.2 });

        // 3. Partial CropBox intersection clips against MediaBox, and disjoint CropBox falls back to MediaBox.
        const partialPlan = resolveScanCleanupHostPageGeometry(
            {
                pageNumber: 1,
                mediaXPoints: 0,
                mediaYPoints: 0,
                mediaWidthPoints: 200,
                mediaHeightPoints: 100,
                xPoints: -20,
                yPoints: 10,
                widthPoints: 120,
                heightPoints: 80,
                rotation: 0,
                userUnit: 1,
            },
            72,
        );
        expect(partialPlan.grid).toBe('mediabox-slice');
        expect(partialPlan.slice).toEqual({ x: 0, y: 10, width: 100, height: 80 });

        const disjointPlan = resolveScanCleanupHostPageGeometry(
            {
                pageNumber: 1,
                mediaXPoints: 0,
                mediaYPoints: 0,
                mediaWidthPoints: 200,
                mediaHeightPoints: 100,
                xPoints: 300,
                yPoints: 300,
                widthPoints: 50,
                heightPoints: 50,
                rotation: 0,
                userUnit: 1,
            },
            72,
        );
        expect(disjointPlan.grid).toBe('mediabox');
        expect(disjointPlan.expectedWidthPx).toBe(200);
        expect(disjointPlan.expectedHeightPx).toBe(100);

        // 4. Detail ROI adds base slice offset ONCE and rejects out-of-bounds edges.
        const composed = composeScanCleanupHostRasterRoi(partialPlan, { x: 12, y: 8, width: 24, height: 16 });
        expect(composed).toEqual({
            region: { x: 12, y: 18, width: 24, height: 16 },
            expectedWidthPx: 24,
            expectedHeightPx: 16,
        });
        expect(() => composeScanCleanupHostRasterRoi(partialPlan, { x: -1, y: 0, width: 10, height: 10 })).toThrow(RangeError);
        expect(() => composeScanCleanupHostRasterRoi(partialPlan, { x: 95, y: 0, width: 10, height: 10 })).toThrow(RangeError);
        expect(() => composeScanCleanupHostRasterRoi(partialPlan, { x: 0, y: 75, width: 10, height: 10 })).toThrow(RangeError);

        // 5. Off-crop MediaBox triggers createPdfDerivedView({kind: 'remove-crop'}) and disposes it cleanly.
        const dir = await actualFs.mkdtemp(join(tmpdir(), 'p210-off-crop-'));
        const sourcePdfPath = join(dir, 'source.pdf');
        const derivedPdfPath = join(dir, 'derived.pdf');
        await actualFs.writeFile(sourcePdfPath, '%PDF-1.7\n');
        await actualFs.writeFile(derivedPdfPath, '%PDF-1.7\n');
        onTestFinished(async () => {
            await actualFs.rm(dir, { recursive: true, force: true });
        });

        const disposeDerived = vi.fn(async () => undefined);
        const createDerivedView = vi.fn(async () => ({
            path: derivedPdfPath,
            dispose: disposeDerived,
        }));
        const openedPaths: string[] = [];
        const renderedRegions: unknown[] = [];
        const ppm20x10 = Buffer.concat([Buffer.from('P6\n20 10\n255\n', 'ascii'), Buffer.alloc(20 * 10 * 3, 0xaa)]);

        await renderScanCleanupHostPage(
            {
                sourcePdfPath,
                pageNumber: 1,
                outputPath: join(dir, 'offcrop-roi.ppm'),
                format: 'ppm',
                physicalDpi: 72,
                renderBox: 'mediabox',
                roi: { x: 0, y: 0, width: 20, height: 10 },
                pageGeometry: {
                    pageNumber: 1,
                    xPoints: 40,
                    yPoints: 30,
                    widthPoints: 100,
                    heightPoints: 50,
                    mediaXPoints: 0,
                    mediaYPoints: 0,
                    mediaWidthPoints: 200,
                    mediaHeightPoints: 100,
                    cropXPoints: 40,
                    cropYPoints: 30,
                    cropWidthPoints: 100,
                    cropHeightPoints: 50,
                    rotation: 0,
                    userUnit: 1,
                },
                whiteRgb: [255, 255, 255],
                annotations: 'exclude',
                log: () => undefined,
            },
            {
                pageOpsWasmPath: null,
                createDerivedView: createDerivedView as never,
                openRasterJob: vi.fn(async (opts: { sourcePath: string }) => {
                    openedPaths.push(opts.sourcePath);
                    const staged = join(dir, 'staged-offcrop.ppm');
                    return {
                        jobId: 'job-offcrop',
                        limits: { maxPixels: 160_000_000, maxDimensionPx: 32_768 },
                        probePage: vi.fn(),
                        renderPage: vi.fn(async (req: { region?: unknown }) => {
                            renderedRegions.push(req.region);
                            await actualFs.writeFile(staged, ppm20x10);
                            return { page: 1, width: 20, height: 10, channels: 3 as const, outputPath: staged, format: 'ppm' as const };
                        }),
                        close: vi.fn(async (closeOpts?: { keepStagedOutputs?: boolean }) => ({
                            terminationProven: true,
                            closeDurationMs: 1,
                            scratchRemoved: !closeOpts?.keepStagedOutputs,
                            stagedDir: dir,
                        })),
                        cleanupStagedOutputs: vi.fn(async () => undefined),
                    };
                }) as never,
            },
        );

        expect(createDerivedView).toHaveBeenCalledWith(expect.objectContaining({ kind: 'remove-crop', sourcePath: sourcePdfPath }));
        expect(openedPaths).toEqual([derivedPdfPath]);
        expect(renderedRegions).toEqual([{ x: 0, y: 0, width: 20, height: 10 }]);
        expect(disposeDerived).toHaveBeenCalledTimes(1);
    });

    it('passes bounded maxSourceImagePixels and reuses/closes pooled Op 47 sessions across pages', async () => {
        const { createScanCleanupOp47SessionPool, renderScanCleanupHostPage, resolveScanCleanupHostExpectedRasterBackend } =
            await import('@electron/features/scan-cleanup/scanCleanupHostRaster');
        const actualFs = await vi.importActual<typeof FsPromises>('node:fs/promises');
        const dir = await actualFs.mkdtemp(join(tmpdir(), 'scan-cleanup-op47-session-'));
        const sourcePdfPath = join(dir, 'source.pdf');
        await actualFs.writeFile(sourcePdfPath, Buffer.from('%PDF-1.7\n'));
        onTestFinished(async () => {
            await actualFs.rm(dir, { recursive: true, force: true });
        });

        const calls: Array<{ kind: string; sessionId?: number; maxPixels?: number; maxSourceImagePixels?: number }> = [];
        const ppm10x10 = Buffer.concat([Buffer.from('P6\n10 10\n255\n', 'ascii'), Buffer.alloc(10 * 10 * 3, 0xee)]);
        const ppm1x1 = Buffer.concat([Buffer.from('P6\n1 1\n255\n', 'ascii'), Buffer.alloc(3, 0xff)]);
        mocks.stat.mockImplementation((filePath: string) => actualFs.stat(filePath));
        mocks.readPpmDimensions.mockResolvedValue({ width: 10, height: 10, isColor: true });

        const runPageOps = vi.fn(async (_wasmPath: string, request: Record<string, unknown>) => {
            if (request.kind === 'closeScanCleanupSession') {
                calls.push({ kind: 'closeScanCleanupSession', sessionId: request.sessionId as number });
                return { closed: true };
            }
            const instructions = request.instructions as {
                maxPixels: number;
                maxSourceImagePixels?: number;
                slice?: { width: number; height: number };
            };
            calls.push({
                kind: String(request.kind),
                ...(typeof request.sessionId === 'number' ? { sessionId: request.sessionId } : {}),
                maxPixels: instructions.maxPixels,
                ...(instructions.maxSourceImagePixels === undefined ? {} : { maxSourceImagePixels: instructions.maxSourceImagePixels }),
            });
            const isProbe = instructions.slice?.width === 1 && instructions.slice?.height === 1;
            const buf = isProbe ? ppm1x1 : ppm10x10;
            await actualFs.writeFile(String(request.outputPath), buf);
            return {
                written: true,
                report: {
                    status: 'rendered',
                    format: 'ppm',
                    width: isProbe ? 1 : 10,
                    height: isProbe ? 1 : 10,
                    compatibility: 'exact',
                    byteLength: buf.byteLength,
                },
            };
        });

        const sessionPool = createScanCleanupOp47SessionPool({ runPageOps: runPageOps as never });
        const pageGeometry = {
            pageNumber: 1,
            xPoints: 0,
            yPoints: 0,
            widthPoints: 10,
            heightPoints: 10,
            rotation: 0 as const,
            userUnit: 1,
        };

        const probeBackend = await resolveScanCleanupHostExpectedRasterBackend(
            {
                sourcePdfPath,
                pageNumber: 1,
                physicalDpi: 72,
                pageGeometry,
                limits: {
                    expectedWidthPx: 10,
                    expectedHeightPx: 10,
                    maxPixels: 10_000,
                    maxDimensionPx: 1_000,
                },
            },
            {
                pageOpsWasmPath: '/fake/evb-pdf-page-ops.wasm',
                scratchRoot: dir,
                runPageOps: runPageOps as never,
                op47SessionPool: sessionPool,
            },
        );
        expect(probeBackend).toBe('exact-scan');

        for (const pageNumber of [1, 2]) {
            const result = await renderScanCleanupHostPage(
                {
                    sourcePdfPath,
                    pageNumber,
                    outputPath: join(dir, `page-${String(pageNumber)}.ppm`),
                    format: 'ppm',
                    physicalDpi: 72,
                    renderBox: 'cropbox',
                    pageGeometry: { ...pageGeometry, pageNumber },
                    whiteRgb: [255, 255, 255],
                    annotations: 'exclude',
                    log: () => undefined,
                },
                {
                    pageOpsWasmPath: '/fake/evb-pdf-page-ops.wasm',
                    scratchRoot: dir,
                    runPageOps: runPageOps as never,
                    op47SessionPool: sessionPool,
                },
            );
            expect(result.backend).toBe('exact-scan');
        }

        await sessionPool.dispose();

        // Sequential probe + 2 renders reuse the exact same warm sessionId and pass maxSourceImagePixels > maxPixels.
        const renderCalls = calls.filter((c) => c.kind === 'renderScanCleanupRaster');
        expect(renderCalls).toHaveLength(3);
        const reusedSessionId = renderCalls[0]!.sessionId;
        expect(reusedSessionId).toBeGreaterThanOrEqual(100_000);
        for (const call of renderCalls) {
            expect(call.sessionId).toBe(reusedSessionId);
            expect(call.maxPixels).toBe(100);
            expect(call.maxSourceImagePixels).toBeGreaterThan(call.maxPixels!);
        }
        const closeCalls = calls.filter((c) => c.kind === 'closeScanCleanupSession');
        expect(closeCalls).toEqual([{ kind: 'closeScanCleanupSession', sessionId: reusedSessionId }]);
    });
});
