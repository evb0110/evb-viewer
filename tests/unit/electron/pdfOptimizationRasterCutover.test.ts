import { existsSync } from 'node:fs';
import { mkdir, mkdtemp, rm, writeFile } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { afterEach, describe, expect, it, vi } from 'vitest';
import { requireRequestId } from '@contracts/shared';
import { encodePnm } from '@ocr-core/ppmRaster';
import type { ICreatePdfDerivedViewOptions, IPdfDerivedView } from '@electron/pdf/pdfDerivedView';
import type { IPdfPageSize } from '@electron/pdf/pdfPageSizes';
import type {
    IOpenPdfRasterJobOptions,
    IPdfRasterJob,
    IPdfRasterPageProbeRequest,
    IPdfRasterPageProbeResult,
    IPdfRasterPageRequest,
    IPdfRasterPageResult,
} from '@electron/pdf/pdfRasterHost';
import type { IReplacementPage } from '@electron/features/documents/main/pdfOptimizationPasses';
import { getUnprovenNativeTerminationDetail, markUnprovenNativeTermination } from '@electron/utils/nativeTerminationProof';

const state = vi.hoisted(() => ({
    appReady: true,
    tempRoot: '',
    pageSizes: [] as IPdfPageSize[],
    openCalls: [] as IOpenPdfRasterJobOptions[],
    probeCalls: [] as IPdfRasterPageProbeRequest[],
    renderCalls: [] as IPdfRasterPageRequest[],
    closeCalls: [] as Array<{ keepStagedOutputs?: boolean; reason?: string }>,
    derivedViewCalls: [] as ICreatePdfDerivedViewOptions[],
    derivedViewDisposeCalls: 0,
    forEachChunkCalls: 0,
    readRangeCalls: 0,
    replacedPageRequests: [] as IReplacementPage[],
    cleanupCalls: 0,
    combineCalls: 0,
    callOrder: [] as string[],
    openImpl: null as ((options: IOpenPdfRasterJobOptions) => Promise<IPdfRasterJob>) | null,
    probeImpl: null as ((request: IPdfRasterPageProbeRequest) => Promise<IPdfRasterPageProbeResult>) | null,
    renderImpl: null as ((request: IPdfRasterPageRequest, stagedDir: string) => Promise<IPdfRasterPageResult>) | null,
    closeImpl: null as
        | ((options?: {
              keepStagedOutputs?: boolean;
              reason?: string;
          }) => Promise<{ terminationProven: boolean; closeDurationMs: number; scratchRemoved: boolean; stagedDir: string }>)
        | null,
    derivedViewImpl: null as ((options: ICreatePdfDerivedViewOptions) => Promise<IPdfDerivedView>) | null,
    derivedViewDisposeImpl: null as (() => Promise<{ removed: boolean; terminationProven: boolean }>) | null,
}));

vi.mock('electron', () => ({
    app: {
        isPackaged: false,
        isReady: () => state.appReady,
        getPath: () => state.tempRoot,
    },
    BrowserWindow: class MockBrowserWindow {},
}));

vi.mock('@electron/utils/appTempDir', () => ({
    getAppTempDir: () => state.tempRoot,
}));

vi.mock('@electron/pdf/pdfDerivedView', async (importOriginal) => {
    const actual = await importOriginal<typeof import('@electron/pdf/pdfDerivedView')>();
    return {
        ...actual,
        createPdfDerivedView: async (options: ICreatePdfDerivedViewOptions): Promise<IPdfDerivedView> => {
            state.derivedViewCalls.push(options);
            state.callOrder.push(`createPdfDerivedView:${options.kind}`);
            if (state.derivedViewImpl) {
                return state.derivedViewImpl(options);
            }
            const stageDir = join(options.scratchRoot ?? state.tempRoot, 'mock-derived-view');
            await mkdir(stageDir, { recursive: true });
            const derivedPath = join(stageDir, 'uncropped.pdf');
            await writeFile(derivedPath, Buffer.from('%PDF-1.4\n%derived\n%%EOF\n', 'ascii'));
            const witness = { dev: '2', ino: '2', size: '24', mtimeNs: '2' };
            return {
                kind: options.kind,
                path: derivedPath,
                stageDir,
                witness,
                sourceWitness: options.sourceWitness ?? { dev: '1', ino: '1', size: '1024', mtimeNs: '1' },
                assertCurrent: async () => undefined,
                trackConsumerTerminationProof: () => undefined,
                dispose: async () => {
                    state.derivedViewDisposeCalls += 1;
                    state.callOrder.push('derivedView.dispose');
                    if (state.derivedViewDisposeImpl) {
                        return state.derivedViewDisposeImpl();
                    }
                    await rm(stageDir, { recursive: true, force: true });
                    return { removed: true, terminationProven: true };
                },
            };
        },
    };
});

