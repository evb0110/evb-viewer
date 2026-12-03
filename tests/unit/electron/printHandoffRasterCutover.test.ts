import {existsSync} from 'node:fs';
import {mkdir, mkdtemp, readdir, readFile, rm, unlink, writeFile} from 'node:fs/promises';
import {tmpdir} from 'node:os';
import {join} from 'node:path';
import {afterEach, describe, expect, it, vi} from 'vitest';
import {PDF_RASTER_LIMIT_PRESETS} from '@contracts/pdfRasterJob';
import {encodePnm} from '@ocr-core/ppmRaster';
import type {IPdfPageSize} from '@evb/scan-cleanup/core/pdfPageSizes';
import type {ICreatePdfDerivedViewOptions, IPdfDerivedView} from '@electron/pdf/pdfDerivedView';
import type {
    IOpenPdfRasterJobOptions,
    IPdfRasterJob,
    IPdfRasterPageProbeRequest,
    IPdfRasterPageProbeResult,
    IPdfRasterPageRequest,
    IPdfRasterPageResult,
} from '@electron/pdf/pdfRasterHost';
import type {IHostConvertImageResult, IHostWasmConvertImageWorkerOptions} from '@node-runtime/pdfImageCombineHostWasmRunner';
import {getUnprovenNativeTerminationDetail, markUnprovenNativeTermination} from '@electron/utils/nativeTerminationProof';

const state = vi.hoisted(() => ({
    appReady: true,
    hostWasmPath: '/mock/evb-pdf-image-combine-host.wasm' as string | null,
    tempRoot: '',
    pageSizes: [] as IPdfPageSize[],
    declaredPageCount: null as number | null,
    openCalls: [] as IOpenPdfRasterJobOptions[],
    probeCalls: [] as IPdfRasterPageProbeRequest[],
    renderCalls: [] as IPdfRasterPageRequest[],
    convertCalls: [] as IHostWasmConvertImageWorkerOptions[],
    closeCalls: [] as Array<{keepStagedOutputs?: boolean; reason?: string}>,
    derivedViewCalls: [] as ICreatePdfDerivedViewOptions[],
    derivedViewDisposeCalls: 0,
    callOrder: [] as string[],
    stagedPpmPaths: [] as string[],
    printWindowLoadUrlCalls: [] as string[],
    printWindowPrintCalls: 0,
    openImpl: null as ((options: IOpenPdfRasterJobOptions) => Promise<IPdfRasterJob>) | null,
    probeImpl: null as ((request: IPdfRasterPageProbeRequest) => Promise<IPdfRasterPageProbeResult>) | null,
    renderImpl: null as ((request: IPdfRasterPageRequest, stagedDir: string) => Promise<IPdfRasterPageResult>) | null,
    convertImpl: null as ((options: IHostWasmConvertImageWorkerOptions) => Promise<IHostConvertImageResult>) | null,
    closeImpl: null as
        | ((options?: {
              keepStagedOutputs?: boolean;
              reason?: string;
          }) => Promise<{terminationProven: boolean; closeDurationMs: number; scratchRemoved: boolean; stagedDir: string}>)
        | null,
    derivedViewImpl: null as ((options: ICreatePdfDerivedViewOptions) => Promise<IPdfDerivedView>) | null,
    derivedViewDisposeImpl: null as (() => Promise<{removed: boolean; terminationProven: boolean}>) | null,
}));

vi.mock('electron', () => ({
    app: {
        isPackaged: false,
        isReady: () => state.appReady,
        getPath: () => state.tempRoot,
    },
    BrowserWindow: class MockBrowserWindow {
        private destroyed = false;
        readonly webContents = {
            on: () => this.webContents,
            once: () => this.webContents,
            removeListener: () => this.webContents,
            isDestroyed: () => this.destroyed,
            print: (_options: unknown, callback?: (success: boolean, failureReason: string) => void) => {
                state.printWindowPrintCalls += 1;
                callback?.(true, '');
            },
        };
        async loadURL(url: string) {
            state.printWindowLoadUrlCalls.push(url);
        }
        setTitle() {
            // No-op stub for print window title locking.
        }
        isDestroyed() {
            return this.destroyed;
        }
        close() {
            this.destroyed = true;
        }
        once() {
            return this;
        }
        removeListener() {
            return this;
        }
    },
}));

vi.mock('@electron/utils/appTempDir', () => ({
    getAppTempDir: () => state.tempRoot,
}));

vi.mock('@electron/features/page-ops/public/nativePageOpsPath', () => ({
    resolveNativePageOpsPath: () => '/mock/evb-pdf-page-ops',
}));

