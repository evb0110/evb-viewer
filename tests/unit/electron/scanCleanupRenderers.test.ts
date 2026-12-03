import {beforeEach, describe, expect, it, onTestFinished, vi} from 'vitest';
import {join} from 'node:path';
import {tmpdir} from 'node:os';
import type * as FsPromises from 'node:fs/promises';
import {decode} from 'fast-png';
import type * as RasterLayerDimensions from '@evb/scan-cleanup/core/rasterLayerDimensions';
import {createScanCleanupRenderers} from '@evb/scan-cleanup/adapters/createScanCleanupRenderers';

const mocks = vi.hoisted(() => ({
    readPngDimensions: vi.fn(),
    readPpmDimensions: vi.fn(),
    rm: vi.fn(),
    stat: vi.fn(),
    runCommand: vi.fn(),
    writePngFromPpm: vi.fn(),
}));

vi.mock('@electron/native-tools/runNativeToolCommand', () => ({runNativeToolCommand: mocks.runCommand}));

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
        mocks.stat.mockResolvedValue({isFile: () => true});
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
            const {renderPage} = createScanCleanupRenderers(runCommand);
            const controller = new AbortController();

            await renderPage(
                {pdftoppmBinary: '/bin/pdftoppm'},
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
                expect.objectContaining({signal: controller.signal}),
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
            await expect(actualFs.stat(join(root, 'page.ppm'))).rejects.toMatchObject({code: 'ENOENT'});
        } finally {
            await actualFs.rm(root, {
                force: true,
                recursive: true,
            });
        }
    });

    it('preserves the renderer error when failed cleanup cannot remove the output', async () => {
        const runCommand = vi.fn().mockResolvedValue(undefined);
        const rendererError = new Error('renderer produced an invalid PNG');
        mocks.readPngDimensions.mockRejectedValue(rendererError);
        mocks.rm.mockRejectedValue(new Error('cleanup failed'));
        const {renderPage} = createScanCleanupRenderers(runCommand);

        await expect(renderPage({pdftoppmBinary: '/bin/pdftoppm'}, vi.fn(), 1, '/tmp/source.pdf', '/tmp/page.png', 300)).rejects.toBe(
            rendererError,
        );
    });

    it('preserves a command failure when partial-output removal also fails', async () => {
        const rendererError = new Error('pdftoppm failed after opening the output');
        const runCommand = vi.fn().mockRejectedValue(rendererError);
        mocks.rm.mockRejectedValue(new Error('cleanup failed'));
        const {renderPage} = createScanCleanupRenderers(runCommand);

        await expect(renderPage({pdftoppmBinary: '/bin/pdftoppm'}, vi.fn(), 1, '/tmp/source.pdf', '/tmp/page.png', 300)).rejects.toBe(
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
            const {renderPage} = createScanCleanupRenderers(runCommand);
            await expect(renderPage({pdftoppmBinary: '/bin/pdftoppm'}, vi.fn(), 1, '/source.pdf', png, 300)).rejects.toBe(failure);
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
            const {renderPagePpm} = createScanCleanupRenderers(runCommand, {
                maxDimensionPx: oversized ? 1 : 10,
                maxPixels: oversized ? 1 : 10,
            });
            const result = renderPagePpm({pdftoppmBinary: '/bin/pdftoppm'}, vi.fn(), 1, '/source.pdf', output, 300);
            if (oversized) {
                await expect(result).rejects.toThrow('PPM raster 2x1 exceeds limits');
                await expect(fs.stat(output)).rejects.toMatchObject({code: 'ENOENT'});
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

    it('routes Op 47 exact renders directly without opening pdfRasterHost and falls back to pdfRasterHost display/no-annotations/pdf-default/3ch on non-exact', async () => {
        const actualFs = await actualFsPromise;
        const {renderScanCleanupHostPage} = await import('@electron/features/scan-cleanup/scanCleanupHostRaster');
        const dir = await actualFs.mkdtemp(join(tmpdir(), 'p210-host-routing-'));
        const sourcePdfPath = join(dir, 'source.pdf');
        await actualFs.writeFile(sourcePdfPath, '%PDF-1.7\n');
        onTestFinished(async () => {
            await actualFs.rm(dir, {recursive: true, force: true});
        });

        const ppm20x10 = Buffer.concat([Buffer.from('P6\n20 10\n255\n', 'ascii'), Buffer.alloc(20 * 10 * 3, 0xcc)]);
        const hostOpenCalls: unknown[] = [];
        const hostRenderCalls: Array<Record<string, unknown>> = [];

        const makeOpenRasterJob = () =>
            vi.fn(async (opts: unknown) => {
                hostOpenCalls.push(opts);
                const stagedPpm = join(dir, `host-staged-${String(hostOpenCalls.length)}.ppm`);
                return {
                    jobId: 'job-1',
                    limits: {maxPixels: 160_000_000, maxDimensionPx: 32_768},
                    probePage: vi.fn(),
                    renderPage: vi.fn(async (req: Record<string, unknown>) => {
                        hostRenderCalls.push(req);
                        await actualFs.writeFile(stagedPpm, ppm20x10);
                        return {
                            page: req.page as number,
                            width: 20,
                            height: 10,
                            channels: 3 as const,
                            outputPath: stagedPpm,
                            format: 'ppm' as const,
                        };
                    }),
                    close: vi.fn(async (closeOpts?: {keepStagedOutputs?: boolean}) => ({
                        terminationProven: true,
                        closeDurationMs: 1,
                        scratchRemoved: !closeOpts?.keepStagedOutputs,
                        stagedDir: dir,
                    })),
                    cleanupStagedOutputs: vi.fn(async () => undefined),
                };
            });

        const pageGeometry = {
            pageNumber: 1,
            xPoints: 0,
            yPoints: 0,
            widthPoints: 20,
            heightPoints: 10,
            rotation: 0,
            userUnit: 1,
        };

        // 1. Op 47 returns compatibility === 'exact' -> pdfRasterHost is NOT opened.
        const exactOut = join(dir, 'exact.ppm');
        const openExact = makeOpenRasterJob();
        const exactResult = await renderScanCleanupHostPage(
            {
                sourcePdfPath,
                pageNumber: 1,
                outputPath: exactOut,
                format: 'ppm',
                physicalDpi: 72,
                pageGeometry,
                whiteRgb: [255, 255, 255],
                annotations: 'exclude',
                log: () => undefined,
            },
            {
                pageOpsWasmPath: '/wasm/evb-pdf-page-ops.wasm',
                openRasterJob: openExact as never,
                runCommand: vi.fn(async (_cmd: string, args: string[]) => {
                    const outIdx = args.indexOf('--output');
                    if (outIdx >= 0) {
                        await actualFs.writeFile(args[outIdx + 1]!, ppm20x10);
                    }
                    return {
                        exitCode: 0,
                        stderr: '',
                        stdout: JSON.stringify({
                            version: 1,
                            status: 'rendered',
                            compatibility: 'exact',
                            format: 'ppm',
                            width: 20,
                            height: 10,
                            byteLength: ppm20x10.byteLength,
                        }),
                    };
                }) as never,
            },
        );
        expect(exactResult.backend).toBe('exact-scan');
        expect(exactResult.width).toBe(20);
        expect(exactResult.height).toBe(10);
        expect(openExact).not.toHaveBeenCalled();

        // 2. Op 47 returns compatibility !== 'exact' -> falls back to pdfRasterHost with display / disable / pdf-default / 3ch.
        const fallbackOut = join(dir, 'fallback.png');
        const openFallback = makeOpenRasterJob();
        const fallbackResult = await renderScanCleanupHostPage(
            {
                sourcePdfPath,
                pageNumber: 1,
                outputPath: fallbackOut,
                format: 'png',
                physicalDpi: 72,
                pageGeometry,
                whiteRgb: [255, 255, 255],
                annotations: 'exclude',
                log: () => undefined,
            },
            {
                pageOpsWasmPath: '/wasm/evb-pdf-page-ops.wasm',
                openRasterJob: openFallback as never,
                runCommand: vi.fn(async (_cmd: string, args: string[]) => {
                    if (args[0] === 'inspect-scan-cleanup-images') {
                        return {exitCode: 0, stderr: '', stdout: JSON.stringify({version: 1, pages: []})};
                    }
                    return {
                        exitCode: 0,
                        stderr: '',
                        stdout: JSON.stringify({
                            version: 1,
                            status: 'fallback',
                            compatibility: 'unsupported',
                            reason: 'vector-content',
                        }),
                    };
                }) as never,
            },
        );
        expect(fallbackResult.backend).toBe('host');
        expect(fallbackResult.width).toBe(20);
        expect(fallbackResult.height).toBe(10);
        expect(openFallback).toHaveBeenCalledTimes(1);
        expect(hostRenderCalls).toHaveLength(1);
        expect(hostRenderCalls[0]).toMatchObject({
            intent: 'display',
            annotations: 'disable',
            layerPolicy: 'pdf-default',
            channels: 3,
            dpi: 72,
            userUnit: 1,
            rotation: 0,
        });
        const decodedPng = decode(await actualFs.readFile(fallbackOut));
        expect(decodedPng.width).toBe(20);
        expect(decodedPng.height).toBe(10);
    });

    it('resolves fractional CropBox, partial intersection, non-unit UserUnit, off-crop MediaBox derived view, and single-offset ROI edge checks', async () => {
        const actualFs = await actualFsPromise;
        const {composeScanCleanupHostRasterRoi, resolveScanCleanupHostPageGeometry} =
            await import('@evb/scan-cleanup/core/policy/scanCleanupRasterPolicy');
        const {renderScanCleanupHostPage} = await import('@electron/features/scan-cleanup/scanCleanupHostRaster');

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
        expect(fractionalPlan.box).toEqual({xPoints: 10.3, yPoints: 10.7, widthPoints: 100.4, heightPoints: 50.2});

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
        expect(partialPlan.slice).toEqual({x: 0, y: 10, width: 100, height: 80});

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
        const composed = composeScanCleanupHostRasterRoi(partialPlan, {x: 12, y: 8, width: 24, height: 16});
        expect(composed).toEqual({
            region: {x: 12, y: 18, width: 24, height: 16},
            expectedWidthPx: 24,
            expectedHeightPx: 16,
        });
        expect(() => composeScanCleanupHostRasterRoi(partialPlan, {x: -1, y: 0, width: 10, height: 10})).toThrow(RangeError);
        expect(() => composeScanCleanupHostRasterRoi(partialPlan, {x: 95, y: 0, width: 10, height: 10})).toThrow(RangeError);
        expect(() => composeScanCleanupHostRasterRoi(partialPlan, {x: 0, y: 75, width: 10, height: 10})).toThrow(RangeError);

        // 5. Off-crop MediaBox triggers createPdfDerivedView({kind: 'remove-crop'}) and disposes it cleanly.
        const dir = await actualFs.mkdtemp(join(tmpdir(), 'p210-off-crop-'));
        const sourcePdfPath = join(dir, 'source.pdf');
        const derivedPdfPath = join(dir, 'derived.pdf');
        await actualFs.writeFile(sourcePdfPath, '%PDF-1.7\n');
        await actualFs.writeFile(derivedPdfPath, '%PDF-1.7\n');
        onTestFinished(async () => {
            await actualFs.rm(dir, {recursive: true, force: true});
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
                roi: {x: 0, y: 0, width: 20, height: 10},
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
                openRasterJob: vi.fn(async (opts: {sourcePath: string}) => {
                    openedPaths.push(opts.sourcePath);
                    const staged = join(dir, 'staged-offcrop.ppm');
                    return {
                        jobId: 'job-offcrop',
                        limits: {maxPixels: 160_000_000, maxDimensionPx: 32_768},
                        probePage: vi.fn(),
                        renderPage: vi.fn(async (req: {region?: unknown}) => {
                            renderedRegions.push(req.region);
                            await actualFs.writeFile(staged, ppm20x10);
                            return {page: 1, width: 20, height: 10, channels: 3 as const, outputPath: staged, format: 'ppm' as const};
                        }),
                        close: vi.fn(async (closeOpts?: {keepStagedOutputs?: boolean}) => ({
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

        expect(createDerivedView).toHaveBeenCalledWith(expect.objectContaining({kind: 'remove-crop', sourcePath: sourcePdfPath}));
        expect(openedPaths).toEqual([derivedPdfPath]);
        expect(renderedRegions).toEqual([{x: 0, y: 0, width: 20, height: 10}]);
        expect(disposeDerived).toHaveBeenCalledTimes(1);
    });

    it('declines unprovable page grids with UNPROVABLE_PAGE_GRID, hashes real producer assets, and preserves K1 unproven termination at open/render/close', async () => {
        const actualFs = await actualFsPromise;
        const {probeScanCleanupHostPageGeometry, renderScanCleanupHostPage, resolveScanCleanupHostRasterProducerIdentity} =
            await import('@electron/features/scan-cleanup/scanCleanupHostRaster');
        const {getUnprovenNativeTerminationDetail} = await import('@electron/utils/nativeTerminationProof');
        const {PdfRasterHostError} = await import('@electron/pdf/pdfRasterHost');

        // 1. Producer identity uses real 64-hex content digests and never references pdftoppm.
        const identity = await resolveScanCleanupHostRasterProducerIdentity();
        expect(identity.recipeVersion).toBe(2);
        expect(identity.policyVersion).toBe(2);
        expect(identity.pdfjsVersion).toMatch(/^\d+\.\d+/);
        expect(identity.pdfjsAssetDigest).toMatch(/^[0-9a-f]{64}$/);
        expect(identity.rasterHostBundleDigest).toMatch(/^[0-9a-f]{64}$/);
        expect(identity.pageOpsWasmSha256).toMatch(/^[0-9a-f]{64}$/);
        expect(JSON.stringify(identity)).not.toContain('pdftoppm');

        // 2. Unprovable grid from probePage declines with typed UNPROVABLE_PAGE_GRID.
        await expect(
            probeScanCleanupHostPageGeometry(
                {sourcePdfPath: '/source.pdf', pageNumber: 1},
                {
                    openRasterJob: vi.fn(async () => ({
                        jobId: 'probe-bad',
                        limits: {maxPixels: 160_000_000, maxDimensionPx: 32_768},
                        probePage: vi.fn(async () => ({
                            page: 1,
                            pageCount: 1,
                            mediaBox: [0, 0, 0, 0] as [number, number, number, number],
                            cropBox: [0, 0, 0, 0] as [number, number, number, number],
                            rotation: 0 as const,
                            userUnit: 1,
                        })),
                        renderPage: vi.fn(),
                        close: vi.fn(async () => undefined),
                    })) as never,
                },
            ),
        ).rejects.toMatchObject({code: 'UNPROVABLE_PAGE_GRID'});

        // 3. K1 abort at open and render with TERMINATION_UNPROVEN propagates unproven termination and keeps output intact.
        const dir = await actualFs.mkdtemp(join(tmpdir(), 'p210-k1-abort-'));
        const sourcePdfPath = join(dir, 'source.pdf');
        const outputPath = join(dir, 'existing-output.ppm');
        await actualFs.writeFile(sourcePdfPath, '%PDF-1.7\n');
        await actualFs.writeFile(outputPath, 'sentinel');
        onTestFinished(async () => {
            await actualFs.rm(dir, {recursive: true, force: true});
        });

        const unprovenOpenErr = new PdfRasterHostError('open', 'TERMINATION_UNPROVEN', 'host open teardown unproven');
        const openFailure = await renderScanCleanupHostPage(
            {
                sourcePdfPath,
                pageNumber: 1,
                outputPath,
                format: 'ppm',
                physicalDpi: 72,
                pageGeometry: {pageNumber: 1, xPoints: 0, yPoints: 0, widthPoints: 10, heightPoints: 10, rotation: 0, userUnit: 1},
                whiteRgb: [255, 255, 255],
                annotations: 'exclude',
                log: () => undefined,
            },
            {
                pageOpsWasmPath: null,
                openRasterJob: vi.fn(async () => {
                    throw unprovenOpenErr;
                }) as never,
            },
        ).catch((error: unknown) => error);
        expect(getUnprovenNativeTerminationDetail(openFailure)).toBeDefined();
        expect(await actualFs.readFile(outputPath, 'utf8')).toBe('sentinel');

        const unprovenRenderErr = new PdfRasterHostError('render', 'TERMINATION_UNPROVEN', 'tile download teardown unproven');
        const renderFailure = await renderScanCleanupHostPage(
            {
                sourcePdfPath,
                pageNumber: 1,
                outputPath,
                format: 'ppm',
                physicalDpi: 72,
                pageGeometry: {pageNumber: 1, xPoints: 0, yPoints: 0, widthPoints: 10, heightPoints: 10, rotation: 0, userUnit: 1},
                whiteRgb: [255, 255, 255],
                annotations: 'exclude',
                log: () => undefined,
            },
            {
                pageOpsWasmPath: null,
                openRasterJob: vi.fn(async () => ({
                    jobId: 'k1-render',
                    limits: {maxPixels: 160_000_000, maxDimensionPx: 32_768},
                    probePage: vi.fn(),
                    renderPage: vi.fn(async () => {
                        throw new Error('aborted during tile download');
                    }),
                    close: vi.fn(async () => {
                        throw unprovenRenderErr;
                    }),
                })) as never,
            },
        ).catch((error: unknown) => error);
        expect(getUnprovenNativeTerminationDetail(renderFailure)).toBeDefined();
        expect(await actualFs.readFile(outputPath, 'utf8')).toBe('sentinel');
    });

    it('resolves and hashes the exact pdf-raster bundle beside the main bundle even when process.cwd() has no dist-electron/ (S5)', async () => {
        const actualFs = await actualFsPromise;
        const {resolveDefaultRasterHostBundleDir, resolveScanCleanupHostRasterProducerIdentity} =
            await import('@electron/features/scan-cleanup/scanCleanupHostRaster');

        const emptyCwd = await actualFs.mkdtemp(join(tmpdir(), 'p210-s5-empty-cwd-'));
        const fakeBundleRoot = await actualFs.mkdtemp(join(tmpdir(), 'p210-s5-bundle-root-'));
        const besideRasterDir = join(fakeBundleRoot, 'pdf-raster');
        await actualFs.mkdir(besideRasterDir, {recursive: true});
        await Promise.all([
            actualFs.writeFile(join(besideRasterDir, 'entry.js'), '// bundled entry\n'),
            actualFs.writeFile(join(besideRasterDir, 'sink.worker.js'), '// bundled worker\n'),
            actualFs.writeFile(join(besideRasterDir, 'preload.cjs'), '// bundled preload\n'),
            actualFs.writeFile(join(besideRasterDir, 'index.html'), '<!doctype html>'),
        ]);
        const originalCwd = process.cwd();
        onTestFinished(async () => {
            process.chdir(originalCwd);
            await Promise.all([
                actualFs.rm(emptyCwd, {recursive: true, force: true}),
                actualFs.rm(fakeBundleRoot, {recursive: true, force: true}),
            ]);
        });

        // 1. Installed/packaged bundle layout: pdf-raster/ directly beside main bundle entry (same primary lookup as pdfRasterHost.ts).
        expect(resolveDefaultRasterHostBundleDir(fakeBundleRoot, emptyCwd)).toBe(besideRasterDir);

        // 2. Real producer identity resolves a non-null 64-hex rasterHostBundleDigest when cwd has no dist-electron/.
        process.chdir(emptyCwd);
        const identityFromEmptyCwd = await resolveScanCleanupHostRasterProducerIdentity();
        expect(identityFromEmptyCwd.rasterHostBundleDigest).toMatch(/^[0-9a-f]{64}$/);
        expect(identityFromEmptyCwd.pdfjsAssetDigest).toMatch(/^[0-9a-f]{64}$/);
    });
});