vi.mock('@electron/pdf/pdfRasterHost', async (importOriginal) => {
    const actual = await importOriginal<typeof import('@electron/pdf/pdfRasterHost')>();
    return {
        ...actual,
        openPdfRasterJob: async (options: IOpenPdfRasterJobOptions): Promise<IPdfRasterJob> => {
            state.openCalls.push(options);
            state.callOrder.push('openPdfRasterJob');
            if (state.openImpl) {
                return state.openImpl(options);
            }
            const stagedDir = join(options.scratchRoot ?? state.tempRoot, 'mock-raster-staged');
            await mkdir(stagedDir, { recursive: true });
            let seq = 0;
            return {
                jobId: 'mock-job-1',
                revisionId: 'mock-rev-1',
                numPages: state.pageSizes.length,
                rendererPid: 4242,
                rendererStartTime: '1000.0',
                engineIdentity: 'pdfjs-mock',
                stagedDir,
                sourceWitness: options.expectedSourceWitness ?? { dev: '1', ino: '1', size: '1024', mtimeNs: '1' },
                probePage: async (request: IPdfRasterPageProbeRequest) => {
                    state.probeCalls.push(request);
                    state.callOrder.push(`probePage:${request.page}`);
                    if (state.probeImpl) {
                        return state.probeImpl(request);
                    }
                    seq += 1;
                    return {
                        seq,
                        page: request.page,
                        view: [0, 0, 200, 200],
                        userUnit: 1,
                        rotate: 0,
                    };
                },
                renderPage: async (request: IPdfRasterPageRequest) => {
                    state.renderCalls.push(request);
                    state.callOrder.push(`renderPage:${request.page}`);
                    if (state.renderImpl) {
                        return state.renderImpl(request, stagedDir);
                    }
                    seq += 1;
                    const channels = request.channels ?? 3;
                    const width = 20;
                    const height = 20;
                    const bytes = encodePnm(width, height, channels, new Uint8Array(width * height * channels).fill(200));
                    const ext = channels === 1 ? 'pgm' : 'ppm';
                    const outputPath = join(stagedDir, `page-${request.page}-seq${seq}.${ext}`);
                    await writeFile(outputPath, bytes);
                    return {
                        seq,
                        page: request.page,
                        outputPath,
                        width,
                        height,
                        channels,
                        format: channels === 1 ? 'P5' : 'P6',
                        bytes: bytes.byteLength,
                        headerBytes: 12,
                        renderDurationMs: 1,
                        downloadDurationMs: 1,
                        verifyDurationMs: 1,
                        totalDurationMs: 3,
                        rendererWorkingSetKb: 1024,
                    };
                },
                getMetrics: () => ({
                    jobId: 'mock-job-1',
                    rendererPid: 4242,
                    rendererStartTime: '1000.0',
                    engineIdentity: 'pdfjs-mock',
                    rangeRequests: 1,
                    aggregateReadBytes: 1024,
                    uniqueReadBytes: 1024,
                    pagesRendered: seq,
                    peakScratchReservedBytes: 4096,
                    peakRendererWorkingSetKb: 1024,
                    openDurationMs: 1,
                    closeDurationMs: 1,
                    terminationProven: true,
                }),
                close: async (closeOptions) => {
                    state.closeCalls.push(closeOptions ?? {});
                    state.callOrder.push(`close:${closeOptions?.keepStagedOutputs === true ? 'keep' : 'drop'}`);
                    if (state.closeImpl) {
                        return state.closeImpl(closeOptions);
                    }
                    if (!closeOptions?.keepStagedOutputs) {
                        await rm(stagedDir, { recursive: true, force: true });
                    }
                    return {
                        terminationProven: true,
                        closeDurationMs: 1,
                        scratchRemoved: !closeOptions?.keepStagedOutputs,
                        stagedDir,
                    };
                },
                cleanupStagedOutputs: async () => {
                    state.cleanupCalls += 1;
                    state.callOrder.push('cleanupStagedOutputs');
                    await rm(stagedDir, { recursive: true, force: true });
                },
            };
        },
    };
});