vi.mock('@evb/scan-cleanup/core/pdfPageSizes', async (importOriginal) => {
    const actual = await importOriginal<typeof import('@evb/scan-cleanup/core/pdfPageSizes')>();
    return {
        ...actual,
        readPdfPageSizeChunks: async function* () {
            const pageCount = state.declaredPageCount ?? state.pageSizes.length;
            yield {
                pageCount,
                chunkIndex: 0,
                firstPageNumber: 1,
                offset: 0,
                byteLength: 128,
                pages: state.pageSizes,
            };
        },
    };
});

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
            await mkdir(stageDir, {recursive: true});
            const derivedPath = join(stageDir, 'uncropped.pdf');
            await writeFile(derivedPath, Buffer.from('%PDF-1.4\n%derived\n%%EOF\n', 'ascii'));
            return {
                kind: options.kind,
                path: derivedPath,
                stageDir,
                witness: {dev: '2', ino: '2', size: '24', mtimeNs: '2'},
                sourceWitness: options.sourceWitness ?? {dev: '1', ino: '1', size: '1024', mtimeNs: '1'},
                assertCurrent: async () => undefined,
                trackConsumerTerminationProof: () => undefined,
                dispose: async () => {
                    state.derivedViewDisposeCalls += 1;
                    state.callOrder.push('derivedView.dispose');
                    if (state.derivedViewDisposeImpl) {
                        return state.derivedViewDisposeImpl();
                    }
                    await rm(stageDir, {recursive: true, force: true});
                    return {removed: true, terminationProven: true};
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
            await mkdir(stagedDir, {recursive: true});
            let seq = 0;
            return {
                jobId: 'mock-print-job-1',
                revisionId: 'mock-rev-1',
                numPages: state.pageSizes.length,
                rendererPid: 7272,
                rendererStartTime: '2000.0',
                engineIdentity: 'pdfjs-mock',
                stagedDir,
                sourceWitness: options.expectedSourceWitness ?? {dev: '1', ino: '1', size: '1024', mtimeNs: '1'},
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
                        view: [0, 0, 200, 300],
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
                    const width = 24;
                    const height = 16;
                    const bytes = encodePnm(width, height, channels, new Uint8Array(width * height * channels).fill(190));
                    const outputPath = join(stagedDir, `page-${request.page}-seq${seq}.ppm`);
                    await writeFile(outputPath, bytes);
                    state.stagedPpmPaths.push(outputPath);
                    return {
                        seq,
                        page: request.page,
                        outputPath,
                        width,
                        height,
                        channels,
                        format: 'P6',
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
                    jobId: 'mock-print-job-1',
                    rendererPid: 7272,
                    rendererStartTime: '2000.0',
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
                        await rm(stagedDir, {recursive: true, force: true});
                    }
                    return {
                        terminationProven: true,
                        closeDurationMs: 1,
                        scratchRemoved: !closeOptions?.keepStagedOutputs,
                        stagedDir,
                    };
                },
                cleanupStagedOutputs: async () => {
                    await rm(stagedDir, {recursive: true, force: true});
                },
            };
        },
    };
});

vi.mock('@node-runtime/pdfImageCombineHostWasmRunner', async (importOriginal) => {
    const actual = await importOriginal<typeof import('@node-runtime/pdfImageCombineHostWasmRunner')>();
    return {
        ...actual,
        tryResolvePdfImageCombineHostWasmPath: () => state.hostWasmPath,
        runPdfImageCombineHostConvertImageInWorker: async (
            options: IHostWasmConvertImageWorkerOptions,
        ): Promise<IHostConvertImageResult> => {
            state.convertCalls.push(options);
            state.callOrder.push(`convertImage:${options.format}`);
            if (state.convertImpl) {
                return state.convertImpl(options);
            }
            const stubJpeg = Buffer.from([0xff, 0xd8, 0xff, 0xe0, 0x00, 0x10, 0x4a, 0x46, 0x49, 0x46, 0x00, 0xff, 0xd9]);
            await writeFile(options.outputPath, stubJpeg);
            return {
                outputPath: options.outputPath,
                width: 24,
                height: 16,
                channels: 3,
                bytesWritten: stubJpeg.byteLength,
                logicalOutputBytes: stubJpeg.byteLength,
                allocatedOutputDiskBytes: 4096,
                wasmLinearMemoryHighWaterBytes: 65536,
                wasmLinearMemoryEndBytes: 65536,
                elapsedMs: 1,
            };
        },
    };
});

vi.mock('@electron/native-tools/runNativeToolCommand', () => ({
    runNativeToolCommand: async () => ({stdout: '', stderr: '', exitCode: 0}),
}));

const {estimatePdfRasterPageResources, PdfRasterHostError, resolvePdfRasterOpenLimits} = await import('@electron/pdf/pdfRasterHost');
const {PdfDerivedViewError} = await import('@electron/pdf/pdfDerivedView');
const {mainJobBroker} = await import('@electron/resources/jobBroker');
const {PdfImageCombineHostNativeError} = await import('@node-runtime/pdfImageCombineHostWasmRunner');
const {createRasterPrintHtmlPath, estimatePrintRasterJobResources, openNativePrintDialogForPath, planPrintPdfRasterPage} =
    await import('@electron/utils/printHandoff');

const tempDirs: string[] = [];

async function makeWorkDir() {
    const dir = await mkdtemp(join(tmpdir(), 'print-raster-cutover-unit-'));
    tempDirs.push(dir);
    state.tempRoot = dir;
    return dir;
}

function resetState() {
    state.appReady = true;
    state.hostWasmPath = '/mock/evb-pdf-image-combine-host.wasm';
    state.pageSizes = [];
    state.declaredPageCount = null;
    state.openCalls = [];
    state.probeCalls = [];
    state.renderCalls = [];
    state.convertCalls = [];
    state.closeCalls = [];
    state.derivedViewCalls = [];
    state.derivedViewDisposeCalls = 0;
    state.callOrder = [];
    state.stagedPpmPaths = [];
    state.printWindowLoadUrlCalls = [];
    state.printWindowPrintCalls = 0;
    state.openImpl = null;
    state.probeImpl = null;
    state.renderImpl = null;
    state.convertImpl = null;
    state.closeImpl = null;
    state.derivedViewImpl = null;
    state.derivedViewDisposeImpl = null;
}

afterEach(async () => {
    vi.restoreAllMocks();
    resetState();
    while (tempDirs.length > 0) {
        await rm(tempDirs.pop()!, {recursive: true, force: true});
    }
});