vi.mock('@electron/features/page-ops/public', () => ({
    assertNonEmptyPdfOutput: async () => undefined,
    getPdfPageCount: async () => state.pageSizes.length,
    resolveNativePageOpsPath: () => '/mock/evb-pdf-page-ops',
}));

vi.mock('@electron/pdf/pdfPageSizes', () => ({
    createPdfPageSizeStore: () => ({
        forEachChunk: async (
            onChunk: (chunk: {
                pageCount: number;
                chunkIndex: number;
                firstPageNumber: number;
                offset: number;
                byteLength: number;
                pages: IPdfPageSize[];
            }) => Promise<void> | void,
        ) => {
            state.forEachChunkCalls += 1;
            await onChunk({
                pageCount: state.pageSizes.length,
                chunkIndex: 0,
                firstPageNumber: 1,
                offset: 0,
                byteLength: 0,
                pages: state.pageSizes,
            });
        },
        readRange: async (firstPage: number, lastPageExclusive: number) => {
            state.readRangeCalls += 1;
            return state.pageSizes.filter((p) => p.pageNumber >= firstPage && p.pageNumber < lastPageExclusive);
        },
        close: async () => undefined,
    }),
}));

vi.mock('@electron/image/tryCreatePdfWithNativeImageCombiner', () => ({
    writePdfWithNativeImageCombineManifest: async (_manifestPath: string, chunkPath: string) => {
        state.combineCalls += 1;
        state.callOrder.push('writePdfWithNativeImageCombineManifest');
        await writeFile(chunkPath, Buffer.from('%PDF-1.4\n%chunk\n', 'ascii'));
        return true;
    },
}));

vi.mock('@electron/features/documents/main/pdfOptimizationPasses', () => ({
    OptimizeAppendChain: { open: async () => null },
    classifyPageImages: async (_inputPath: string, firstPage: number, lastPage: number) =>
        new Map(
            Array.from({ length: Math.max(0, lastPage - firstPage + 1) }, (_, index) => [
                firstPage + index,
                { outcome: 'eligible', sourceDpi: null, directRecompressEligible: false },
            ]),
        ),
    replacePageImages: async (paths: { output: string }, pages: IReplacementPage[]) => {
        state.replacedPageRequests.push(...pages);
        // Write a strictly smaller PDF so optimizePdfToFile publishes outcome='saved'.
        await writeFile(paths.output, Buffer.from('%PDF-1.4\n%small\n', 'ascii'));
        return pages.map((p) => p.pageNumber);
    },
    recompressImages: async () => ({ format: 'evb-pdf-recompress-images', images: [], pages: [] }),
}));

vi.mock('@electron/features/documents/main/pdfSaveAsOptimization', async () => {
    const { copyFile } = await import('node:fs/promises');
    return {
        rewritePdfForOptimize: async (sourcePath: string, outputPath: string) => copyFile(sourcePath, outputPath),
    };
});

vi.mock('@electron/features/documents/main/pdfConformance', () => ({
    analyzePdfConformanceFile: async () => ({
        isSigned: false,
        isEncrypted: false,
        isPdfA: false,
        hasXfa: false,
    }),
    validatePdfFile: async () => ({
        isValid: true,
        tool: 'qpdf',
        errors: [],
        warnings: [],
    }),
}));

const { PdfRasterHostError } = await import('@electron/pdf/pdfRasterHost');
const { PdfDerivedViewError } = await import('@electron/pdf/pdfDerivedView');
const { optimizePdfToFile, planOptimizePdfRasterPage } = await import('@electron/features/documents/main/pdfOptimization');

const tempDirs: string[] = [];

async function makeWorkDir() {
    const dir = await mkdtemp(join(tmpdir(), 'optimize-raster-cutover-unit-'));
    tempDirs.push(dir);
    state.tempRoot = dir;
    return dir;
}

function resetState() {
    state.appReady = true;
    state.pageSizes = [];
    state.openCalls = [];
    state.probeCalls = [];
    state.renderCalls = [];
    state.closeCalls = [];
    state.derivedViewCalls = [];
    state.derivedViewDisposeCalls = 0;
    state.forEachChunkCalls = 0;
    state.readRangeCalls = 0;
    state.replacedPageRequests = [];
    state.cleanupCalls = 0;
    state.combineCalls = 0;
    state.callOrder = [];
    state.openImpl = null;
    state.probeImpl = null;
    state.renderImpl = null;
    state.closeImpl = null;
    state.derivedViewImpl = null;
    state.derivedViewDisposeImpl = null;
}