describe('planPrintPdfRasterPage D26 planning (no pdftoppm fallback)', () => {
    it('routes standard, rotated inset CropBox, UserUnit, disjoint CropBox, and 41,000x50 pages to pdfRasterHost', () => {
        const standard = planPrintPdfRasterPage({
            pageNumber: 1,
            xPoints: 0,
            yPoints: 0,
            widthPoints: 612,
            heightPoints: 792,
            rotation: 0,
            userUnit: 1,
            mediaXPoints: 0,
            mediaYPoints: 0,
            mediaWidthPoints: 612,
            mediaHeightPoints: 792,
        });
        expect(standard).toMatchObject({
            kind: 'render',
            pageNumber: 1,
            box: {xPoints: 0, yPoints: 0, widthPoints: 612, heightPoints: 792},
            rotation: 0,
            userUnit: 1,
            requiresRemoveCrop: false,
        });

        const rotatedCrop = planPrintPdfRasterPage({
            pageNumber: 2,
            xPoints: -64,
            yPoints: -14,
            widthPoints: 228,
            heightPoints: 192,
            rotation: 90,
            userUnit: 2,
            mediaXPoints: -100,
            mediaYPoints: -50,
            mediaWidthPoints: 300,
            mediaHeightPoints: 300,
            cropXPoints: -64,
            cropYPoints: -14,
            cropWidthPoints: 228,
            cropHeightPoints: 192,
        });
        expect(rotatedCrop).toMatchObject({
            kind: 'render',
            pageNumber: 2,
            box: {xPoints: -64, yPoints: -14, widthPoints: 228, heightPoints: 192},
            rotation: 90,
            userUnit: 2,
            requiresRemoveCrop: false,
        });

        const disjoint = planPrintPdfRasterPage({
            pageNumber: 3,
            xPoints: 250,
            yPoints: 250,
            widthPoints: 150,
            heightPoints: 150,
            rotation: 0,
            userUnit: 1,
            mediaXPoints: 0,
            mediaYPoints: 0,
            mediaWidthPoints: 200,
            mediaHeightPoints: 200,
            cropXPoints: 250,
            cropYPoints: 250,
            cropWidthPoints: 150,
            cropHeightPoints: 150,
        });
        expect(disjoint).toMatchObject({
            kind: 'render',
            pageNumber: 3,
            box: {xPoints: 0, yPoints: 0, widthPoints: 200, heightPoints: 200},
            rotation: 0,
            userUnit: 1,
            requiresRemoveCrop: false,
        });

        // 8200x10 pt at UserUnit=2 @ 180 DPI = 41,000x50 px (within Print preset 65,535 px edge / 64 MP cap!).
        const wideBanner = planPrintPdfRasterPage({
            pageNumber: 4,
            xPoints: 0,
            yPoints: 0,
            widthPoints: 8200,
            heightPoints: 10,
            rotation: 0,
            userUnit: 2,
        });
        expect(wideBanner).toMatchObject({
            kind: 'render',
            pageNumber: 4,
            widthPx: 41_000,
            heightPx: 50,
            requiresRemoveCrop: false,
        });
    });

    it('routes off-crop MediaBox to remove-crop derived view, unprovable geometry to probePage, and > 65,535 px / > 64 MP to refuse', () => {
        expect(
            planPrintPdfRasterPage({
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
            }),
        ).toMatchObject({kind: 'render', requiresRemoveCrop: true});

        expect(
            planPrintPdfRasterPage({
                pageNumber: 2,
                xPoints: 0,
                yPoints: 0,
                widthPoints: 200,
                heightPoints: 200,
                rotation: 0,
            }),
        ).toMatchObject({kind: 'probe', probeReason: 'unprovable-user-unit'});

        expect(
            planPrintPdfRasterPage({
                pageNumber: 3,
                xPoints: 0,
                yPoints: 0,
                widthPoints: 0,
                heightPoints: 200,
                rotation: 0,
                userUnit: 1,
            }),
        ).toMatchObject({kind: 'probe', probeReason: 'unprovable-box'});

        // > 64 MP single page -> refuse
        expect(
            planPrintPdfRasterPage({
                pageNumber: 4,
                xPoints: 0,
                yPoints: 0,
                widthPoints: 2500,
                heightPoints: 2500,
                rotation: 0,
                userUnit: 2,
            }),
        ).toMatchObject({kind: 'refuse', refusalReason: 'raster-too-large'});

        // > 65,535 px edge -> refuse
        expect(
            planPrintPdfRasterPage({
                pageNumber: 5,
                xPoints: 0,
                yPoints: 0,
                widthPoints: 14_000,
                heightPoints: 10,
                rotation: 0,
                userUnit: 2,
            }),
        ).toMatchObject({kind: 'refuse', refusalReason: 'raster-too-large'});
    });
});