afterEach(async () => {
    resetState();
    while (tempDirs.length > 0) {
        await rm(tempDirs.pop()!, { recursive: true, force: true });
    }
});

describe('planOptimizePdfRasterPage D26 planning (no pdftoppm fallback)', () => {
    it('routes off-crop MediaBox to remove-crop derived view, unprovable geometry to probePage, and > 80 MP / > 40,000 px to skip', () => {
        const offCrop = planOptimizePdfRasterPage(
            {
                pageNumber: 1,
                xPoints: 0,
                yPoints: 0,
                widthPoints: 200,
                heightPoints: 200,
                rotation: 0,
                userUnit: 1,
                mediaXPoints: 0,
                mediaYPoints: 0,
                mediaWidthPoints: 200,
                mediaHeightPoints: 200,
                cropXPoints: 20,
                cropYPoints: 20,
                cropWidthPoints: 160,
                cropHeightPoints: 160,
                renderBox: 'mediabox',
            },
            200,
        );
        expect(offCrop).toMatchObject({ kind: 'render', requiresRemoveCrop: true });

        const missingUserUnit = planOptimizePdfRasterPage(
            {
                pageNumber: 2,
                xPoints: 0,
                yPoints: 0,
                widthPoints: 200,
                heightPoints: 200,
                rotation: 0,
            },
            200,
        );
        expect(missingUserUnit).toMatchObject({ kind: 'probe', probeReason: 'unprovable-user-unit' });

        const invalidBox = planOptimizePdfRasterPage(
            {
                pageNumber: 3,
                xPoints: 0,
                yPoints: 0,
                widthPoints: 0,
                heightPoints: 200,
                rotation: 0,
                userUnit: 1,
            },
            200,
        );
        expect(invalidBox).toMatchObject({ kind: 'probe', probeReason: 'unprovable-box' });

        // Oversized raster (> 80 MP Optimize preset cap) -> skip (keeps original content).
        const over80Mp = planOptimizePdfRasterPage(
            {
                pageNumber: 4,
                xPoints: 0,
                yPoints: 0,
                widthPoints: 2000,
                heightPoints: 2000,
                rotation: 0,
                userUnit: 2,
            },
            300,
        );
        expect(over80Mp).toMatchObject({ kind: 'skip', skipReason: 'raster-too-large' });

        // Extreme edge (> 40,000 px Optimize preset cap) -> skip.
        const over40kEdge = planOptimizePdfRasterPage(
            {
                pageNumber: 5,
                xPoints: 0,
                yPoints: 0,
                widthPoints: 7500,
                heightPoints: 10,
                rotation: 0,
                userUnit: 2,
            },
            200,
        );
        expect(over40kEdge).toMatchObject({ kind: 'skip', skipReason: 'raster-too-large' });
    });
});