describe('createRasterPrintHtmlPath D26 orchestration', () => {
    it('routes pages via pdfRasterHost (printRasterFallback preset, intent: print, annotations: enable, P6 -> Wasm JPEG) and unlinks P6 immediately', async () => {
        const dir = await makeWorkDir();
        const inputPath = join(dir, 'sample.pdf');
        await writeFile(inputPath, Buffer.from('%PDF-1.4\n%%EOF\n', 'ascii'));
        state.pageSizes = [
            {
                pageNumber: 1,
                xPoints: 0,
                yPoints: 0,
                widthPoints: 300,
                heightPoints: 400,
                rotation: 0,
                userUnit: 1,
                mediaXPoints: 0,
                mediaYPoints: 0,
                mediaWidthPoints: 300,
                mediaHeightPoints: 400,
            },
            {
                pageNumber: 2,
                xPoints: 10,
                yPoints: 20,
                widthPoints: 200,
                heightPoints: 100,
                rotation: 90,
                popplerRotation: 0,
                userUnit: 2,
                mediaXPoints: 0,
                mediaYPoints: 0,
                mediaWidthPoints: 240,
                mediaHeightPoints: 160,
                cropXPoints: 10,
                cropYPoints: 20,
                cropWidthPoints: 200,
                cropHeightPoints: 100,
            },
        ];

        let page1PpmExistedDuringPage2Render: boolean | null = null;
        state.renderImpl = async (request, stagedDir) => {
            if (request.page === 2 && state.stagedPpmPaths[0]) {
                page1PpmExistedDuringPage2Render = existsSync(state.stagedPpmPaths[0]);
            }
            const bytes = encodePnm(24, 16, 3, new Uint8Array(24 * 16 * 3).fill(180));
            const outputPath = join(stagedDir, `p${request.page}.ppm`);
            await writeFile(outputPath, bytes);
            state.stagedPpmPaths.push(outputPath);
            return {
                seq: request.page,
                page: request.page,
                outputPath,
                width: 24,
                height: 16,
                channels: 3,
                format: 'P6',
                bytes: bytes.byteLength,
                headerBytes: 12,
                renderDurationMs: 1,
                downloadDurationMs: 1,
                verifyDurationMs: 1,
                totalDurationMs: 3,
                rendererWorkingSetKb: 1024,
            };
        };

        const result = await createRasterPrintHtmlPath(inputPath, 'Test Print Doc');
        expect(result).not.toBeNull();
        expect(state.openCalls).toHaveLength(1);
        expect(state.openCalls[0]?.limitPreset).toBe('printRasterFallback');
        expect(state.openCalls[0]?.maxJobTotalPixels).toBe(PDF_RASTER_LIMIT_PRESETS.printRasterFallback.maxJobTotalPixels);
        expect(state.openCalls[0]?.expectedSourceWitness).toBeDefined();
        expect(state.renderCalls).toHaveLength(2);
        expect(state.renderCalls[0]).toMatchObject({
            page: 1,
            box: {xPoints: 0, yPoints: 0, widthPoints: 300, heightPoints: 400},
            rotation: 0,
            userUnit: 1,
            dpi: 180,
            intent: 'print',
            annotations: 'enable',
            channels: 3,
            retainedCallerPagesBytes: 0,
        });
        expect(state.renderCalls[1]).toMatchObject({
            page: 2,
            box: {xPoints: 10, yPoints: 20, widthPoints: 200, heightPoints: 100},
            rotation: 90,
            userUnit: 2,
            dpi: 180,
            intent: 'print',
            annotations: 'enable',
            channels: 3,
            retainedCallerPagesBytes: 13,
        });
        expect(page1PpmExistedDuringPage2Render).toBe(false);
        expect(state.convertCalls).toHaveLength(2);
        expect(state.closeCalls).toEqual([{keepStagedOutputs: false, reason: 'Print raster pages rendered'}]);
        expect(state.callOrder).toEqual([
            'openPdfRasterJob',
            'renderPage:1',
            'convertImage:jpeg',
            'renderPage:2',
            'convertImage:jpeg',
            'close:drop',
        ]);

        const files = await readdir(result!.workDir);
        expect(files.filter((name) => name.endsWith('.ppm'))).toHaveLength(0);
        expect(files.filter((name) => name.endsWith('.jpg')).sort()).toEqual(['raster-page-00001.jpg', 'raster-page-00002.jpg']);
        const html = await readFile(result!.htmlPath, 'utf8');
        expect(html).toContain('size: 300.00pt 400.00pt;');
        expect(html).toContain('size: 200.00pt 400.00pt;');
    });

    it('creates one remove-crop derived view per job (passing brokerRun) for off-crop MediaBox pages and disposes it in finally', async () => {
        const dir = await makeWorkDir();
        const inputPath = join(dir, 'offcrop.pdf');
        await writeFile(inputPath, Buffer.from('%PDF-1.4\n%%EOF\n', 'ascii'));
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

        const result = await createRasterPrintHtmlPath(inputPath, 'Offcrop Print');
        expect(result).not.toBeNull();
        expect(state.derivedViewCalls).toHaveLength(1);
        expect(state.derivedViewCalls[0]).toMatchObject({kind: 'remove-crop', pages: [1]});
        expect(state.derivedViewCalls[0]?.brokerRun).toBeDefined();
        expect(state.openCalls[0]?.derivedView).toBeDefined();
        expect(state.openCalls[0]?.sourcePath).toBe(state.openCalls[0]?.derivedView?.path);
        expect(state.derivedViewDisposeCalls).toBe(1);

        // K1: unproven termination from derivedView.dispose() propagates and quarantines workDir!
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
                new PdfDerivedViewError('TERMINATION_UNPROVEN', 'derived view worker stuck'),
                'derived view worker stuck',
            );
        };
        let caught: unknown;
        try {
            await createRasterPrintHtmlPath(inputPath, 'Offcrop K1');
        } catch (error) {
            caught = error;
        }
        expect(getUnprovenNativeTerminationDetail(caught)).toContain('derived view worker stuck');
    });

    it('probes unprovable UserUnit/box pages via probePage, updates CSS page sizes, and refuses before handoff when still unprovable', async () => {
        const dir = await makeWorkDir();
        const inputPath = join(dir, 'probe.pdf');
        await writeFile(inputPath, Buffer.from('%PDF-1.4\n%%EOF\n', 'ascii'));

        // Case 1: valid probe -> renders & updates CSS page size
        state.pageSizes = [{pageNumber: 1, xPoints: 0, yPoints: 0, widthPoints: 200, heightPoints: 200, rotation: 0}];
        state.probeImpl = async () => ({seq: 1, page: 1, view: [0, 0, 150, 250], userUnit: 2, rotate: 90});
        const okResult = await createRasterPrintHtmlPath(inputPath, 'Probed Print');
        expect(okResult).not.toBeNull();
        expect(state.probeCalls).toHaveLength(1);
        expect(state.renderCalls[0]).toMatchObject({
            page: 1,
            box: {xPoints: 0, yPoints: 0, widthPoints: 150, heightPoints: 250},
            rotation: 90,
            userUnit: 2,
        });
        const html = await readFile(okResult!.htmlPath, 'utf8');
        expect(html).toContain('size: 500.00pt 300.00pt;');

        // Case 2: unprovable after probe -> refuses before handoff (returns null, cleans scratch)
        resetState();
        state.tempRoot = dir;
        state.pageSizes = [{pageNumber: 1, xPoints: 0, yPoints: 0, widthPoints: 200, heightPoints: 200, rotation: 0}];
        state.probeImpl = async () => ({seq: 1, page: 1, view: [0, 0, 0, 0], userUnit: 1, rotate: 0});
        expect(await createRasterPrintHtmlPath(inputPath, 'Unprovable Print')).toBeNull();
        expect(state.renderCalls).toHaveLength(0);
    });

    it('refuses before handoff when host Wasm converter or Electron app is unavailable', async () => {
        const dir = await makeWorkDir();
        const inputPath = join(dir, 'sample.pdf');
        await writeFile(inputPath, Buffer.from('%PDF-1.4\n%%EOF\n', 'ascii'));
        state.pageSizes = [{pageNumber: 1, xPoints: 0, yPoints: 0, widthPoints: 200, heightPoints: 200, rotation: 0, userUnit: 1}];

        state.hostWasmPath = null;
        expect(await createRasterPrintHtmlPath(inputPath, 'No Wasm')).toBeNull();
        expect(state.openCalls).toHaveLength(0);

        resetState();
        state.tempRoot = dir;
        state.appReady = false;
        state.pageSizes = [{pageNumber: 1, xPoints: 0, yPoints: 0, widthPoints: 200, heightPoints: 200, rotation: 0, userUnit: 1}];
        expect(await createRasterPrintHtmlPath(inputPath, 'App Not Ready')).toBeNull();
        expect(state.openCalls).toHaveLength(0);
    });

    it('refuses raster fallback with the existing error message on host or JPEG conversion refusal without spawning pdftoppm', async () => {
        const dir = await makeWorkDir();
        const inputPath = join(dir, 'host-refusal.pdf');
        await writeFile(inputPath, Buffer.from('%PDF-1.4\n%%EOF\n', 'ascii'));
        state.pageSizes = [{pageNumber: 1, xPoints: 0, yPoints: 0, widthPoints: 200, heightPoints: 200, rotation: 0, userUnit: 1}];

        // Case 1: Host DIMENSION_MISMATCH refusal -> openNativePrintDialogForPath returns {success: false, error}
        state.renderImpl = async () => {
            throw new PdfRasterHostError('render', 'DIMENSION_MISMATCH', 'Synthetic userUnit mismatch');
        };
        const hostRefusal = await openNativePrintDialogForPath(undefined, inputPath, {}, 'Refused.pdf', {
            surface: 'rasterized-html',
        });
        expect(hostRefusal).toEqual({
            success: false,
            error: 'Synthetic userUnit mismatch',
        });
        expect((await readdir(dir)).filter((name) => name.startsWith('pdfExport-'))).toHaveLength(0);

        // Case 2: JPEG conversion refusal -> openNativePrintDialogForPath returns {success: false, error}
        resetState();
        state.tempRoot = dir;
        state.pageSizes = [{pageNumber: 1, xPoints: 0, yPoints: 0, widthPoints: 200, heightPoints: 200, rotation: 0, userUnit: 1}];
        state.convertImpl = async () => {
            throw new PdfImageCombineHostNativeError('too-large', 'Synthetic JPEG encode limit');
        };
        const convertRefusal = await openNativePrintDialogForPath(undefined, inputPath, {}, 'ConvertRefused.pdf', {
            surface: 'rasterized-html',
        });
        expect(convertRefusal).toEqual({
            success: false,
            error: 'Synthetic JPEG encode limit',
        });
        expect((await readdir(dir)).filter((name) => name.startsWith('pdfExport-'))).toHaveLength(0);
    });

    it('propagates SOURCE_REPLACED, DEADLINE_EXCEEDED, and TERMINATION_UNPROVEN (K1 quarantine) cleanly', async () => {
        const dir = await makeWorkDir();
        const inputPath = join(dir, 'sample.pdf');
        await writeFile(inputPath, Buffer.from('%PDF-1.4\n%%EOF\n', 'ascii'));
        state.pageSizes = [{pageNumber: 1, xPoints: 0, yPoints: 0, widthPoints: 200, heightPoints: 200, rotation: 0, userUnit: 1}];

        state.renderImpl = async () => {
            throw new PdfRasterHostError('range', 'SOURCE_REPLACED', 'Source PDF modified mid-print');
        };
        await expect(createRasterPrintHtmlPath(inputPath, 'Source Replaced')).rejects.toMatchObject({code: 'SOURCE_REPLACED'});
        expect((await readdir(dir)).filter((name) => name.startsWith('pdfExport-'))).toHaveLength(0);

        resetState();
        state.tempRoot = dir;
        state.pageSizes = [{pageNumber: 1, xPoints: 0, yPoints: 0, widthPoints: 200, heightPoints: 200, rotation: 0, userUnit: 1}];
        state.renderImpl = async () => {
            throw new PdfRasterHostError('render', 'RENDER_FAILED', 'Synthetic render error');
        };
        state.closeImpl = async () => {
            throw markUnprovenNativeTermination(
                new PdfRasterHostError('close', 'TERMINATION_UNPROVEN', 'PID 7272 still alive'),
                'PID 7272 still alive',
            );
        };

        let caught: unknown;
        try {
            await createRasterPrintHtmlPath(inputPath, 'Unproven K1');
        } catch (error) {
            caught = error;
        }
        expect(getUnprovenNativeTerminationDetail(caught)).toContain('PID 7272');
        expect((await readdir(dir)).filter((name) => name.startsWith('pdfExport-'))).toHaveLength(1);
    });

    it('preserves PRINT_RASTER_MAX_PAGES and PRINT_RASTER_MAX_TOTAL_PIXELS gates and signal abort cleanup', async () => {
        const dir = await makeWorkDir();
        const inputPath = join(dir, 'sample.pdf');
        await writeFile(inputPath, Buffer.from('%PDF-1.4\n%%EOF\n', 'ascii'));

        state.declaredPageCount = 101;
        state.pageSizes = [];
        expect(await createRasterPrintHtmlPath(inputPath, 'Too Many Pages')).toBeNull();
        expect(state.openCalls).toHaveLength(0);
        expect((await readdir(dir)).filter((name) => name.startsWith('pdfExport-'))).toHaveLength(0);

        resetState();
        state.tempRoot = dir;
        state.pageSizes = Array.from({length: 10}, (_, index) => ({
            pageNumber: index + 1,
            xPoints: 0,
            yPoints: 0,
            widthPoints: 1200,
            heightPoints: 1200,
            rotation: 0,
            userUnit: 1,
        }));
        expect(await createRasterPrintHtmlPath(inputPath, 'Too Many Pixels')).toBeNull();
        expect(state.openCalls).toHaveLength(0);
        expect((await readdir(dir)).filter((name) => name.startsWith('pdfExport-'))).toHaveLength(0);

        resetState();
        state.tempRoot = dir;
        state.pageSizes = [{pageNumber: 1, xPoints: 0, yPoints: 0, widthPoints: 200, heightPoints: 200, rotation: 0, userUnit: 1}];
        const controller = new AbortController();
        state.renderImpl = async () => {
            controller.abort(new DOMException('Print handoff canceled', 'AbortError'));
            throw new DOMException('Print handoff canceled', 'AbortError');
        };
        await expect(createRasterPrintHtmlPath(inputPath, 'Canceled Print', controller.signal)).rejects.toMatchObject({
            name: 'AbortError',
        });
        expect(state.closeCalls).toHaveLength(1);
        expect((await readdir(dir)).filter((name) => name.startsWith('pdfExport-'))).toHaveLength(0);
    });

    it('admits pdfRasterHost + JPEG Wasm conversion under one enclosing mainJobBroker.run sized for both and forwards onTerminationProof', async () => {
        const dir = await makeWorkDir();
        const inputPath = join(dir, 'large-eligible.pdf');
        await writeFile(inputPath, Buffer.from('%PDF-1.4\n%%EOF\n', 'ascii'));
        state.pageSizes = [
            {pageNumber: 1, xPoints: 0, yPoints: 0, widthPoints: 2400, heightPoints: 2800, rotation: 0, userUnit: 1},
            {pageNumber: 2, xPoints: 0, yPoints: 0, widthPoints: 200, heightPoints: 200, rotation: 0, userUnit: 1},
        ];

        const baseRasterResources = estimatePdfRasterPageResources(
            resolvePdfRasterOpenLimits(PDF_RASTER_LIMIT_PRESETS.printRasterFallback),
            {
                pagePixels: 6000 * 7000,
                hasTransparencyGroup: true,
                inventoryComplete: false,
                largestImagesDecodedBytes: [0, 0],
            },
        );
        const expectedLargePageRgbBytes = 6000 * 7000 * 3;
        const expectedEstimate = estimatePrintRasterJobResources([
            {widthPx: 6000, heightPx: 7000},
            {widthPx: 500, heightPx: 500},
        ]);
        expect(expectedEstimate.estimatedResidentBytes).toBe(
            baseRasterResources.estimatedResidentBytes + expectedLargePageRgbBytes + 32 * 1024 * 1024,
        );

        const originalCapacity = mainJobBroker.getSnapshot().capacity;
        mainJobBroker.reconfigureCapacity({
            ...originalCapacity,
            estimatedResidentBytes: 2 * 1024 * 1024 * 1024,
        });

        const brokerRunSpy = vi.spyOn(mainJobBroker, 'run');
        const workerProof = Promise.withResolvers<boolean>();
        state.convertImpl = async (options) => {
            if (options.outputPath.endsWith('raster-page-00001.jpg')) {
                options.onTerminationProof?.(workerProof.promise);
            }
            const stubJpeg = Buffer.from([0xff, 0xd8, 0xff, 0xd9]);
            await writeFile(options.outputPath, stubJpeg);
            return {
                outputPath: options.outputPath,
                width: 24,
                height: 16,
                channels: 3,
                bytesWritten: stubJpeg.byteLength,
                logicalOutputBytes: stubJpeg.byteLength,
                allocatedOutputDiskBytes: 4096,
                wasmLinearMemoryHighWaterBytes: 65536,
                wasmLinearMemoryEndBytes: 65536,
                elapsedMs: 1,
            };
        };

        try {
            const result = await createRasterPrintHtmlPath(inputPath, 'Enclosing Broker Admission');
            expect(result).not.toBeNull();
            expect(brokerRunSpy).toHaveBeenCalledTimes(1);
            const [brokerRequest] = brokerRunSpy.mock.calls[0]!;
            expect(brokerRequest.kind).toBe('print-raster-host');
            expect(brokerRequest.resources.estimatedResidentBytes).toBe(expectedEstimate.estimatedResidentBytes);

            const enclosingBrokerRun = state.openCalls[0]?.brokerRun;
            expect(enclosingBrokerRun).toBeDefined();
            expect(enclosingBrokerRun?.broker).toBe(mainJobBroker);
            expect(state.convertCalls).toHaveLength(2);
            expect(state.convertCalls[0]?.onTerminationProof).toBe(enclosingBrokerRun?.onTerminationProof);
            expect(state.convertCalls[1]?.onTerminationProof).toBe(enclosingBrokerRun?.onTerminationProof);

            expect(mainJobBroker.getSnapshot().active).toBe(1);
            workerProof.resolve(true);
            await Promise.resolve();
            await Promise.resolve();
            expect(mainJobBroker.getSnapshot().active).toBe(0);
        } finally {
            workerProof.resolve(true);
            await Promise.resolve();
            await Promise.resolve();
            mainJobBroker.reconfigureCapacity(originalCapacity);
        }
    });

    it('D21: refuses before handoff when unclamped overlap estimate exceeds the 512 MiB broker floor without opening pdfRasterHost', async () => {
        const dir = await makeWorkDir();
        const inputPath = join(dir, 'over-floor.pdf');
        await writeFile(inputPath, Buffer.from('%PDF-1.4\n%%EOF\n', 'ascii'));

        const capacityBytes = mainJobBroker.getSnapshot().capacity.estimatedResidentBytes;
        expect(capacityBytes).toBe(512 * 1024 * 1024);
        const oversizedEstimate = estimatePrintRasterJobResources([{widthPx: 6000, heightPx: 7000}]);
        expect(oversizedEstimate.estimatedResidentBytes).toBeGreaterThan(capacityBytes);

        // Single page exceeding 512 MiB floor -> refuses cleanly before opening pdfRasterHost!
        state.pageSizes = [{pageNumber: 1, xPoints: 0, yPoints: 0, widthPoints: 2400, heightPoints: 2800, rotation: 0, userUnit: 1}];
        expect(await createRasterPrintHtmlPath(inputPath, 'Over 512 MiB Floor')).toBeNull();
        expect(state.openCalls).toHaveLength(0);
        expect((await readdir(dir)).filter((name) => name.startsWith('pdfExport-'))).toHaveLength(0);

        // Mixed doc with one page exceeding 512 MiB floor -> refuses whole raster handoff cleanly!
        resetState();
        state.tempRoot = dir;
        state.pageSizes = [
            {pageNumber: 1, xPoints: 0, yPoints: 0, widthPoints: 2400, heightPoints: 2800, rotation: 0, userUnit: 1},
            {pageNumber: 2, xPoints: 0, yPoints: 0, widthPoints: 200, heightPoints: 200, rotation: 0, userUnit: 1},
        ];
        expect(await createRasterPrintHtmlPath(inputPath, 'Mixed Over Floor')).toBeNull();
        expect(state.openCalls).toHaveLength(0);
        expect((await readdir(dir)).filter((name) => name.startsWith('pdfExport-'))).toHaveLength(0);
    });

    it('propagates non-ENOENT P6 PPM unlink errors before starting the next page while ignoring ENOENT', async () => {
        const dir = await makeWorkDir();
        const inputPath = join(dir, 'unlink-error.pdf');
        await writeFile(inputPath, Buffer.from('%PDF-1.4\n%%EOF\n', 'ascii'));
        state.pageSizes = [
            {pageNumber: 1, xPoints: 0, yPoints: 0, widthPoints: 200, heightPoints: 200, rotation: 0, userUnit: 1},
            {pageNumber: 2, xPoints: 0, yPoints: 0, widthPoints: 200, heightPoints: 200, rotation: 0, userUnit: 1},
        ];

        state.renderImpl = async (request, stagedDir) => {
            const outputPath = join(stagedDir, `unremovable-p${request.page}.ppm`);
            await mkdir(outputPath, {recursive: true});
            return {
                seq: request.page,
                page: request.page,
                outputPath,
                width: 24,
                height: 16,
                channels: 3,
                format: 'P6',
                bytes: 1164,
                headerBytes: 12,
                renderDurationMs: 1,
                downloadDurationMs: 1,
                verifyDurationMs: 1,
                totalDurationMs: 3,
                rendererWorkingSetKb: 1024,
            };
        };

        let caught: unknown;
        try {
            await createRasterPrintHtmlPath(inputPath, 'Unlink Failure');
        } catch (error) {
            caught = error;
        }
        expect(caught).toBeInstanceOf(Error);
        expect((caught as NodeJS.ErrnoException).code).toBeDefined();
        expect((caught as NodeJS.ErrnoException).code).not.toBe('ENOENT');
        expect(state.renderCalls).toHaveLength(1);
        expect(state.closeCalls).toHaveLength(1);

        resetState();
        state.tempRoot = dir;
        state.pageSizes = [
            {pageNumber: 1, xPoints: 0, yPoints: 0, widthPoints: 200, heightPoints: 200, rotation: 0, userUnit: 1},
            {pageNumber: 2, xPoints: 0, yPoints: 0, widthPoints: 200, heightPoints: 200, rotation: 0, userUnit: 1},
        ];
        state.convertImpl = async (options) => {
            await unlink(options.inputPath);
            const stubJpeg = Buffer.from([0xff, 0xd8, 0xff, 0xd9]);
            await writeFile(options.outputPath, stubJpeg);
            return {
                outputPath: options.outputPath,
                width: 24,
                height: 16,
                channels: 3,
                bytesWritten: stubJpeg.byteLength,
                logicalOutputBytes: stubJpeg.byteLength,
                allocatedOutputDiskBytes: 4096,
                wasmLinearMemoryHighWaterBytes: 65536,
                wasmLinearMemoryEndBytes: 65536,
                elapsedMs: 1,
            };
        };

        const okResult = await createRasterPrintHtmlPath(inputPath, 'Unlink ENOENT OK');
        expect(okResult).not.toBeNull();
        expect(state.renderCalls).toHaveLength(2);
    });

    it('does not disguise K1 TERMINATION_UNPROVEN as canceled: true at openNativePrintDialogForPath when signal is aborted', async () => {
        const dir = await makeWorkDir();
        const inputPath = join(dir, 'cancel-unproven.pdf');
        await writeFile(inputPath, Buffer.from('%PDF-1.4\n%%EOF\n', 'ascii'));
        state.pageSizes = [{pageNumber: 1, xPoints: 0, yPoints: 0, widthPoints: 200, heightPoints: 200, rotation: 0, userUnit: 1}];

        const controller = new AbortController();
        state.renderImpl = async () => {
            controller.abort(new DOMException('Print handoff canceled', 'AbortError'));
            throw new DOMException('Print handoff canceled', 'AbortError');
        };
        state.closeImpl = async () => {
            throw markUnprovenNativeTermination(
                new PdfRasterHostError('close', 'TERMINATION_UNPROVEN', 'PID 7272 still alive after cancel'),
                'PID 7272 still alive after cancel',
            );
        };

        const result = await openNativePrintDialogForPath(undefined, inputPath, {}, 'Cancel Unproven.pdf', {
            surface: 'rasterized-html',
            signal: controller.signal,
        });
        expect(result.success).toBe(false);
        expect(result.canceled).not.toBe(true);
        expect(result.error).toContain('PID 7272 still alive after cancel');
        expect((await readdir(dir)).filter((name) => name.startsWith('pdfExport-'))).toHaveLength(1);
    });

    it('preserves the raster host staged PPM directory when JPEG encoder termination is unproven on cancel (S2)', async () => {
        const dir = await makeWorkDir();
        const inputPath = join(dir, 'jpeg-unproven.pdf');
        await writeFile(inputPath, Buffer.from('%PDF-1.4\n%%EOF\n', 'ascii'));
        state.pageSizes = [{pageNumber: 1, xPoints: 0, yPoints: 0, widthPoints: 200, heightPoints: 200, rotation: 0, userUnit: 1}];

        const controller = new AbortController();
        state.convertImpl = async () => {
            controller.abort(new DOMException('Print handoff canceled', 'AbortError'));
            throw markUnprovenNativeTermination(
                new PdfImageCombineHostNativeError('io', 'JPEG encoder worker exit unproven'),
                'JPEG encoder worker exit unproven',
            );
        };

        let caught: unknown;
        try {
            await createRasterPrintHtmlPath(inputPath, 'JPEG Unproven Cancel', controller.signal);
        } catch (error) {
            caught = error;
        }
        expect(getUnprovenNativeTerminationDetail(caught)).toContain('JPEG encoder worker exit unproven');
        // Gated host signal must not have tripped pdfRasterHost's handleJobAbort(keepStagedOutputs: false) during conversion.
        expect(state.openCalls[0]?.signal?.aborted).toBe(false);
        expect(state.closeCalls).toEqual([
            {
                keepStagedOutputs: true,
                reason: 'JPEG encoder worker exit unproven',
            },
        ]);
        expect(state.stagedPpmPaths).toHaveLength(1);
        expect(existsSync(state.stagedPpmPaths[0]!)).toBe(true);
        expect((await readdir(dir)).filter((name) => name.startsWith('pdfExport-'))).toHaveLength(1);
    });

    it('returns a print failure result instead of falling through to native PDF printing when an explicit rasterized-html surface is refused (S4)', async () => {
        const dir = await makeWorkDir();
        const inputPath = join(dir, 'explicit-raster-refusal.pdf');
        await writeFile(inputPath, Buffer.from('%PDF-1.4\n%%EOF\n', 'ascii'));

        // Case 1: > 65,535 px edge refused cleanly (createRasterPrintHtmlPath returns null)
        state.pageSizes = [{pageNumber: 1, xPoints: 0, yPoints: 0, widthPoints: 14_000, heightPoints: 10, rotation: 0, userUnit: 2}];
        const edgeRefusal = await openNativePrintDialogForPath(undefined, inputPath, {}, 'WideBanner.pdf', {
            surface: 'rasterized-html',
        });
        expect(edgeRefusal).toEqual({
            success: false,
            error: 'Rasterized print surface is unavailable for this document',
        });
        expect(state.printWindowLoadUrlCalls).toEqual([]);
        expect(state.printWindowPrintCalls).toBe(0);
        expect(state.openCalls).toHaveLength(0);
        expect((await readdir(dir)).filter((name) => name.startsWith('pdfExport-'))).toHaveLength(0);

        // Case 2: Over D21 broker capacity refused cleanly (createRasterPrintHtmlPath returns null)
        resetState();
        state.tempRoot = dir;
        state.pageSizes = [{pageNumber: 1, xPoints: 0, yPoints: 0, widthPoints: 2400, heightPoints: 2800, rotation: 0, userUnit: 1}];
        const capacityRefusal = await openNativePrintDialogForPath(undefined, inputPath, {}, 'OverCapacity.pdf', {
            surface: 'rasterized-html',
        });
        expect(capacityRefusal).toEqual({
            success: false,
            error: 'Rasterized print surface is unavailable for this document',
        });
        expect(state.printWindowLoadUrlCalls).toEqual([]);
        expect(state.printWindowPrintCalls).toBe(0);
        expect(state.openCalls).toHaveLength(0);
        expect((await readdir(dir)).filter((name) => name.startsWith('pdfExport-'))).toHaveLength(0);
    });
});