describe('optimizePdfToFile D26 raster host orchestration', () => {
    it('creates one remove-crop derived view per job for off-crop MediaBox pages and disposes it in finally (propagating unproven termination)', async () => {
        const dir = await makeWorkDir();
        const inputPath = join(dir, 'offcrop.pdf');
        const outputPath = join(dir, 'offcrop.out.pdf');
        await writeFile(inputPath, Buffer.alloc(4096, 0x25));
        state.pageSizes = [
            {
                pageNumber: 1,
                xPoints: 0,
                yPoints: 0,
                widthPoints: 200,
                heightPoints: 200,
                rotation: 0,
                userUnit: 1,
                mediaXPoints: 0,
                mediaYPoints: 0,
                mediaWidthPoints: 200,
                mediaHeightPoints: 200,
                cropXPoints: 20,
                cropYPoints: 20,
                cropWidthPoints: 160,
                cropHeightPoints: 160,
                renderBox: 'mediabox',
            },
            {
                pageNumber: 2,
                xPoints: 0,
                yPoints: 0,
                widthPoints: 200,
                heightPoints: 200,
                rotation: 0,
                userUnit: 1,
            },
        ];

        const result = await optimizePdfToFile(
            inputPath,
            outputPath,
            { preset: 'balancedScanned' },
            { requestId: requireRequestId('opt-offcrop') },
        );
        expect(result.outcome).toBe('saved');
        expect(state.derivedViewCalls).toHaveLength(1);
        expect(state.derivedViewCalls[0]).toMatchObject({ kind: 'remove-crop', pages: [1] });
        expect(state.openCalls[0]?.derivedView).toBeDefined();
        expect(state.openCalls[0]?.sourcePath).toBe(state.openCalls[0]?.derivedView?.path);
        expect(state.derivedViewDisposeCalls).toBe(1);
        expect(state.replacedPageRequests.map((p) => p.pageNumber)).toEqual([1, 2]);

        // Unproven termination from derivedView.dispose() must propagate and block publication!
        resetState();
        state.tempRoot = dir;
        state.pageSizes = [
            {
                pageNumber: 1,
                xPoints: 0,
                yPoints: 0,
                widthPoints: 200,
                heightPoints: 200,
                rotation: 0,
                userUnit: 1,
                mediaXPoints: 0,
                mediaYPoints: 0,
                mediaWidthPoints: 200,
                mediaHeightPoints: 200,
                cropXPoints: 20,
                cropYPoints: 20,
                cropWidthPoints: 160,
                cropHeightPoints: 160,
                renderBox: 'mediabox',
            },
        ];
        state.derivedViewDisposeImpl = async () => {
            throw markUnprovenNativeTermination(
                new PdfDerivedViewError('TERMINATION_UNPROVEN', 'derived view worker still alive'),
                'derived view worker still alive',
            );
        };
        const unprovenOut = join(dir, 'offcrop-unproven.out.pdf');
        let caught: unknown;
        try {
            await optimizePdfToFile(
                inputPath,
                unprovenOut,
                { preset: 'balancedScanned' },
                { requestId: requireRequestId('opt-offcrop-k1') },
            );
        } catch (error) {
            caught = error;
        }
        expect(getUnprovenNativeTerminationDetail(caught)).toContain('derived view worker still alive');
        expect(existsSync(unprovenOut)).toBe(false);
    });

    it('keeps cancel, deadline, SOURCE_REPLACED, and TERMINATION_UNPROVEN (K1) fatal without publishing output', async () => {
        const dir = await makeWorkDir();
        const inputPath = join(dir, 'input.pdf');
        await writeFile(inputPath, Buffer.alloc(4096, 0x25));

        for (const fatalCode of ['SOURCE_REPLACED', 'DEADLINE_EXCEEDED', 'CANCELED'] as const) {
            resetState();
            state.tempRoot = dir;
            state.pageSizes = [{ pageNumber: 1, xPoints: 0, yPoints: 0, widthPoints: 200, heightPoints: 200, rotation: 0, userUnit: 1 }];
            state.renderImpl = async () => {
                throw new PdfRasterHostError('render', fatalCode, `Fatal ${fatalCode}`);
            };
            const outPath = join(dir, `out-${fatalCode}.pdf`);
            await expect(
                optimizePdfToFile(inputPath, outPath, { preset: 'balancedScanned' }, { requestId: requireRequestId(`opt-${fatalCode}`) }),
            ).rejects.toMatchObject({ code: fatalCode });
            expect(existsSync(outPath)).toBe(false);
        }

        // TERMINATION_UNPROVEN during close after a skippable page error must take precedence!
        resetState();
        state.tempRoot = dir;
        state.pageSizes = [{ pageNumber: 1, xPoints: 0, yPoints: 0, widthPoints: 200, heightPoints: 200, rotation: 0, userUnit: 1 }];
        state.renderImpl = async () => {
            throw new PdfRasterHostError('render', 'RENDER_FAILED', 'Synthetic render error');
        };
        state.closeImpl = async () => {
            throw markUnprovenNativeTermination(
                new PdfRasterHostError('close', 'TERMINATION_UNPROVEN', 'PID 4242 still running'),
                'PID 4242 still running',
            );
        };
        const outUnproven = join(dir, 'out-unproven.pdf');
        let caught: unknown;
        try {
            await optimizePdfToFile(inputPath, outUnproven, { preset: 'balancedScanned' }, { requestId: requireRequestId('opt-k1') });
        } catch (error) {
            caught = error;
        }
        expect(getUnprovenNativeTerminationDetail(caught)).toContain('PID 4242');
        expect(existsSync(outUnproven)).toBe(false);
    });
});
