import type * as TViMockJobBroker from '@electron/resources/jobBroker';
import type * as TViMockPdfRasterHost from '@electron/pdf/pdfRasterHost';
import type * as TViMockPdfDerivedView from '@electron/pdf/pdfDerivedView';
import type * as TPdfLib from 'pdf-lib';
import type * as TAtomicReplace from '@electron/utils/atomicReplace';
import type * as TManagedScratch from '@electron/utils/managedScratchTemp';

import {basename, dirname, join} from 'path';
import {existsSync, readdirSync} from 'fs';
import {chmod, copyFile, mkdtemp, mkdir, readFile, readdir, rm, symlink, writeFile} from 'fs/promises';
import type * as FsPromises from 'fs/promises';
import UTIF from 'utif';
import {getUnprovenNativeTerminationDetail, markUnprovenNativeTermination} from '@electron/utils/nativeTerminationProof';
import {decode as decodePng, encode as encodePng} from 'fast-png';
import {addPngPhysicalResolution} from '@pdf-core/addPngPhysicalResolution';
import {resolvePdfRasterDimensions} from '@pdf-core/popplerPageGeometry';
import type {TQpdfCommand} from '@pdf-core/qpdfCommands';

import {
    createStopPoint,
    listStagedNames,
    refuseCompletionAppend,
    restartAfterCrash,
} from '@tests/unit/electron/helpers/crashedExportRestart';
import {afterEach, beforeEach, describe, expect, it, vi} from 'vitest';

interface IManagedScratchDir {
    path: string;
    prefix: string;
}

interface IRenderedRasterSize {
    width: number;
    height: number;
}

const mocks = vi.hoisted(() => ({
    runCommand: vi.fn(),
    /** The named qpdf command behind each CLI-oracle argv the qpdf mock records. */
    qpdfCommandByArgs: new WeakMap<string[], TQpdfCommand>(),
    hostConvertImage: vi.fn(),
    openPdfRasterJob: vi.fn(),
    createPdfDerivedView: vi.fn(),
    rasterJobOpens: [] as TViMockPdfRasterHost.IOpenPdfRasterJobOptions[],
    rasterPageRequests: [] as TViMockPdfRasterHost.IPdfRasterPageRequest[],
    derivedViewRequests: [] as TViMockPdfDerivedView.ICreatePdfDerivedViewOptions[],
    stat: vi.fn(),
    rename: vi.fn(),
    // Test-only holds: a matching read or removal never settles, as if the process had stopped.
    holdReads: null as ((path: string) => boolean) | null,
    holdRemoval: null as ((path: string) => boolean) | null,
    beforeAppend: null as ((path: string, data: string) => Promise<void>) | null,
    atomicReplace: vi.fn(),
    moveFileToMissingPath: vi.fn(),
    copyFileAtomic: vi.fn(),
    makeSiblingTempPath: vi.fn((targetPath: string) => `${targetPath}.tmp`),
    createManagedScratchTempDir: vi.fn(async (_prefix: string) => ''),
    managedScratchDirs: [] as IManagedScratchDir[],
    statfs: vi.fn(),
    renderPageCount: 2,
    pdfPageCount: 2,
    nativeImageCombinePath: '/wasm/evb-pdf-image-combine-host.wasm' as string | null,
    pdfPageOpsPath: '/mock/evb_pdf_page_ops.wasm' as string | null,
    enableI1SourceDpiProbe: false,
    sourceImageDpi: 360,
    pageWidthPts: 439.6,
    pageHeightPts: 670,
    renderedRasterSizes: [] as IRenderedRasterSize[],
    requestedRenderDpis: [] as number[],
    tiffDescriptorReadCount: 0,
    // Off: the real host Wasm combiner writes the multi-page TIFF. On: a
    // placeholder is written, for page files that are not real TIFFs.
    syntheticNativeTiffCombine: false,
    nativeTiffCombinePageGroups: [] as string[][],
    nativeTiffCombineStarted: Promise.withResolvers<undefined>(),
    nativeTiffCombineBlock: false,
    nativeTiffCombineOverride: null as
        ((options: {onTerminationProof?: ((proof: Promise<boolean>) => void) | undefined}) => Promise<never>) | null,
    // Called once the native writer's temporary output exists; the writer then stops.
    nativeTiffCombineStopMidWrite: null as (() => Promise<boolean>) | null,
    pageSizeOverrides: {} as Record<
        number,
        {
            widthPts: number;
            heightPts: number;
            xPoints?: number;
            yPoints?: number;
            mediaXPoints?: number;
            mediaYPoints?: number;
            mediaWidthPoints?: number;
            mediaHeightPoints?: number;
            cropXPoints?: number;
            cropYPoints?: number;
            cropWidthPoints?: number;
            cropHeightPoints?: number;
            renderBox?: 'cropbox' | 'mediabox';
            rotation?: number;
            userUnit?: number;
        }
    >,
    broker: null as InstanceType<typeof TViMockJobBroker.JobBroker> | null,
}));

// Mirrors the production bounded stdout capture in createTextChunkAccumulator:
// every byte is delivered, but the retained buffer keeps only a bounded tail.
const MOCK_NATIVE_MAX_STDOUT_BYTES = 262_144;

function simulateBoundedStdoutCapture(output: string) {
    if (Buffer.byteLength(output, 'utf8') <= MOCK_NATIVE_MAX_STDOUT_BYTES) {
        return output;
    }
    const tailBytes = Math.floor(MOCK_NATIVE_MAX_STDOUT_BYTES * 0.9);
    return output.slice(Math.max(0, output.length - tailBytes));
}

vi.mock('fs/promises', async () => {
    const actual = await vi.importActual<typeof FsPromises>('fs/promises');
    return {
        ...actual,
        readFile: async (
            path: Parameters<typeof actual.readFile>[0],
            ...args: Parameters<typeof actual.readFile> extends [unknown, ...infer Rest] ? Rest : never
        ) => {
            if (String(path) === '/tmp/input.pdf') {
                return Buffer.from('%PDF-1.7\n%%EOF\n');
            }
            if (basename(dirname(String(path))).startsWith('render-pages-') && /\.tif{1,2}$/u.test(String(path))) {
                mocks.tiffDescriptorReadCount += 1;
            }
            if (mocks.holdReads?.(String(path))) {
                return new Promise<never>(() => undefined);
            }
            return actual.readFile(path, ...args);
        },
        appendFile: async (
            path: Parameters<typeof actual.appendFile>[0],
            data: string,
            options?: Parameters<typeof actual.appendFile>[2],
        ) => {
            await mocks.beforeAppend?.(String(path), data);
            return actual.appendFile(path, data, options);
        },
        rename: mocks.rename,
        rm: async (path: Parameters<typeof actual.rm>[0], options?: Parameters<typeof actual.rm>[1]) => {
            if (mocks.holdRemoval?.(String(path))) {
                return new Promise<void>(() => undefined);
            }
            return actual.rm(path, options);
        },
        stat: mocks.stat,
        statfs: mocks.statfs,
    };
});

// A flush matters only across a power cut, which no unit test can make. On a
// busy disk each one waits for the disk's whole journal, seconds at a time.
vi.mock('@electron/utils/fsyncPath', () => ({
    fsyncDirectory: async () => undefined,
    fsyncDirectorySync: () => undefined,
    fsyncFile: async () => undefined,
    fsyncFileSync: () => undefined,
}));
vi.mock('@electron/pdf/pdfRasterHost', async (importOriginal) => {
    const actual = await importOriginal<typeof TViMockPdfRasterHost>();
    return {
        ...actual,
        openPdfRasterJob: (options: TViMockPdfRasterHost.IOpenPdfRasterJobOptions) => mocks.openPdfRasterJob(options),
    };
});
vi.mock('@electron/pdf/pdfDerivedView', async (importOriginal) => {
    const actual = await importOriginal<typeof TViMockPdfDerivedView>();
    return {
        ...actual,
        createPdfDerivedView: (options: TViMockPdfDerivedView.ICreatePdfDerivedViewOptions) => mocks.createPdfDerivedView(options),
    };
});
vi.mock('@electron/native-tools/runNativeToolCommand', () => ({runNativeToolCommand: mocks.runCommand}));
vi.mock('@electron/features/page-ops/public/nativePageOpsPath', () => ({
    resolveNativePageOpsPath: () => mocks.pdfPageOpsPath,
}));
vi.mock('@electron/native-tools/qpdfWasmWorkerClient', async () => {
    const {buildQpdfCommandArgs} = await import('@pdf-core/qpdfCommands');
    return {
        resolveDesktopQpdfPath: () => '/mock/qpdf',
        runDesktopQpdfWasm: (command: TQpdfCommand, options?: unknown) => {
            const args = buildQpdfCommandArgs(command, {input: (path) => path, output: 'outputPath' in command ? command.outputPath : ''});
            mocks.qpdfCommandByArgs.set(args, command);
            return mocks.runCommand('/mock/qpdf', args, options);
        },
    };
});
vi.mock('@electron/image/tryCreatePdfWithNativeImageCombiner', () => ({
    isNativePdfImageCombineDisabled: () => mocks.nativeImageCombinePath === null,
}));
vi.mock('@node-runtime/pdfImageCombineHostWasmRunner', async (importOriginal) => {
    const actualRunner = await importOriginal<typeof import('@node-runtime/pdfImageCombineHostWasmRunner')>();
    const actual = await vi.importActual<typeof FsPromises>('fs/promises');
    return {
        ...actualRunner,
        tryResolvePdfImageCombineHostWasmPath: () => mocks.nativeImageCombinePath,
        runPdfImageCombineHostConvertImageInWorker: (options: {
            wasmPath: string;
            format: 'png' | 'jpeg' | 'tiff-single';
            inputPath: string;
            outputPath: string;
            dpi?: number;
            signal?: AbortSignal;
            onTerminationProof?: (proof: Promise<boolean>) => void;
        }) => mocks.hostConvertImage(options),
        runPdfImageCombineHostTiffInWorker: async (options: Parameters<typeof actualRunner.runPdfImageCombineHostTiffInWorker>[0]) => {
            mocks.nativeTiffCombinePageGroups.push([...options.inputPaths]);
            mocks.nativeTiffCombineStarted.resolve(undefined);
            if (mocks.nativeTiffCombineOverride) {
                return mocks.nativeTiffCombineOverride(options);
            }
            if (mocks.nativeTiffCombineStopMidWrite) {
                const stagedPath = options.stagedOutputPath ?? `${options.outputPath}.tmp`;
                await actual.writeFile(stagedPath, Buffer.from('partial-native-tiff'));
                const continued = await mocks.nativeTiffCombineStopMidWrite();
                if (!continued) {
                    await actual.rm(stagedPath, {force: true});
                    throw new Error('mock host WASM TIFF fallback requested');
                }
            }
            if (mocks.nativeTiffCombineBlock) {
                await new Promise<void>((_resolve, reject) => {
                    const handleAbort = () => {
                        options.signal?.removeEventListener('abort', handleAbort);
                        reject(options.signal?.reason ?? new DOMException('TIFF combine canceled', 'AbortError'));
                    };
                    if (options.signal?.aborted) {
                        handleAbort();
                        return;
                    }
                    options.signal?.addEventListener('abort', handleAbort, {once: true});
                });
            }
            if (!mocks.syntheticNativeTiffCombine) {
                return actualRunner.runPdfImageCombineHostTiffInWorker({
                    ...options,
                    wasmPath: actualRunner.resolvePdfImageCombineHostWasmPath(),
                });
            }
            await actual.writeFile(options.outputPath, Buffer.from('mock-native-tiff'));
            return {
                outputPath: options.outputPath,
                bytesWritten: 16,
                pageCount: options.inputPaths.length,
                wasmLinearMemoryBytes: 0,
            };
        },
    };
});
vi.mock('@electron/resources/jobBroker', async (importOriginal) => {
    const actual = await importOriginal<typeof TViMockJobBroker>();
    return {
        ...actual,
        mainJobBroker: new Proxy({} as TViMockJobBroker.JobBroker, {
            get(_target, property, receiver) {
                const broker = mocks.broker;
                if (!broker) {
                    throw new Error('JobBroker mock was accessed before beforeEach');
                }
                const value = Reflect.get(broker, property, receiver);
                return typeof value === 'function' ? value.bind(broker) : value;
            },
        }),
    };
});
vi.mock('pdf-lib', () => ({PDFDocument: {load: vi.fn(async () => ({getPageCount: () => mocks.pdfPageCount}))}}));

vi.mock('@electron/utils/createLogger', () => ({
    createLogger: () => ({
        debug: vi.fn(),
        info: vi.fn(),
        warn: vi.fn(),
        error: vi.fn(),
    }),
}));

vi.mock('@electron/utils/atomicReplace', () => ({
    atomicReplace: (...args: unknown[]) => mocks.atomicReplace(...args),
    makeSiblingTempPath: (...args: [string]) => mocks.makeSiblingTempPath(...args),
    moveFileToMissingPath: (...args: [string, string]) => mocks.moveFileToMissingPath(...args),
}));
vi.mock('@electron/utils/managedScratchTemp', async (importOriginal) => ({
    ...(await importOriginal<typeof TManagedScratch>()),
    createManagedScratchTempDir: (...args: [string]) => mocks.createManagedScratchTempDir(...args),
    usingManagedScratchScope: async (prefix: string, _rootPath: string, run: (scratchPath: string) => Promise<unknown>) => {
        const scratchPath = await mocks.createManagedScratchTempDir(prefix);
        let failure: unknown;
        try {
            return await run(scratchPath);
        } catch (error) {
            failure = error;
            throw error;
        } finally {
            if (getUnprovenNativeTerminationDetail(failure) === undefined) {
                await rm(scratchPath, {
                    force: true,
                    recursive: true,
                });
            }
        }
    },
}));
vi.mock('@electron/file-access/documentFileWriteAtomic', () => ({copyFileAtomic: mocks.copyFileAtomic}));

const {
    commitStagedFilePublications,
    createPageRanges,
    exportPdfAsMultiPageTiff,
    exportPdfPagesAsImages,
    promoteStagedFiles,
    createStagedFilePublicationLedger,
    rollbackStagedFilePublications,
} = await import('@electron/features/image-export/main/export');
const {IMAGE_EXPORT_MAX_NETPBM_READ_BYTES} = await import('@electron/features/image-export/main/imageExportResourceLimits');
const {buildOutputPathWithSuffix} = await import('@electron/utils/boundedPathComponent');
const {resolveSuffixedOutputPathConflicts} = await import('@electron/features/image-export/main/imageExportPathPlanning');
const {JobBroker} = await import('@electron/resources/jobBroker');
const {buildMultiPageTiffOutputSuffixes} = await import('@pdf-core/imageExportFileName');

const realPdfLib = await vi.importActual<typeof TPdfLib>('pdf-lib');
const realQpdfWasm = await vi.importActual<typeof import('@electron/native-tools/qpdfWasmWorkerClient')>(
    '@electron/native-tools/qpdfWasmWorkerClient',
);
const realPageOpsWasm = await vi.importActual<typeof import('@node-runtime/pdfPageOpsWasmRunner')>('@node-runtime/pdfPageOpsWasmRunner');
const realPageOpsWorkerClient = await vi.importActual<typeof import('@electron/native-tools/pdfPageOpsWorkerClient')>(
    '@electron/native-tools/pdfPageOpsWorkerClient',
);
const realHostWasmRunner = await vi.importActual<typeof import('@node-runtime/pdfImageCombineHostWasmRunner')>(
    '@node-runtime/pdfImageCombineHostWasmRunner',
);
const realFs = await vi.importActual<typeof FsPromises>('fs/promises');
const realAtomicReplace = await vi.importActual<typeof TAtomicReplace>('@electron/utils/atomicReplace');
const realManagedScratch = await vi.importActual<typeof TManagedScratch>('@electron/utils/managedScratchTemp');
const RESTORED_ON_NEXT_START =
    'Some files the export replaced could not be put back yet. EVB Viewer puts them back the next time it starts.';

// What an incomplete rollback tells a person about the files the export replaced.
function readRollbackOutcome(failure: unknown) {
    const errors = failure instanceof AggregateError ? failure.errors : [];
    return errors.find((error): error is Error => error instanceof Error && error.name === 'ImageExportRollbackError')?.message;
}

await Promise.allSettled([realQpdfWasm.runDesktopQpdfWasm({command: 'inspect', inspect: {kind: 'version'}})]);

function computePdftoppmRasterSize(args: string[]): IRenderedRasterSize {
    const scaleToIndex = args.indexOf('-scale-to');
    const resolutionIndex = args.indexOf('-r');
    const requestedDpi = resolutionIndex >= 0 ? Number.parseFloat(String(args[resolutionIndex + 1])) : 150;
    const effectiveDpi =
        scaleToIndex >= 0
            ? (72 * Number.parseFloat(String(args[scaleToIndex + 1]))) / Math.max(mocks.pageWidthPts, mocks.pageHeightPts)
            : requestedDpi;

    return {
        width: Math.ceil((mocks.pageWidthPts * effectiveDpi) / 72),
        height: Math.ceil((mocks.pageHeightPts * effectiveDpi) / 72),
    };
}

function expectSinglePixelPng(bytes: Uint8Array, rgb: [number, number, number]) {
    const decoded = decodePng(bytes);
    expect(decoded.width).toBe(1);
    expect(decoded.height).toBe(1);
    expect(decoded.channels).toBe(3);
    expect(Array.from(decoded.data.slice(0, 3))).toEqual(rgb);
}

describe('image export', () => {
    let tempDir = '';

    beforeEach(async () => {
        await mkdir(join(process.cwd(), '.devkit'), {recursive: true});
        tempDir = await mkdtemp(join(process.cwd(), '.devkit', 'image-export-test-'));
        mocks.runCommand.mockReset();
        mocks.hostConvertImage.mockReset();
        mocks.openPdfRasterJob.mockReset();
        mocks.createPdfDerivedView.mockReset();
        mocks.rasterJobOpens.length = 0;
        mocks.rasterPageRequests.length = 0;
        mocks.derivedViewRequests.length = 0;
        mocks.hostConvertImage.mockImplementation(
            async (options: {
                format: 'png' | 'jpeg' | 'tiff-single';
                inputPath: string;
                outputPath: string;
                dpi?: number;
                jpegQuality?: number;
                onTerminationProof?: (proof: Promise<boolean>) => void;
            }) => {
                options.onTerminationProof?.(Promise.resolve(true));
                let pixel: [number, number, number] = [1, 0, 0];
                try {
                    const inputBytes = await realFs.readFile(options.inputPath);
                    if (inputBytes.length >= 13 && inputBytes[0] === 0x50 && inputBytes[1] === 0x36) {
                        const headerEnd = inputBytes.indexOf(0x0a, inputBytes.indexOf(0x0a, 3) + 1) + 1;
                        if (headerEnd > 0 && headerEnd + 3 <= inputBytes.length) {
                            pixel = [inputBytes[headerEnd]!, inputBytes[headerEnd + 1]!, inputBytes[headerEnd + 2]!];
                        }
                    }
                } catch {
                    // Fallback synthetic pixel when test passes mock input path.
                }
                const pageMatch = basename(options.inputPath).match(/page-(\d+)/u);
                const pageNumber = pageMatch ? Number.parseInt(pageMatch[1]!, 10) : pixel[0];
                let encoded: Uint8Array;
                if (options.format === 'tiff-single') {
                    const rgba =
                        pixel[1] !== 0 || pixel[2] !== 0 || pixel[0] === 255
                            ? new Uint8Array([pixel[0], pixel[1], pixel[2], 255])
                            : new Uint8Array([pageNumber === 1 ? 255 : 0, pageNumber === 2 ? 255 : 0, 0, 255]);
                    encoded = new Uint8Array(UTIF.encodeImage(rgba, 1, 1));
                } else if (options.format === 'png') {
                    const rawPng = encodePng({
                        width: 1,
                        height: 1,
                        channels: 3,
                        depth: 8,
                        data: new Uint8Array(pixel),
                    });
                    encoded = addPngPhysicalResolution(rawPng, options.dpi ?? 300);
                } else {
                    const label = Buffer.from(`page-${pageNumber}-jpg`);
                    encoded = Buffer.concat([
                        Buffer.from([0xff, 0xd8, 0xff, 0xfe, 0x00, label.length + 2]),
                        label,
                        Buffer.from([0xff, 0xd9]),
                    ]);
                }
                await writeFile(options.outputPath, encoded);
                return {
                    outputPath: options.outputPath,
                    width: 1,
                    height: 1,
                    channels: 3,
                    bytesWritten: encoded.byteLength,
                    logicalOutputBytes: encoded.byteLength,
                    allocatedOutputDiskBytes: encoded.byteLength,
                    wasmLinearMemoryHighWaterBytes: 0,
                    wasmLinearMemoryEndBytes: 0,
                    elapsedMs: 1,
                };
            },
        );
        mocks.openPdfRasterJob.mockImplementation(async (options: TViMockPdfRasterHost.IOpenPdfRasterJobOptions) => {
            if (options.signal?.aborted) {
                throw Object.assign(new Error('The operation was aborted'), {name: 'AbortError'});
            }
            mocks.rasterJobOpens.push(options);
            const stagedDir = await mkdtemp(join(options.scratchRoot ?? tempDir, 'mock-raster-staged-'));
            const proof = Promise.withResolvers<boolean>();
            options.brokerRun?.onTerminationProof(proof.promise);
            options.derivedView?.trackConsumerTerminationProof(proof.promise);
            let seq = 0;
            let closed = false;
            return {
                jobId: 'mock-raster-job',
                revisionId: 'mock-rev',
                numPages: mocks.pdfPageCount,
                rendererPid: 12345,
                rendererStartTime: 'mock-start',
                engineIdentity: 'pdfjs-mock',
                stagedDir,
                sourceWitness: {dev: '1', ino: '1', size: '16', mtimeNs: '1'},
                renderPage: async (request: TViMockPdfRasterHost.IPdfRasterPageRequest) => {
                    if (options.signal?.aborted || request.signal?.aborted) {
                        throw Object.assign(new Error('The operation was aborted'), {name: 'AbortError'});
                    }
                    mocks.rasterPageRequests.push(request);
                    mocks.requestedRenderDpis.push(request.dpi);
                    const dims = resolvePdfRasterDimensions(
                        {
                            widthPoints: request.box.widthPoints,
                            heightPoints: request.box.heightPoints,
                            rotation: request.rotation,
                            userUnit: request.userUnit,
                        },
                        request.dpi,
                    );
                    mocks.renderedRasterSizes.push({width: dims.widthPx, height: dims.heightPx});
                    seq += 1;
                    const outPath = join(stagedDir, `page-${request.page}.ppm`);
                    const bytes = Buffer.concat([Buffer.from('P6\n1 1\n255\n'), Buffer.from([request.page & 0xff, 0, 0])]);
                    await realFs.writeFile(outPath, bytes);
                    return {
                        seq,
                        page: request.page,
                        outputPath: outPath,
                        width: 1,
                        height: 1,
                        channels: 3 as const,
                        format: 'P6' as const,
                        bytes: bytes.byteLength,
                        headerBytes: 11,
                        renderDurationMs: 1,
                        downloadDurationMs: 1,
                        verifyDurationMs: 1,
                        totalDurationMs: 3,
                        rendererWorkingSetKb: 1024,
                    };
                },
                getMetrics: () => ({
                    jobId: 'mock-raster-job',
                    rendererPid: 12345,
                    rendererStartTime: 'mock-start',
                    engineIdentity: 'pdfjs-mock',
                    rangeRequests: 1,
                    aggregateReadBytes: 16,
                    uniqueReadBytes: 16,
                    pagesRendered: seq,
                    peakScratchReservedBytes: 1024,
                    peakRendererWorkingSetKb: 1024,
                    openDurationMs: 1,
                    closeDurationMs: 1,
                    terminationProven: closed ? true : null,
                }),
                close: async (closeOptions?: {keepStagedOutputs?: boolean}) => {
                    closed = true;
                    proof.resolve(true);
                    let scratchRemoved = false;
                    if (closeOptions?.keepStagedOutputs === false) {
                        await rm(stagedDir, {recursive: true, force: true}).catch(() => undefined);
                        scratchRemoved = true;
                    }
                    return {
                        terminationProven: true,
                        closeDurationMs: 1,
                        scratchRemoved,
                        stagedDir,
                    };
                },
                cleanupStagedOutputs: async () => {
                    await rm(stagedDir, {recursive: true, force: true}).catch(() => undefined);
                },
            };
        });
        mocks.createPdfDerivedView.mockImplementation(async (options: TViMockPdfDerivedView.ICreatePdfDerivedViewOptions) => {
            options.signal?.throwIfAborted();
            mocks.derivedViewRequests.push(options);
            const stageDir = await mkdtemp(join(options.scratchRoot ?? tempDir, 'mock-derived-view-'));
            const stagedPath = join(stageDir, 'uncropped.pdf');
            await realFs.writeFile(stagedPath, '%PDF-1.7\n%%EOF\n');
            const consumerProofs: Promise<boolean>[] = [];
            return {
                kind: options.kind,
                path: stagedPath,
                stageDir,
                witness: {dev: '1', ino: '2', size: '16', mtimeNs: '1'},
                sourceWitness: options.sourceWitness ?? {dev: '1', ino: '1', size: '16', mtimeNs: '1'},
                assertCurrent: async () => undefined,
                trackConsumerTerminationProof: (proof: Promise<boolean>) => {
                    consumerProofs.push(proof);
                },
                dispose: async () => {
                    const results = await Promise.all(consumerProofs.map((p) => p.catch(() => false)));
                    if (!results.every((ok) => ok === true)) {
                        const detail = 'Derived view consumer exit not proven';
                        throw markUnprovenNativeTermination(new Error(detail), detail);
                    }
                    await rm(stageDir, {recursive: true, force: true}).catch(() => undefined);
                    return {removed: true, terminationProven: true};
                },
            };
        });
        mocks.stat.mockReset();
        mocks.statfs.mockReset();
        mocks.rename.mockReset();
        mocks.holdReads = null;
        mocks.holdRemoval = null;
        mocks.beforeAppend = null;
        mocks.atomicReplace.mockReset();
        mocks.moveFileToMissingPath.mockReset();
        mocks.moveFileToMissingPath.mockImplementation(realAtomicReplace.moveFileToMissingPath);
        mocks.copyFileAtomic.mockReset();
        mocks.copyFileAtomic.mockImplementation(async (sourcePath: string, targetPath: string) => {
            await copyFile(sourcePath, targetPath);
        });
        mocks.makeSiblingTempPath.mockReset();
        mocks.makeSiblingTempPath.mockImplementation(realAtomicReplace.makeSiblingTempPath);
        mocks.managedScratchDirs.length = 0;
        mocks.createManagedScratchTempDir.mockImplementation(async (prefix: string) => {
            const path = await realManagedScratch.createManagedScratchTempDir(prefix as TManagedScratch.TManagedScratchPrefix, tempDir);
            mocks.managedScratchDirs.push({
                path,
                prefix,
            });
            return path;
        });
        mocks.renderPageCount = 2;
        mocks.pdfPageCount = 2;
        mocks.nativeImageCombinePath = '/wasm/evb-pdf-image-combine-host.wasm';
        mocks.pdfPageOpsPath = '/mock/evb_pdf_page_ops.wasm';
        mocks.enableI1SourceDpiProbe = false;
        mocks.sourceImageDpi = 360;
        mocks.pageWidthPts = 439.6;
        mocks.pageHeightPts = 670;
        mocks.renderedRasterSizes.length = 0;
        mocks.requestedRenderDpis.length = 0;
        mocks.tiffDescriptorReadCount = 0;
        mocks.syntheticNativeTiffCombine = false;
        mocks.nativeTiffCombinePageGroups.length = 0;
        mocks.nativeTiffCombineStarted = Promise.withResolvers<undefined>();
        mocks.nativeTiffCombineBlock = false;
        mocks.nativeTiffCombineOverride = null;
        mocks.nativeTiffCombineStopMidWrite = null;
        mocks.pageSizeOverrides = {};
        mocks.broker = new JobBroker({
            cpuTokens: 4,
            estimatedResidentBytes: 4 * 1024 ** 3,
            nativeProcesses: 4,
            ioWeight: 8,
        });
        mocks.stat.mockImplementation(async () => ({
            isFile: () => true,
            size: 1024,
        }));
        mocks.statfs.mockResolvedValue({
            bavail: 10_000_000,
            bsize: 4096,
        });
        mocks.rename.mockImplementation(async (sourcePath: string, targetPath: string) => {
            await writeFile(targetPath, await readFile(sourcePath));
            await rm(sourcePath, {force: true});
        });
        mocks.atomicReplace.mockImplementation(async (sourcePath: string, targetPath: string) => {
            await realFs.rename(sourcePath, targetPath);
        });
        mocks.runCommand.mockImplementation(async (command: string, args: string[], options?: {onStdout?: (chunk: string) => void}) => {
            if (command === '/mock/qpdf' && args[0] === '--show-npages') {
                return {
                    stdout: String(mocks.pdfPageCount),
                    stderr: '',
                    exitCode: 0,
                };
            }

            if (command === mocks.pdfPageOpsPath && args[0] === 'page-sizes') {
                const outputPath = args[args.indexOf('--output') + 1];
                if (typeof outputPath !== 'string') {
                    throw new Error('Expected page-sizes --output path');
                }
                const header = JSON.stringify({
                    format: 'evb-pdf-page-sizes',
                    schemaVersion: 1,
                    declaredPageCount: mocks.pdfPageCount,
                    reachablePageCount: mocks.pdfPageCount,
                    pageCount: mocks.pdfPageCount,
                    chunkBytes: 4 * 1024 * 1024,
                    dominantImageAnalysis: 'skipped',
                });
                const lines = [header];
                const chunkSize = 1000;
                for (let first = 1, chunkIndex = 0; first <= mocks.pdfPageCount; first += chunkSize, chunkIndex += 1) {
                    const last = Math.min(mocks.pdfPageCount, first + chunkSize - 1);
                    const pages = [];
                    for (let page = first; page <= last; page += 1) {
                        const overriddenSize = mocks.pageSizeOverrides[page];
                        const widthPoints = overriddenSize?.widthPts ?? mocks.pageWidthPts;
                        const heightPoints = overriddenSize?.heightPts ?? mocks.pageHeightPts;
                        pages.push({
                            pageNumber: page,
                            xPoints: overriddenSize?.xPoints ?? 0,
                            yPoints: overriddenSize?.yPoints ?? 0,
                            widthPoints,
                            heightPoints,
                            mediaXPoints: overriddenSize?.mediaXPoints ?? 0,
                            mediaYPoints: overriddenSize?.mediaYPoints ?? 0,
                            mediaWidthPoints: overriddenSize?.mediaWidthPoints ?? widthPoints,
                            mediaHeightPoints: overriddenSize?.mediaHeightPoints ?? heightPoints,
                            ...(overriddenSize?.cropXPoints === undefined ? {} : {cropXPoints: overriddenSize.cropXPoints}),
                            ...(overriddenSize?.cropYPoints === undefined ? {} : {cropYPoints: overriddenSize.cropYPoints}),
                            ...(overriddenSize?.cropWidthPoints === undefined ? {} : {cropWidthPoints: overriddenSize.cropWidthPoints}),
                            ...(overriddenSize?.cropHeightPoints === undefined ? {} : {cropHeightPoints: overriddenSize.cropHeightPoints}),
                            ...(overriddenSize?.renderBox === undefined ? {} : {renderBox: overriddenSize.renderBox}),
                            rotation: overriddenSize?.rotation ?? 0,
                            userUnit: overriddenSize?.userUnit ?? 1,
                        });
                    }
                    lines.push(JSON.stringify({chunkIndex, firstPageNumber: first, pages}));
                }
                await realFs.writeFile(outputPath, `${lines.join('\n')}\n`, 'utf8');
                return {
                    stdout: '',
                    stderr: '',
                    exitCode: 0,
                };
            }

            if (command === '/mock/pdfinfo') {
                const firstPageArgIndex = args.indexOf('-f');
                const firstPage = firstPageArgIndex >= 0 ? Number.parseInt(String(args[firstPageArgIndex + 1]), 10) : 1;
                const lastPageArgIndex = args.indexOf('-l');
                const lastPage = lastPageArgIndex >= 0 ? Number.parseInt(String(args[lastPageArgIndex + 1]), 10) : mocks.pdfPageCount;

                const lines = [`Pages:           ${mocks.pdfPageCount}`];
                for (let page = firstPage; page <= lastPage; page += 1) {
                    const overriddenSize = mocks.pageSizeOverrides[page];
                    lines.push(`Page ${String(page).padStart(4, ' ')} rot:  0`);
                    lines.push(
                        `Page ${String(page).padStart(4, ' ')} size:  ${overriddenSize?.widthPts ?? mocks.pageWidthPts} x ${overriddenSize?.heightPts ?? mocks.pageHeightPts} pts`,
                    );
                }
                const fullOutput = lines.join('\n');
                // The real runner streams every stdout byte before the bounded
                // capture trims its retained buffer, so deliver full chunks here.
                for (let offset = 0; offset < fullOutput.length; offset += 4096) {
                    options?.onStdout?.(fullOutput.slice(offset, offset + 4096));
                }

                return {
                    stdout: simulateBoundedStdoutCapture(fullOutput),
                    stderr: '',
                    exitCode: 0,
                };
            }

            if (args[0] === 'inspect-scan-cleanup-pdf') {
                if (args.includes('--close-session')) {
                    return {stdout: '{"closed":true}', stderr: '', exitCode: 0};
                }
                const pagesArgIndex = args.indexOf('--pages');
                const rangeArgIndex = args.indexOf('--pages-range');
                let requestedPages: number[];
                if (pagesArgIndex >= 0) {
                    requestedPages = String(args[pagesArgIndex + 1] ?? '')
                        .split(',')
                        .map((value) => Number.parseInt(value, 10))
                        .filter((value) => Number.isSafeInteger(value) && value > 0);
                } else if (rangeArgIndex >= 0) {
                    const [firstStr, lastStr] = String(args[rangeArgIndex + 1] ?? '1:1').split(':');
                    const first = Math.max(1, Number.parseInt(firstStr ?? '1', 10));
                    const last = Math.min(mocks.pdfPageCount, Number.parseInt(lastStr ?? String(mocks.pdfPageCount), 10));
                    requestedPages = Array.from({length: Math.max(0, last - first + 1)}, (_, index) => first + index);
                } else {
                    requestedPages = Array.from({length: mocks.pdfPageCount}, (_, index) => index + 1);
                }
                return {
                    stdout: JSON.stringify({
                        pageCount: mocks.pdfPageCount,
                        pages: requestedPages.map((pageNumber) => ({
                            pageNumber,
                            rasterInventoryComplete: true,
                            hasAnnotations: false,
                            rasterUses: mocks.enableI1SourceDpiProbe
                                ? [
                                      {
                                          kind: 'image',
                                          widthPx: 100,
                                          heightPx: 100,
                                          bitsPerComponent: 8,
                                          objectNumber: 1,
                                          xPpi: mocks.sourceImageDpi,
                                          yPpi: mocks.sourceImageDpi,
                                          filters: ['DCTDecode'],
                                          encoding: 'jpeg',
                                          hasJbig2Globals: false,
                                          hasDecodeParms: false,
                                          placement: [1, 0, 0, 1, 0, 0],
                                      },
                                  ]
                                : [],
                        })),
                    }),
                    stderr: '',
                    exitCode: 0,
                };
            }

            if (command === mocks.nativeImageCombinePath) {
                expect(args).toContain('png');
                const outputArgIndex = args.indexOf('--output');
                const outputPath = args[outputArgIndex + 1];
                if (typeof outputPath !== 'string') {
                    throw new Error('Expected native image combiner output path');
                }
                await writeFile(outputPath, 'native-png');
                return {
                    stdout: '',
                    stderr: '',
                    exitCode: 0,
                };
            }

            if (command !== '/mock/pdftoppm') {
                throw new Error(`Unexpected command: ${command}`);
            }

            const prefix = args[args.length - 1];
            if (typeof prefix !== 'string') {
                throw new Error('Expected pdftoppm output prefix');
            }

            const dpiArgIndex = args.indexOf('-r');
            if (dpiArgIndex >= 0) {
                mocks.requestedRenderDpis.push(Number.parseFloat(String(args[dpiArgIndex + 1])));
            }

            const formatArg = args.includes('-png') ? '-png' : args.includes('-jpeg') ? '-jpeg' : args.includes('-tiff') ? '-tiff' : '-ppm';
            const extension = formatArg === '-png' ? 'png' : formatArg === '-jpeg' ? 'jpg' : formatArg === '-tiff' ? 'tif' : 'ppm';

            const firstPageArgIndex = args.indexOf('-f');
            const lastPageArgIndex = args.indexOf('-l');
            const firstPage = firstPageArgIndex >= 0 ? Number.parseInt(String(args[firstPageArgIndex + 1]), 10) : 1;
            const lastPage = lastPageArgIndex >= 0 ? Number.parseInt(String(args[lastPageArgIndex + 1]), 10) : mocks.renderPageCount;
            const rasterSize = computePdftoppmRasterSize(args);

            for (let page = firstPage; page <= lastPage; page += 1) {
                mocks.renderedRasterSizes.push(rasterSize);
                const pageBytes =
                    extension === 'tif'
                        ? Buffer.from(UTIF.encodeImage(new Uint8Array([page === 1 ? 255 : 0, page === 2 ? 255 : 0, 0, 255]), 1, 1))
                        : extension === 'ppm'
                          ? Buffer.concat([Buffer.from('P6\n1 1\n255\n'), Buffer.from([page, 0, 0])])
                          : Buffer.from(`page-${page}-${extension}`);
                await writeFile(`${prefix}-${page}.${extension}`, pageBytes);
            }

            return {
                stdout: '',
                stderr: '',
                exitCode: 0,
            };
        });
    });

    afterEach(async () => {
        if (tempDir) {
            expect(mocks.managedScratchDirs.every(({path}) => !existsSync(path))).toBe(true);
            await rm(tempDir, {
                recursive: true,
                force: true,
            });
        }
    });

    it('creates a multi-page TIFF without host tool fallbacks', async () => {
        const outputPath = join(tempDir, 'exported.tiff');
        const controller = new AbortController();

        const resultPaths = await exportPdfAsMultiPageTiff('/tmp/input.pdf', outputPath, {
            cancelGroup: 'tiff-export-1',
            signal: controller.signal,
        });
        expect(resultPaths).toEqual([outputPath]);

        const outputBytes = new Uint8Array(await readFile(outputPath));
        const ifds = UTIF.decode(outputBytes);
        expect(ifds.length).toBeGreaterThanOrEqual(2);

        UTIF.decodeImage(outputBytes, ifds[0]!);
        UTIF.decodeImage(outputBytes, ifds[1]!);

        const firstRgba = UTIF.toRGBA8(ifds[0]!);
        const secondRgba = UTIF.toRGBA8(ifds[1]!);

        expect(Array.from(firstRgba.slice(0, 4))).toEqual([255, 0, 0, 255]);
        expect(Array.from(secondRgba.slice(0, 4))).toEqual([0, 255, 0, 255]);

        expect(mocks.openPdfRasterJob).toHaveBeenCalledTimes(1);
        expect(mocks.rasterJobOpens[0]).toMatchObject({
            limitPreset: 'imageExport',
            ownerId: 'tiff-export-1',
            signal: controller.signal,
        });
        expect(mocks.rasterPageRequests).toHaveLength(2);
        expect(mocks.rasterPageRequests[0]).toMatchObject({
            page: 1,
            intent: 'display',
            layerPolicy: 'pdf-default',
            annotations: 'enable',
            channels: 3,
            timeoutMs: 180_000,
            signal: controller.signal,
        });
        expect(mocks.runCommand).not.toHaveBeenCalledWith('/mock/pdftoppm', expect.any(Array), expect.anything());
        expect(mocks.runCommand).toHaveBeenCalledWith(
            '/mock/qpdf',
            ['--show-npages', '/tmp/input.pdf'],
            expect.objectContaining({
                cancelGroup: 'tiff-export-1',
                signal: controller.signal,
            }),
        );
    });

    it('cancels a TIFF combine without publishing output or retaining scratch', async () => {
        mocks.renderPageCount = 2;
        mocks.pdfPageCount = 2;
        mocks.nativeTiffCombineBlock = true;
        const controller = new AbortController();
        const outputPath = join(tempDir, 'combine-canceled.tiff');
        const exportPromise = exportPdfAsMultiPageTiff('/tmp/input.pdf', outputPath, {signal: controller.signal});

        await mocks.nativeTiffCombineStarted.promise;
        controller.abort(new DOMException('combine canceled', 'AbortError'));

        await expect(exportPromise).rejects.toMatchObject({
            name: 'AbortError',
            message: 'combine canceled',
        });
        expect(existsSync(outputPath)).toBe(false);
        expect(existsSync(`${outputPath}.tmp`)).toBe(false);
        expect(mocks.nativeTiffCombinePageGroups).toHaveLength(1);
    });

    it('publishes a multi-page TIFF with a same-directory rename when the app temp folder is on another device', async () => {
        mocks.renderPageCount = 2;
        mocks.pdfPageCount = 2;
        mocks.atomicReplace.mockImplementation(realAtomicReplace.atomicReplace);
        mocks.rename.mockImplementation(async (sourcePath: string, targetPath: string) => {
            if (dirname(sourcePath) !== dirname(targetPath)) {
                throw Object.assign(new Error('Cross-device link'), {code: 'EXDEV'});
            }
            await realFs.rename(sourcePath, targetPath);
        });
        const outputPath = join(tempDir, 'cross-device.tiff');

        await expect(exportPdfAsMultiPageTiff('/tmp/input.pdf', outputPath)).resolves.toEqual([outputPath]);

        expect(UTIF.decode(new Uint8Array(await readFile(outputPath)))).toHaveLength(2);
        expect(readdirSync(tempDir).filter((name) => name.endsWith('.tmp'))).toEqual([]);
    });

    it('leaves no TIFF part beside the target when export is canceled after the first part is staged', async () => {
        mocks.renderPageCount = 50;
        mocks.pdfPageCount = 50;
        const controller = new AbortController();
        const defaultOpenJob = mocks.openPdfRasterJob.getMockImplementation()!;
        mocks.openPdfRasterJob.mockImplementation(async (options: TViMockPdfRasterHost.IOpenPdfRasterJobOptions) => {
            if (mocks.rasterJobOpens.length > 0) {
                controller.abort();
            }
            return defaultOpenJob(options);
        });
        const outputPath = join(tempDir, 'canceled-after-first-part.tiff');

        await expect(exportPdfAsMultiPageTiff('/tmp/input.pdf', outputPath, {signal: controller.signal})).rejects.toThrow(
            'The operation was aborted',
        );

        expect(mocks.nativeTiffCombinePageGroups).toHaveLength(1);
        expect(readdirSync(tempDir)).toEqual([]);
    });

    it('plans past former page-count limits in bounded lazy ranges', () => {
        for (const pageCount of [501, 100_001]) {
            let batchCount = 0;
            let coveredPages = 0;
            let previousLastPage = 0;
            for (const pageRange of createPageRanges(pageCount, 25)) {
                expect(pageRange.firstPage).toBe(previousLastPage + 1);
                expect(pageRange.lastPage - pageRange.firstPage + 1).toBeLessThanOrEqual(25);
                coveredPages += pageRange.lastPage - pageRange.firstPage + 1;
                previousLastPage = pageRange.lastPage;
                batchCount += 1;
            }

            expect(coveredPages).toBe(pageCount);
            expect(previousLastPage).toBe(pageCount);
            expect(batchCount).toBe(Math.ceil(pageCount / 25));
        }
        expect(mocks.runCommand).not.toHaveBeenCalled();
    });

    it('refuses an export when the target volume cannot hold its projected staging bytes', async () => {
        mocks.statfs.mockResolvedValue({
            bavail: 0,
            bsize: 4096,
        });
        const outputPath = join(tempDir, 'low-space.png');

        await expect(exportPdfPagesAsImages('/tmp/input.pdf', outputPath)).rejects.toThrow(
            'Image export does not have enough free space for projected staging',
        );
        expect(mocks.openPdfRasterJob).not.toHaveBeenCalled();
        expect(mocks.runCommand).not.toHaveBeenCalledWith('/mock/pdftoppm', expect.any(Array), expect.anything());
    });

    it('keeps an oversized page inside the PPM read limit instead of scaling it up past the limit', async () => {
        mocks.enableI1SourceDpiProbe = true;
        mocks.sourceImageDpi = 1200;
        mocks.pageWidthPts = 1000;
        mocks.pageHeightPts = 1000;
        mocks.renderPageCount = 1;
        mocks.pdfPageCount = 1;

        const outputPath = join(tempDir, 'oversized.png');

        await expect(exportPdfPagesAsImages('/tmp/input.pdf', outputPath)).resolves.toEqual([outputPath]);

        const rasterSize = mocks.renderedRasterSizes[0];
        expect(rasterSize).toBeDefined();
        expect(rasterSize!.width * rasterSize!.height * 3).toBeLessThan(IMAGE_EXPORT_MAX_NETPBM_READ_BYTES);
    });

    it.each(['page-sizes', 'inspect-scan-cleanup-pdf'])(
        'fails a scoped export and keeps its pages while %s may still read them',
        async (probeCommand) => {
            mocks.enableI1SourceDpiProbe = true;
            mocks.renderPageCount = 1;
            mocks.pdfPageCount = 2;
            const appTempRoot = join(tempDir, 'app-temp');
            const defaultRunCommand = mocks.runCommand.getMockImplementation();
            if (!defaultRunCommand) {
                throw new Error('Expected default command mock');
            }
            let probedPdfPath = '';
            mocks.runCommand.mockImplementation(async (command: string, args: string[], options?: unknown) => {
                if (command === '/mock/qpdf' && args.includes('--pages')) {
                    const subsetPdfPath = args.at(-1)!;
                    await writeFile(subsetPdfPath, '%PDF-1.7 subset');
                    return {
                        stdout: '',
                        stderr: '',
                        exitCode: 0,
                    };
                }
                if (args[0] === probeCommand) {
                    const inputIndex = args.indexOf('--input');
                    probedPdfPath = inputIndex >= 0 ? args[inputIndex + 1]! : args.at(-1)!;
                    throw markUnprovenNativeTermination(new Error(`${probeCommand} timed out`), `${probeCommand} was not proven dead`);
                }
                return defaultRunCommand(command, args, options);
            });
            const outputPath = join(tempDir, 'scoped-probe.png');

            await expect(
                exportPdfPagesAsImages('/tmp/input.pdf', outputPath, {
                    pageNumbers: [2],
                    scratch: {using: (prefix, run) => realManagedScratch.usingManagedScratchScope(prefix, appTempRoot, run)},
                }),
            ).rejects.toThrow(`${probeCommand} timed out`);

            await expect(readFile(probedPdfPath, 'utf8')).resolves.toBe('%PDF-1.7 subset');
            expect(existsSync(outputPath)).toBe(false);
        },
    );

    it('fails a multi-page TIFF export with the host combine error, without a JavaScript writer or published output', async () => {
        const failure = new Error('evb-pdf-image-combine-host(combine-tiff) failed');
        mocks.nativeTiffCombineOverride = async () => {
            throw failure;
        };
        const outputPath = join(tempDir, 'host-combine-failed.tiff');

        await expect(exportPdfAsMultiPageTiff('/tmp/input.pdf', outputPath)).rejects.toBe(failure);

        expect(mocks.nativeTiffCombinePageGroups).toHaveLength(1);
        expect(existsSync(outputPath)).toBe(false);
        expect(listStagedNames(tempDir)).toEqual([]);
    });

    it('keeps long multi-page image export names distinct within the filesystem limit', async () => {
        const outputPath = join(tempDir, `${'long-export-name-'.repeat(20)}.png`);
        const firstOutputPath = join(tempDir, `${'long-export-name-'.repeat(20).slice(0, 247)}-001.png`);
        const secondOutputPath = join(tempDir, `${'long-export-name-'.repeat(20).slice(0, 247)}-002.png`);
        let stagedPathIndex = 0;
        mocks.makeSiblingTempPath.mockImplementation(() => join(tempDir, `.staged-image-${(stagedPathIndex += 1)}.tmp`));

        await expect(exportPdfPagesAsImages('/tmp/input.pdf', outputPath)).resolves.toEqual([firstOutputPath, secondOutputPath]);

        expect(Buffer.byteLength(basename(firstOutputPath), 'utf8')).toBeLessThanOrEqual(255);
        expect(Buffer.byteLength(basename(secondOutputPath), 'utf8')).toBeLessThanOrEqual(255);
        expect(firstOutputPath).not.toBe(secondOutputPath);
    });

    it('chooses non-conflicting derived image paths before rendering multi-file exports', async () => {
        const outputPath = join(tempDir, 'exported.png');
        const firstExistingPath = join(tempDir, 'exported-001.png');
        const firstOutputPath = join(tempDir, 'exported-001-1.png');
        const secondOutputPath = join(tempDir, 'exported-002.png');
        await writeFile(firstExistingPath, 'existing-page');

        await expect(exportPdfPagesAsImages('/tmp/input.pdf', outputPath)).resolves.toEqual([firstOutputPath, secondOutputPath]);

        expect(await readFile(firstExistingPath, 'utf8')).toBe('existing-page');
        expect(existsSync(firstOutputPath)).toBe(true);
        expect(existsSync(secondOutputPath)).toBe(true);
    });

    it.each(['a'.repeat(251), '文'.repeat(83)])('preserves page and conflict suffixes across render chunks for %s', async (stem) => {
        mocks.pdfPageCount = 7;
        mocks.renderPageCount = 7;
        let stagedIndex = 0;
        mocks.makeSiblingTempPath.mockImplementation(() => join(tempDir, `.staged-${++stagedIndex}.tmp`));
        const template = join(tempDir, `${stem}.png`);
        const existingPaths = Array.from({length: 7}, (_, index) =>
            buildOutputPathWithSuffix(template, `-${String(index + 1).padStart(3, '0')}`),
        );
        await Promise.all(existingPaths.map((path) => writeFile(path, 'existing image')));
        const paths = await exportPdfPagesAsImages('/tmp/input.pdf', template);

        expect(new Set(paths).size).toBe(7);
        expect(mocks.rasterJobOpens).toHaveLength(2);
        expect(mocks.runCommand).not.toHaveBeenCalledWith('/mock/pdftoppm', expect.any(Array), expect.anything());
        for (const [index, path] of paths.entries()) {
            expect(basename(path)).toMatch(new RegExp(`-${String(index + 1).padStart(3, '0')}-1\\.png$`, 'u'));
            expect(Buffer.byteLength(basename(path), 'utf8')).toBeLessThanOrEqual(255);
            expectSinglePixelPng(await readFile(path), [index + 1, 0, 0]);
        }
        for (const path of existingPaths) {
            expect(await readFile(path, 'utf8')).toBe('existing image');
        }
    });

    it('reserves duplicate planned targets and preserves page digits beyond 999', () => {
        const path = join(tempDir, `${'文'.repeat(100)}.png`);
        const paths = resolveSuffixedOutputPathConflicts([
            {
                path,
                suffix: '-999',
            },
            {
                path,
                suffix: '-999',
            },
            {
                path,
                suffix: '-1000',
            },
            {
                path,
                suffix: '-1000',
            },
        ]);
        expect(paths.map((target) => basename(target).match(/(-[\d-]+)\.png$/u)?.[1])).toEqual(['-999', '-999-1', '-1000', '-1000-1']);
        expect(new Set(paths).size).toBe(4);
        expect(paths.every((target) => Buffer.byteLength(basename(target), 'utf8') <= 255)).toBe(true);
        const tiffPaths = buildMultiPageTiffOutputSuffixes(2).map((suffix) =>
            buildOutputPathWithSuffix(join(tempDir, `${'a'.repeat(300)}.tif`), suffix),
        );
        expect(tiffPaths.map((target) => basename(target).slice(-13))).toEqual(['-part-001.tif', '-part-002.tif']);
        expect(tiffPaths.every((target) => Buffer.byteLength(basename(target), 'utf8') === 255)).toBe(true);
    });

    // T3: successful concurrent jobs retain every complete physical output.
    it('keeps both overlapping exports and their distinct pixels', async () => {
        const defaultOpenJob = mocks.openPdfRasterJob.getMockImplementation()!;
        let renderedJobs = 0;
        mocks.openPdfRasterJob.mockImplementation(async (options: TViMockPdfRasterHost.IOpenPdfRasterJobOptions) => {
            const job = await defaultOpenJob(options);
            const color = renderedJobs++ === 0 ? [255, 0, 0] : [0, 0, 255];
            const originalRenderPage = job.renderPage;
            return {
                ...job,
                renderPage: async (request: TViMockPdfRasterHost.IPdfRasterPageRequest) => {
                    const result = await originalRenderPage(request);
                    await realFs.writeFile(result.outputPath, Buffer.concat([Buffer.from('P6\n1 1\n255\n'), Buffer.from(color)]));
                    return result;
                },
            };
        });
        const readyA = Promise.withResolvers<undefined>();
        const readyB = Promise.withResolvers<undefined>();
        const releaseA = Promise.withResolvers<undefined>();
        const releaseB = Promise.withResolvers<undefined>();
        const template = join(tempDir, 'book.png');
        const a = exportPdfPagesAsImages('/tmp/input.pdf', template, {
            beforePublish: async () => {
                readyA.resolve(undefined);
                await releaseA.promise;
            },
        });
        await readyA.promise;
        const b = exportPdfPagesAsImages('/tmp/input.pdf', template, {
            beforePublish: async () => {
                readyB.resolve(undefined);
                await releaseB.promise;
            },
        });
        await readyB.promise;
        releaseA.resolve(undefined);
        const pathsA = await a;
        releaseB.resolve(undefined);
        const pathsB = await b;
        expect(pathsA.map((path) => basename(path))).toEqual(['book-001.png', 'book-002.png']);
        expect(pathsB.map((path) => basename(path))).toEqual(['book-001-1.png', 'book-002-1.png']);
        for (const path of pathsA) {
            expectSinglePixelPng(await readFile(path), [255, 0, 0]);
        }
        for (const path of pathsB) {
            expectSinglePixelPng(await readFile(path), [0, 0, 255]);
        }
        expect(listStagedNames(tempDir)).toEqual([]);
        expect((await readdir(tempDir)).sort()).toEqual([...pathsA, ...pathsB].map((path) => basename(path)).sort());
    });

    it.each(['book', '界'.repeat(80)])(
        'preserves a rival appearing during installation and rolls back only its own suffixed files: %s',
        async (stem) => {
            const template = join(tempDir, `${stem}.png`);
            const target = buildOutputPathWithSuffix(template, '-001');
            const stagedPath = join(tempDir, '.job.tmp');
            const ledger = createStagedFilePublicationLedger();
            await writeFile(stagedPath, 'job bytes');
            let rivalCreated = false;
            mocks.moveFileToMissingPath.mockImplementation(async (source: string, destination: string) => {
                if (!rivalCreated) {
                    rivalCreated = true;
                    await writeFile(destination, 'rival bytes');
                }
                return realAtomicReplace.moveFileToMissingPath(source, destination);
            });
            const result = await promoteStagedFiles(
                [
                    {
                        stagedPath,
                        targetPath: template,
                        suffix: '-001',
                        allowOverwrite: false,
                    },
                ],
                undefined,
                ledger,
            );
            const actual = buildOutputPathWithSuffix(template, '-001-1');
            expect(result).toEqual([actual]);
            expect(Buffer.byteLength(basename(actual))).toBeLessThanOrEqual(255);
            expect(await readFile(target, 'utf8')).toBe('rival bytes');
            expect(await readFile(actual, 'utf8')).toBe('job bytes');
            await rollbackStagedFilePublications(ledger);
            expect(await readFile(target, 'utf8')).toBe('rival bytes');
            expect(existsSync(actual)).toBe(false);
            expect(listStagedNames(tempDir)).toEqual([]);
        },
    );

    it('rejects equivalent final targets before publishing any staged image', async () => {
        const targetPath = join(tempDir, 'duplicate.png');
        const firstStagedPath = join(tempDir, 'first.staged');
        const secondStagedPath = join(tempDir, 'second.staged');
        await writeFile(targetPath, 'original');
        await writeFile(firstStagedPath, 'page one');
        await writeFile(secondStagedPath, 'page two');

        await expect(
            promoteStagedFiles([
                {
                    stagedPath: firstStagedPath,
                    suffix: '',
                    allowOverwrite: true,
                    targetPath,
                },
                {
                    stagedPath: secondStagedPath,
                    suffix: '',
                    allowOverwrite: true,
                    targetPath: `${tempDir}/./duplicate.png`,
                },
            ]),
        ).rejects.toThrow('Duplicate image export target');

        expect(mocks.atomicReplace).not.toHaveBeenCalled();
        expect(await readFile(targetPath, 'utf8')).toBe('original');
        expect(existsSync(firstStagedPath)).toBe(false);
        expect(existsSync(secondStagedPath)).toBe(false);
    });

    it('refuses to publish an incomplete set of planned page images', async () => {
        const defaultOpenJob = mocks.openPdfRasterJob.getMockImplementation()!;
        mocks.openPdfRasterJob.mockImplementation(async (options: TViMockPdfRasterHost.IOpenPdfRasterJobOptions) => {
            const job = await defaultOpenJob(options);
            const originalRenderPage = job.renderPage;
            return {
                ...job,
                renderPage: async (request: TViMockPdfRasterHost.IPdfRasterPageRequest) => {
                    if (request.page === 2) {
                        throw new Error('Page 2 raster render failed');
                    }
                    return originalRenderPage(request);
                },
            };
        });
        const target = join(tempDir, 'incomplete.png');
        await expect(exportPdfPagesAsImages('/tmp/input.pdf', target)).rejects.toThrow('Page 2 raster render failed');
        expect(mocks.atomicReplace).not.toHaveBeenCalled();
        expect(readdirSync(tempDir)).toEqual([]);
    });

    it.each([1, 2])('restores a pre-existing image after cancellation during promotion %i', async (cancelAfterPage) => {
        const targetPath = join(tempDir, 'existing.png');
        const secondTargetPath = join(tempDir, 'second.png');
        const firstStagedPath = join(tempDir, 'first.staged');
        const secondStagedPath = join(tempDir, 'second.staged');
        await writeFile(targetPath, 'original');
        await writeFile(firstStagedPath, 'page one');
        await writeFile(secondStagedPath, 'page two');
        const abortController = new AbortController();
        mocks.atomicReplace.mockImplementation(async (source: string, target: string) => {
            await realFs.rename(source, target);
            if (source === (cancelAfterPage === 1 ? firstStagedPath : secondStagedPath)) {
                abortController.abort();
            }
        });

        await expect(
            promoteStagedFiles(
                [
                    {
                        stagedPath: firstStagedPath,
                        suffix: '',
                        allowOverwrite: true,
                        targetPath,
                    },
                    {
                        stagedPath: secondStagedPath,
                        suffix: '',
                        allowOverwrite: true,
                        targetPath: secondTargetPath,
                    },
                ],
                abortController.signal,
            ),
        ).rejects.toThrow('The operation was aborted');
        expect(await readFile(targetPath, 'utf8')).toBe('original');
        expect(readdirSync(tempDir)).toEqual(['existing.png']);
    });

    it('keeps an unproven native termination on the promotion error when a backup is retained', async () => {
        mocks.makeSiblingTempPath.mockImplementation((targetPath: string) => `${targetPath}.tmp`);
        const targetPath = join(tempDir, 'unproven-promotion.png');
        const stagedPath = join(tempDir, 'unproven-promotion.staged');
        await writeFile(targetPath, 'original');
        await writeFile(stagedPath, 'replacement');
        // The replacement lands, then its writer is not proven dead, and restoring fails too.
        mocks.atomicReplace
            .mockImplementationOnce(async (sourcePath: string, target: string) => {
                await realFs.rename(sourcePath, target);
                throw markUnprovenNativeTermination(
                    new Error('replacement writer is still running'),
                    'replacement writer was not proven dead',
                );
            })
            .mockRejectedValueOnce(new Error('restore failed'));

        const failure = await promoteStagedFiles([
            {
                stagedPath,
                suffix: '',
                allowOverwrite: true,
                targetPath,
            },
        ]).catch((error: unknown) => error);

        expect(failure).toBeInstanceOf(AggregateError);
        expect(getUnprovenNativeTerminationDetail(failure)).toBe('replacement writer was not proven dead');
        expect(readRollbackOutcome(failure)).toBe(RESTORED_ON_NEXT_START);
        expect(await readFile(`${targetPath}.tmp`, 'utf8')).toBe('original');
    });

    it('renders a real PDF through the export service and decodes every long-name page output', async () => {
        const {PDFDocument, rgb} = realPdfLib;
        const {createCanvas, DOMMatrix, ImageData, Path2D} = await import('@napi-rs/canvas');
        vi.stubGlobal('DOMMatrix', DOMMatrix);
        vi.stubGlobal('ImageData', ImageData);
        vi.stubGlobal('Path2D', Path2D);
        const pdfjs = await import('pdfjs-dist/legacy/build/pdf.mjs');
        const realHostWasmPath = realHostWasmRunner.resolvePdfImageCombineHostWasmPath();
        mocks.nativeImageCombinePath = realHostWasmPath;
        mocks.stat.mockImplementation(realFs.stat);
        mocks.rename.mockImplementation(realFs.rename);
        mocks.makeSiblingTempPath.mockImplementation(realAtomicReplace.makeSiblingTempPath);
        mocks.atomicReplace.mockImplementation(realAtomicReplace.atomicReplace);
        mocks.hostConvertImage.mockImplementation(
            (options: Parameters<typeof realHostWasmRunner.runPdfImageCombineHostConvertImageInWorker>[0]) =>
                realHostWasmRunner.runPdfImageCombineHostConvertImageInWorker(options),
        );
        mocks.openPdfRasterJob.mockImplementation(async (options: TViMockPdfRasterHost.IOpenPdfRasterJobOptions) => {
            const stagedDir = await mkdtemp(join(options.scratchRoot ?? tempDir, 'real-colored-raster-'));
            const proof = Promise.withResolvers<boolean>();
            options.brokerRun?.onTerminationProof(proof.promise);
            const pdfBytes = await realFs.readFile(options.sourcePath);
            const loadingTask = pdfjs.getDocument({data: new Uint8Array(pdfBytes), useSystemFonts: true});
            const doc = await loadingTask.promise;
            let seq = 0;
            return {
                jobId: 'real-colored-job',
                revisionId: 'real-rev',
                numPages: doc.numPages,
                rendererPid: process.pid,
                rendererStartTime: 'real',
                engineIdentity: 'pdfjs-node',
                stagedDir,
                sourceWitness: {dev: '1', ino: '1', size: String(pdfBytes.byteLength), mtimeNs: '1'},
                renderPage: async (request: TViMockPdfRasterHost.IPdfRasterPageRequest) => {
                    const dims = resolvePdfRasterDimensions(
                        {
                            widthPoints: request.box.widthPoints,
                            heightPoints: request.box.heightPoints,
                            rotation: request.rotation,
                            userUnit: request.userUnit,
                        },
                        request.dpi,
                    );
                    const pdfPage = await doc.getPage(request.page);
                    const viewport = pdfPage.getViewport({scale: (request.dpi * request.userUnit) / 72, rotation: request.rotation});
                    const canvas = createCanvas(dims.widthPx, dims.heightPx);
                    const ctx = canvas.getContext('2d');
                    ctx.fillStyle = '#ffffff';
                    ctx.fillRect(0, 0, dims.widthPx, dims.heightPx);
                    await pdfPage.render({canvas: null, canvasContext: ctx as never, viewport}).promise;
                    const rgba = ctx.getImageData(0, 0, dims.widthPx, dims.heightPx).data;
                    const header = Buffer.from(`P6\n${dims.widthPx} ${dims.heightPx}\n255\n`, 'ascii');
                    const rgbBuf = Buffer.allocUnsafe(dims.widthPx * dims.heightPx * 3);
                    for (let src = 0, dst = 0; src < rgba.length; src += 4, dst += 3) {
                        rgbBuf[dst] = rgba[src]!;
                        rgbBuf[dst + 1] = rgba[src + 1]!;
                        rgbBuf[dst + 2] = rgba[src + 2]!;
                    }
                    const p6 = Buffer.concat([header, rgbBuf]);
                    const outPath = join(stagedDir, `page-${request.page}.ppm`);
                    await realFs.writeFile(outPath, p6);
                    seq += 1;
                    return {
                        seq,
                        page: request.page,
                        outputPath: outPath,
                        width: dims.widthPx,
                        height: dims.heightPx,
                        channels: 3 as const,
                        format: 'P6' as const,
                        bytes: p6.byteLength,
                        headerBytes: header.byteLength,
                        renderDurationMs: 1,
                        downloadDurationMs: 1,
                        verifyDurationMs: 1,
                        totalDurationMs: 3,
                        rendererWorkingSetKb: 1024,
                    };
                },
                getMetrics: () => ({
                    jobId: 'real-colored-job',
                    rendererPid: process.pid,
                    rendererStartTime: 'real',
                    engineIdentity: 'pdfjs-node',
                    rangeRequests: 1,
                    aggregateReadBytes: pdfBytes.byteLength,
                    uniqueReadBytes: pdfBytes.byteLength,
                    pagesRendered: seq,
                    peakScratchReservedBytes: 1024,
                    peakRendererWorkingSetKb: 1024,
                    openDurationMs: 1,
                    closeDurationMs: 1,
                    terminationProven: true,
                }),
                close: async () => {
                    await loadingTask.destroy().catch(() => undefined);
                    proof.resolve(true);
                    return {terminationProven: true, closeDurationMs: 1, scratchRemoved: false, stagedDir};
                },
                cleanupStagedOutputs: async () => {
                    await rm(stagedDir, {recursive: true, force: true}).catch(() => undefined);
                },
            };
        });
        mocks.runCommand.mockImplementation(
            async (
                command: string,
                args: string[],
                options?: {
                    env?: NodeJS.ProcessEnv;
                    signal?: AbortSignal;
                    onStdout?: (chunk: string) => void;
                },
            ) => {
                if (command === mocks.pdfPageOpsPath || command.endsWith('evb-pdf-page-ops.wasm')) {
                    const wasmPath = realPageOpsWasm.resolvePdfPageOpsWasmPath();
                    if (!wasmPath) {
                        throw new Error('Expected evb-pdf-page-ops.wasm for real-PDF image export test');
                    }
                    const result = await realPageOpsWorkerClient.runDesktopPageOpsWasm(wasmPath, args, {
                        ...(options?.signal === undefined ? {} : {signal: options.signal}),
                    });
                    options?.onStdout?.(result.stdout);
                    return result;
                }
                if (command === '/mock/qpdf') {
                    const result = await realQpdfWasm.runDesktopQpdfWasm(mocks.qpdfCommandByArgs.get(args)!, {
                        ...(options?.signal === undefined ? {} : {signal: options.signal}),
                    });
                    options?.onStdout?.(result.stdout);
                    return result;
                }
                throw new Error(`Unexpected native command in real-PDF test: ${command}`);
            },
        );
        const pdf = await PDFDocument.create();
        const colors = [
            [255, 0, 0],
            [0, 255, 0],
            [0, 0, 255],
        ] as const;
        for (const [index, color] of colors.entries()) {
            const page = pdf.addPage([72, 72]);
            page.drawRectangle({
                x: 0,
                y: 0,
                width: 72,
                height: 72,
                color: rgb(color[0] / 255, color[1] / 255, color[2] / 255),
            });
            page.drawText(String(index + 1), {
                x: 24,
                y: 24,
                size: 24,
                color: rgb(1, 1, 1),
            });
        }
        const sourcePath = join(tempDir, 'colored-pages.pdf');
        const sourceBytes = await pdf.save();
        await writeFile(sourcePath, sourceBytes);
        const template = join(tempDir, `${'a'.repeat(251)}.png`);
        const existingTarget = buildOutputPathWithSuffix(template, '-001');
        await writeFile(existingTarget, 'existing image');
        const paths = await exportPdfPagesAsImages(sourcePath, template);

        expect(new Set(paths).size).toBe(3);
        for (const [index, path] of paths.entries()) {
            const decoded = decodePng(await readFile(path));
            expect(decoded.width).toBeGreaterThan(1);
            expect(decoded.height).toBeGreaterThan(1);
            expect(Array.from(decoded.data.slice(0, 3))).toEqual(colors[index]);
            expect(Buffer.byteLength(basename(path), 'utf8')).toBeLessThanOrEqual(255);
        }
        expect(await readFile(sourcePath)).toEqual(Buffer.from(sourceBytes));
        expect(await readFile(existingTarget, 'utf8')).toBe('existing image');
        vi.unstubAllGlobals();
    });

    it('does not replace an unproven host-WASM PNG writer with JavaScript output', async () => {
        mocks.renderPageCount = 1;
        mocks.pdfPageCount = 1;
        mocks.nativeImageCombinePath = '/wasm/evb-pdf-image-combine-host.wasm';
        mocks.hostConvertImage.mockImplementationOnce(async (options: {outputPath: string}) => {
            // The encoder timed out and its worker was not proven dead, so it
            // may still be writing the PNG the JavaScript encoder would reuse.
            await writeFile(options.outputPath, 'late-native-png');
            throw markUnprovenNativeTermination(
                new Error('evb-pdf-image-combine-host(ppm-to-png) timed out'),
                'evb-pdf-image-combine-host(ppm-to-png) worker was not proven dead',
            );
        });

        const outputPath = join(tempDir, 'unproven.png');

        await expect(exportPdfPagesAsImages('/tmp/input.pdf', outputPath)).rejects.toThrow('timed out');
        expect(existsSync(outputPath)).toBe(false);
        const retained = mocks.managedScratchDirs.filter(({path}) => existsSync(path));
        expect(retained).not.toHaveLength(0);
        const files = (await Promise.all(retained.map(({path}) => readdir(path, {recursive: true})))).flat().map(String);
        expect(files.some((name) => name.endsWith('.ppm'))).toBe(true);
        for (const {path} of retained) {
            // The native seam is mocked and has no live writer. Reclaim only
            // after asserting that the real export owner retained its input.
            await rm(path, {
                recursive: true,
                force: true,
            });
        }
    });

    it.each([['doc.png', 'doc.tif']])('refuses TIFF destination %s and preserves the unchosen %s', async (picked, unchosen) => {
        const pickedPath = join(tempDir, picked);
        const unchosenPath = join(tempDir, unchosen);
        await writeFile(pickedPath, 'chosen original');
        await writeFile(unchosenPath, 'unchosen original');
        await expect(exportPdfAsMultiPageTiff('/tmp/input.pdf', pickedPath)).rejects.toThrow('Choose a file name ending in .tif, .tiff');
        expect(await readFile(pickedPath, 'utf8')).toBe('chosen original');
        expect(await readFile(unchosenPath, 'utf8')).toBe('unchosen original');
    });

    it.each(['NativeToolBuildMismatchError', 'AbortError'])(
        'propagates a proven-dead %s from the shared PNG converter and removes its partial output',
        async (name) => {
            const {convertRenderedPpmToImage} = await import('@electron/features/image-export/main/export');
            mocks.nativeImageCombinePath = '/wasm/evb-pdf-image-combine-host.wasm';
            const input = join(tempDir, 'native-owned.ppm');
            const output = join(tempDir, 'native-owned.png');
            const original = Buffer.concat([Buffer.from('P6\n1 1\n255\n'), Buffer.from([17, 33, 55])]);
            await writeFile(input, original);
            const failure = Object.assign(new Error(name), {name});
            mocks.hostConvertImage.mockImplementationOnce(async () => {
                await writeFile(output, 'native partial output');
                throw failure;
            });
            await expect(convertRenderedPpmToImage(input, 'png', new AbortController().signal, 'group-only')).rejects.toBe(failure);
            expect(await readFile(input)).toEqual(original);
            expect(existsSync(output)).toBe(false);
        },
    );

    it('keeps an existing image target when EXDEV atomic replacement fails', async () => {
        mocks.renderPageCount = 1;
        mocks.pdfPageCount = 1;
        mocks.rename.mockRejectedValue(Object.assign(new Error('Cross-device link'), {code: 'EXDEV'}));
        mocks.atomicReplace.mockRejectedValue(new Error('replace failed'));

        const outputPath = join(tempDir, 'existing.png');
        await writeFile(outputPath, 'old-target');

        await expect(exportPdfPagesAsImages('/tmp/input.pdf', outputPath)).rejects.toThrow('replace failed');

        expect(await readFile(outputPath, 'utf8')).toBe('old-target');
        expect(listStagedNames(tempDir)).toEqual([]);
    });

    it('removes promoted multi-page image targets when a later promotion fails', async () => {
        mocks.renderPageCount = 2;
        mocks.pdfPageCount = 2;

        const outputPath = join(tempDir, 'new-export.png');
        const firstTargetPath = join(tempDir, 'new-export-001.png');
        const secondTargetPath = join(tempDir, 'new-export-002.png');

        mocks.moveFileToMissingPath.mockImplementation(async (sourcePath: string, targetPath: string) => {
            if (targetPath === secondTargetPath) {
                throw new Error('second promotion failed');
            }

            await realFs.rename(sourcePath, targetPath);
        });

        await expect(exportPdfPagesAsImages('/tmp/input.pdf', outputPath)).rejects.toThrow('second promotion failed');

        expect(existsSync(firstTargetPath)).toBe(false);
        expect(existsSync(secondTargetPath)).toBe(false);
    });

    it('retains the only backup when rollback restoration fails', async () => {
        mocks.makeSiblingTempPath.mockImplementation((targetPath: string) => `${targetPath}.tmp`);
        const firstTargetPath = join(tempDir, 'first.png');
        const secondTargetPath = join(tempDir, 'second.png');
        const firstStagedPath = join(tempDir, 'first.staged');
        const secondStagedPath = join(tempDir, 'second.staged');
        await Promise.all([
            writeFile(firstTargetPath, 'old-first'),
            writeFile(secondTargetPath, 'old-second'),
            writeFile(firstStagedPath, 'new-first'),
            writeFile(secondStagedPath, 'new-second'),
        ]);
        mocks.atomicReplace.mockImplementation(async (sourcePath: string, targetPath: string) => {
            if (sourcePath === secondStagedPath) {
                throw new Error('second promotion failed');
            }
            if (sourcePath === `${firstTargetPath}.tmp`) {
                throw new Error('first restore failed');
            }
            await realFs.rename(sourcePath, targetPath);
        });

        const failure = await promoteStagedFiles([
            {
                stagedPath: firstStagedPath,
                suffix: '',
                allowOverwrite: true,
                targetPath: firstTargetPath,
            },
            {
                stagedPath: secondStagedPath,
                suffix: '',
                allowOverwrite: true,
                targetPath: secondTargetPath,
            },
        ]).catch((error: unknown) => error);

        expect(readRollbackOutcome(failure)).toBe(RESTORED_ON_NEXT_START);
        expect(await readFile(`${firstTargetPath}.tmp`, 'utf8')).toBe('old-first');
    });

    it('rolls back publications from multiple batches and restores displaced output', async () => {
        const firstTargetPath = join(tempDir, 'transaction-first.png');
        const secondTargetPath = join(tempDir, 'transaction-second.png');
        const firstStagedPath = join(tempDir, 'transaction-first.staged');
        const secondStagedPath = join(tempDir, 'transaction-second.staged');
        await Promise.all([
            writeFile(firstTargetPath, 'old-first'),
            writeFile(firstStagedPath, 'new-first'),
            writeFile(secondStagedPath, 'new-second'),
        ]);
        const ledger = createStagedFilePublicationLedger();

        await promoteStagedFiles(
            [
                {
                    stagedPath: firstStagedPath,
                    suffix: '',
                    allowOverwrite: true,
                    targetPath: firstTargetPath,
                },
            ],
            undefined,
            ledger,
        );
        await promoteStagedFiles(
            [
                {
                    stagedPath: secondStagedPath,
                    suffix: '',
                    allowOverwrite: true,
                    targetPath: secondTargetPath,
                },
            ],
            undefined,
            ledger,
        );

        await rollbackStagedFilePublications(ledger);

        expect(await readFile(firstTargetPath, 'utf8')).toBe('old-first');
        expect(existsSync(secondTargetPath)).toBe(false);
        expect(ledger.promotedFiles).toHaveLength(0);
    });

    it('backs up a destination that appears after export staging', async () => {
        const firstTargetPath = join(tempDir, 'appeared-first.png');
        const secondTargetPath = join(tempDir, 'appeared-second.png');
        const firstStagedPath = join(tempDir, 'appeared-first.staged');
        const secondStagedPath = join(tempDir, 'appeared-second.staged');
        await Promise.all([
            writeFile(firstTargetPath, 'concurrent-first'),
            writeFile(firstStagedPath, 'new-first'),
            writeFile(secondStagedPath, 'new-second'),
        ]);
        mocks.atomicReplace.mockImplementation(async (sourcePath: string, targetPath: string) => {
            if (sourcePath === secondStagedPath) {
                throw new Error('second promotion failed');
            }
            await realFs.rename(sourcePath, targetPath);
        });

        await expect(
            promoteStagedFiles([
                {
                    stagedPath: firstStagedPath,
                    suffix: '',
                    allowOverwrite: true,
                    targetPath: firstTargetPath,
                },
                {
                    stagedPath: secondStagedPath,
                    suffix: '',
                    allowOverwrite: true,
                    targetPath: secondTargetPath,
                },
            ]),
        ).rejects.toThrow('second promotion failed');

        expect(await readFile(firstTargetPath, 'utf8')).toBe('concurrent-first');
    });

    it('keeps a file another program saves over a published image when a later promotion fails', async () => {
        const firstTargetPath = join(tempDir, 'external-first.png');
        const secondTargetPath = join(tempDir, 'external-second.png');
        const firstStagedPath = join(tempDir, 'external-first.staged');
        const secondStagedPath = join(tempDir, 'external-second.staged');
        await Promise.all([
            writeFile(firstTargetPath, 'old-first'),
            writeFile(firstStagedPath, 'new-first'),
            writeFile(secondStagedPath, 'new-second'),
        ]);
        mocks.atomicReplace.mockImplementation(async (sourcePath: string, targetPath: string) => {
            if (sourcePath === secondStagedPath) {
                throw new Error('second promotion failed');
            }
            await realFs.rename(sourcePath, targetPath);
            if (sourcePath === firstStagedPath) {
                // Another program saves its own file over the image the export has just published.
                await writeFile(join(tempDir, 'external.part'), 'external-first');
                await realFs.rename(join(tempDir, 'external.part'), targetPath);
            }
        });

        await expect(
            promoteStagedFiles([
                {
                    stagedPath: firstStagedPath,
                    suffix: '',
                    allowOverwrite: true,
                    targetPath: firstTargetPath,
                },
                {
                    stagedPath: secondStagedPath,
                    suffix: '',
                    allowOverwrite: true,
                    targetPath: secondTargetPath,
                },
            ]),
        ).rejects.toThrow();

        expect(await readFile(firstTargetPath, 'utf8')).toBe('external-first');
        expect(await readFile(join(tempDir, 'external-first (original).png'), 'utf8')).toBe('old-first');
    });

    it('keeps an existing image target when source validation fails before promotion', async () => {
        mocks.renderPageCount = 1;
        mocks.pdfPageCount = 1;
        const outputPath = join(tempDir, 'source-changed.png');
        await writeFile(outputPath, 'original-output');

        await expect(
            exportPdfPagesAsImages('/tmp/input.pdf', outputPath, {
                beforePublish: async () => {
                    throw new Error('source changed during export');
                },
            }),
        ).rejects.toThrow('source changed during export');

        expect(await readFile(outputPath, 'utf8')).toBe('original-output');
        expect(readdirSync(tempDir)).toEqual(['source-changed.png']);
    });

    it('keeps the rendered TIFF pages of a window whose native writer may still read them', async () => {
        mocks.renderPageCount = 2;
        mocks.pdfPageCount = 2;
        mocks.syntheticNativeTiffCombine = true;
        mocks.nativeTiffCombineStopMidWrite = async () => {
            throw markUnprovenNativeTermination(new Error('native TIFF writer timed out'), 'native TIFF writer was not proven dead');
        };
        const appTempRoot = join(tempDir, 'app-temp');
        const outputPath = join(tempDir, 'unproven-writer.tiff');

        await expect(
            exportPdfAsMultiPageTiff('/tmp/input.pdf', outputPath, {
                scratch: {using: (prefix, run) => realManagedScratch.usingManagedScratchScope(prefix, appTempRoot, run)},
            }),
        ).rejects.toThrow('native TIFF writer timed out');

        const [pagePaths = []] = mocks.nativeTiffCombinePageGroups;
        expect(pagePaths).toHaveLength(2);
        expect(pagePaths.every((pagePath) => existsSync(pagePath))).toBe(true);
        expect(existsSync(outputPath)).toBe(false);
    });

    it('removes the staged image of an export stopped before publishing, on the next start', async () => {
        mocks.renderPageCount = 1;
        mocks.pdfPageCount = 1;
        mocks.makeSiblingTempPath.mockImplementation(realAtomicReplace.makeSiblingTempPath);
        const outputPath = join(tempDir, 'interrupted.png');
        await writeFile(join(tempDir, '.fedcba9876543210.tmp'), 'not recorded');
        await writeFile(join(tempDir, 'unrelated.tmp'), 'keep');
        // The hook never settles, so the export stops there as a killed process would.
        const publish = createStopPoint();
        void exportPdfPagesAsImages('/tmp/input.pdf', outputPath, {beforePublish: publish.stop});
        await publish.reached;
        expect(listStagedNames(tempDir)).toHaveLength(2);

        await restartAfterCrash(tempDir);

        expect(listStagedNames(tempDir)).toEqual(['.fedcba9876543210.tmp']);
        await expect(readFile(join(tempDir, 'unrelated.tmp'), 'utf8')).resolves.toBe('keep');
        expect(existsSync(outputPath)).toBe(false);
    });

    it('restores both originals when the export stops after replacing one of two targets', async () => {
        mocks.stat.mockImplementation(realFs.stat);
        mocks.rename.mockImplementation(realFs.rename);
        mocks.makeSiblingTempPath.mockImplementation(realAtomicReplace.makeSiblingTempPath);
        const appTempRoot = join(tempDir, 'app-temp');
        const firstTargetPath = join(tempDir, 'first.png');
        const secondTargetPath = join(tempDir, 'second.png');
        await Promise.all([
            writeFile(firstTargetPath, 'old-first'),
            writeFile(secondTargetPath, 'old-second'),
            writeFile(join(tempDir, 'first.staged'), 'new-first'),
            writeFile(join(tempDir, 'second.staged'), 'new-second'),
        ]);
        const scratchPath = await realManagedScratch.createManagedScratchTempDir('pdfExport-', appTempRoot);
        const secondReplacement = createStopPoint();
        mocks.atomicReplace.mockImplementation(async (sourcePath: string, targetPath: string) => {
            if (targetPath === secondTargetPath) {
                // The process stops while the second target is being replaced.
                return secondReplacement.stop();
            }
            return realAtomicReplace.atomicReplace(sourcePath, targetPath);
        });
        void promoteStagedFiles(
            [
                {
                    suffix: '',
                    allowOverwrite: true,
                    stagedPath: join(tempDir, 'first.staged'),
                    targetPath: firstTargetPath,
                },
                {
                    suffix: '',
                    allowOverwrite: true,
                    stagedPath: join(tempDir, 'second.staged'),
                    targetPath: secondTargetPath,
                },
            ],
            undefined,
            createStagedFilePublicationLedger(scratchPath),
        );
        await secondReplacement.reached;
        await expect(readFile(firstTargetPath, 'utf8')).resolves.toBe('new-first');

        await restartAfterCrash(appTempRoot);

        await expect(readFile(firstTargetPath, 'utf8')).resolves.toBe('old-first');
        await expect(readFile(secondTargetPath, 'utf8')).resolves.toBe('old-second');
        expect(listStagedNames(tempDir)).toEqual([]);
    });

    it('keeps the new files and removes the backups when the export stops after completing', async () => {
        mocks.stat.mockImplementation(realFs.stat);
        mocks.rename.mockImplementation(realFs.rename);
        mocks.atomicReplace.mockImplementation(realAtomicReplace.atomicReplace);
        mocks.makeSiblingTempPath.mockImplementation(realAtomicReplace.makeSiblingTempPath);
        const appTempRoot = join(tempDir, 'app-temp');
        const firstTargetPath = join(tempDir, 'first.png');
        const secondTargetPath = join(tempDir, 'second.png');
        await Promise.all([
            writeFile(firstTargetPath, 'old-first'),
            writeFile(secondTargetPath, 'old-second'),
            writeFile(join(tempDir, 'first.staged'), 'new-first'),
            writeFile(join(tempDir, 'second.staged'), 'new-second'),
        ]);
        const scratchPath = await realManagedScratch.createManagedScratchTempDir('pdfExport-', appTempRoot);
        const publication = createStagedFilePublicationLedger(scratchPath);
        await promoteStagedFiles(
            [
                {
                    suffix: '',
                    allowOverwrite: true,
                    stagedPath: join(tempDir, 'first.staged'),
                    targetPath: firstTargetPath,
                },
                {
                    suffix: '',
                    allowOverwrite: true,
                    stagedPath: join(tempDir, 'second.staged'),
                    targetPath: secondTargetPath,
                },
            ],
            undefined,
            publication,
        );
        // Removing the backups never finishes: the process stops right after completion.
        const backupRemoval = Promise.withResolvers<undefined>();
        mocks.holdRemoval = (path) => {
            backupRemoval.resolve(undefined);
            return publication.promotedFiles.some((file) => file.backupPath === path);
        };
        void commitStagedFilePublications(publication);
        await backupRemoval.promise;
        mocks.holdRemoval = null;

        await restartAfterCrash(appTempRoot);

        await expect(readFile(firstTargetPath, 'utf8')).resolves.toBe('new-first');
        await expect(readFile(secondTargetPath, 'utf8')).resolves.toBe('new-second');
        expect(listStagedNames(tempDir)).toEqual([]);
    });

    it('keeps an edited target and puts its original beside it when the export stops before publishing, on the next start', async () => {
        mocks.stat.mockImplementation(realFs.stat);
        mocks.rename.mockImplementation(realFs.rename);
        mocks.makeSiblingTempPath.mockImplementation(realAtomicReplace.makeSiblingTempPath);
        const appTempRoot = join(tempDir, 'app-temp');
        const targetPath = join(tempDir, 'first.png');
        await Promise.all([writeFile(targetPath, 'old-first'), writeFile(join(tempDir, 'first.staged'), 'new-first')]);
        const scratchPath = await realManagedScratch.createManagedScratchTempDir('pdfExport-', appTempRoot);
        const copied = createStopPoint();
        mocks.copyFileAtomic.mockImplementation(async (sourcePath: string, backupPath: string) => {
            await copyFile(sourcePath, backupPath);
            // The backup is complete, then the process stops before publishing.
            return copied.stop();
        });
        void promoteStagedFiles(
            [
                {
                    suffix: '',
                    allowOverwrite: true,
                    stagedPath: join(tempDir, 'first.staged'),
                    targetPath,
                },
            ],
            undefined,
            createStagedFilePublicationLedger(scratchPath),
        );
        await copied.reached;
        await writeFile(targetPath, 'edited-after-backup');

        await restartAfterCrash(appTempRoot);

        await expect(readFile(targetPath, 'utf8')).resolves.toBe('edited-after-backup');
        await expect(readFile(join(tempDir, 'first (original).png'), 'utf8')).resolves.toBe('old-first');
        expect(listStagedNames(tempDir)).toEqual([]);
    });

    // A read-only folder or record is refused by the filesystem, except on Windows or as root.
    const modeIgnored = process.platform === 'win32' || process.getuid?.() === 0;

    // The publication runs on the real filesystem, in a real managed scratch scope.
    const usePublicationOnDisk = (appTempRoot: string) => {
        mocks.stat.mockImplementation(realFs.stat);
        mocks.rename.mockImplementation(realFs.rename);
        mocks.atomicReplace.mockImplementation(realAtomicReplace.atomicReplace);
        mocks.makeSiblingTempPath.mockImplementation(realAtomicReplace.makeSiblingTempPath);
        return {
            using: <T>(prefix: TManagedScratch.TManagedScratchPrefix, run: (scratchPath: string) => Promise<T>) =>
                realManagedScratch.usingManagedScratchScope(prefix, appTempRoot, run),
        };
    };
    const writeOriginals = async (targets: string[]) => {
        await Promise.all(targets.map((target, index) => writeFile(target, `old-${index + 1}`)));
    };
    const readTargets = (targets: string[]) => Promise.all(targets.map((target) => readFile(target, 'utf8')));

    // Two existing targets; the process stops while the second one is being replaced.
    const crashAfterFirstReplacement = async (appTempRoot: string, firstName = 'first.png') => {
        usePublicationOnDisk(appTempRoot);
        const first = join(tempDir, firstName);
        const second = join(tempDir, 'second.png');
        await Promise.all([
            writeFile(first, 'old-first'),
            writeFile(second, 'old-second'),
            writeFile(join(tempDir, 'first.staged'), 'new-first'),
            writeFile(join(tempDir, 'second.staged'), 'new-second'),
        ]);
        const scratchPath = await realManagedScratch.createManagedScratchTempDir('pdfExport-', appTempRoot);
        const secondReplacement = createStopPoint();
        mocks.atomicReplace.mockImplementation(async (sourcePath: string, targetPath: string) => {
            if (sourcePath === join(tempDir, 'second.staged')) {
                return secondReplacement.stop();
            }
            return realAtomicReplace.atomicReplace(sourcePath, targetPath);
        });
        void promoteStagedFiles(
            [
                {
                    suffix: '',
                    allowOverwrite: true,
                    stagedPath: join(tempDir, 'first.staged'),
                    targetPath: first,
                },
                {
                    suffix: '',
                    allowOverwrite: true,
                    stagedPath: join(tempDir, 'second.staged'),
                    targetPath: second,
                },
            ],
            undefined,
            createStagedFilePublicationLedger(scratchPath),
        );
        await secondReplacement.reached;
        await expect(readFile(first, 'utf8')).resolves.toBe('new-first');
        return {
            first,
            second,
            recordPath: join(scratchPath, '.evb-scratch-record'),
        };
    };

    it.skipIf(modeIgnored)('restores the originals a PNG export replaced when recording its completion fails', async () => {
        const appTempRoot = join(tempDir, 'app-temp');
        const scratch = usePublicationOnDisk(appTempRoot);
        const targets = [join(tempDir, 'page-001.png'), join(tempDir, 'page-002.png')];
        mocks.beforeAppend = refuseCompletionAppend;

        await expect(
            exportPdfPagesAsImages('/tmp/input.pdf', join(tempDir, 'page.png'), {
                scratch,
                beforePublish: () => writeOriginals(targets),
            }),
        ).rejects.toThrow('EACCES');

        await expect(readTargets(targets)).resolves.toEqual(['old-1', 'old-2']);
        expect(listStagedNames(tempDir)).toEqual([]);
        await expect(readdir(appTempRoot)).resolves.toEqual([]);
    });

    it('restores the original of a replaced target that is gone on the next start', async () => {
        mocks.stat.mockImplementation(realFs.stat);
        mocks.rename.mockImplementation(realFs.rename);
        mocks.makeSiblingTempPath.mockImplementation(realAtomicReplace.makeSiblingTempPath);
        const appTempRoot = join(tempDir, 'app-temp');
        const firstTargetPath = join(tempDir, 'first.png');
        const secondTargetPath = join(tempDir, 'second.png');
        await Promise.all([
            writeFile(firstTargetPath, 'old-first'),
            writeFile(join(tempDir, 'first.staged'), 'new-first'),
            writeFile(join(tempDir, 'second.staged'), 'new-second'),
        ]);
        const scratchPath = await realManagedScratch.createManagedScratchTempDir('pdfExport-', appTempRoot);
        const secondReplacement = createStopPoint();
        mocks.atomicReplace.mockImplementation(async (sourcePath: string, targetPath: string) => {
            if (targetPath === secondTargetPath) {
                // The process stops while the second target is being replaced.
                return secondReplacement.stop();
            }
            return realAtomicReplace.atomicReplace(sourcePath, targetPath);
        });
        void promoteStagedFiles(
            [
                {
                    suffix: '',
                    allowOverwrite: true,
                    stagedPath: join(tempDir, 'first.staged'),
                    targetPath: firstTargetPath,
                },
                {
                    suffix: '',
                    allowOverwrite: true,
                    stagedPath: join(tempDir, 'second.staged'),
                    targetPath: secondTargetPath,
                },
            ],
            undefined,
            createStagedFilePublicationLedger(scratchPath),
        );
        await secondReplacement.reached;
        // The replaced target is removed before the next start.
        await rm(firstTargetPath);

        await restartAfterCrash(appTempRoot);

        await expect(readFile(firstTargetPath, 'utf8')).resolves.toBe('old-first');
        expect(existsSync(secondTargetPath)).toBe(false);
        expect(listStagedNames(tempDir)).toEqual([]);
    });

    it('keeps a replaced target, its backup and the record when the backup line is corrupt, on the next start', async () => {
        const appTempRoot = join(tempDir, 'app-temp');
        const {first, second, recordPath} = await crashAfterFirstReplacement(appTempRoot);
        const lines = (await readFile(recordPath, 'utf8')).split('\n');
        const firstBackupLine = lines.findIndex((line) => line.includes('"kind":"backup"') && JSON.parse(line).target === first);
        expect(firstBackupLine).toBeGreaterThanOrEqual(0);
        lines[firstBackupLine] = '{"kind":"backup","path":';
        await writeFile(recordPath, lines.join('\n'));

        await restartAfterCrash(appTempRoot);

        await expect(readFile(first, 'utf8')).resolves.toBe('new-first');
        await expect(readFile(second, 'utf8')).resolves.toBe('old-second');
        const hidden = await Promise.all(listStagedNames(tempDir).map((name) => readFile(join(tempDir, name), 'utf8')));
        expect(hidden).toContain('old-first');
        expect(existsSync(recordPath)).toBe(true);
    });

    it.skipIf(modeIgnored)('keeps the record of an export whose rollback failed, so the next start restores its originals', async () => {
        const appTempRoot = join(tempDir, 'app-temp');
        const scratch = usePublicationOnDisk(appTempRoot);
        const targets = [join(tempDir, 'page-001.png'), join(tempDir, 'page-002.png')];
        // The folder turns read-only after the first publication: the second
        // publication and removal of the first published file both fail.
        mocks.moveFileToMissingPath
            .mockImplementationOnce(async (sourcePath: string, targetPath: string) => {
                await realAtomicReplace.moveFileToMissingPath(sourcePath, targetPath);
                await chmod(tempDir, 0o555);
            })
            .mockImplementation(realAtomicReplace.moveFileToMissingPath);
        try {
            const failure = await exportPdfPagesAsImages('/tmp/input.pdf', join(tempDir, 'page.png'), {
                scratch,
                beforePublish: () => writeOriginals(targets),
            }).catch((error: unknown) => error);
            expect(readRollbackOutcome(failure)).toBe(RESTORED_ON_NEXT_START);
            expect((await readdir(appTempRoot)).filter((name) => name.startsWith('pdfExport-'))).toHaveLength(1);
        } finally {
            await chmod(tempDir, 0o755);
        }

        await restartAfterCrash(appTempRoot);

        await expect(readTargets(targets)).resolves.toEqual(['old-1', 'old-2']);
        expect(listStagedNames(tempDir)).toEqual([]);
        await expect(readdir(appTempRoot)).resolves.toEqual([]);
        expect((await readdir(tempDir)).sort()).toEqual(['app-temp', 'page-001.png', 'page-002.png']);
    });

    it('keeps a target replaced after the crash and puts its original beside it under a free name, on the next start', async () => {
        const appTempRoot = join(tempDir, 'app-temp');
        const {first, second} = await crashAfterFirstReplacement(appTempRoot);
        await writeFile(join(tempDir, 'first (original).png'), 'own file');
        await writeFile(join(tempDir, 'saved'), 'saved-after-crash');
        await realFs.rename(join(tempDir, 'saved'), first);

        await restartAfterCrash(appTempRoot);

        await expect(readFile(first, 'utf8')).resolves.toBe('saved-after-crash');
        await expect(readFile(join(tempDir, 'first (original).png'), 'utf8')).resolves.toBe('own file');
        await expect(readFile(join(tempDir, 'first (original 2).png'), 'utf8')).resolves.toBe('old-first');
        await expect(readFile(second, 'utf8')).resolves.toBe('old-second');
        expect(listStagedNames(tempDir)).toEqual([]);
    });

    it('keeps the original of a changed target with a name at the filename limit beside it, on the next start', async () => {
        const appTempRoot = join(tempDir, 'app-temp');
        // 122 Cyrillic letters: 248 bytes with ".png", so " (original)" must shorten the stem.
        const {first, second} = await crashAfterFirstReplacement(appTempRoot, `${'б'.repeat(122)}.png`);
        await writeFile(join(tempDir, 'saved'), 'saved-after-crash');
        await realFs.rename(join(tempDir, 'saved'), first);

        await restartAfterCrash(appTempRoot);

        await expect(readFile(first, 'utf8')).resolves.toBe('saved-after-crash');
        await expect(readFile(buildOutputPathWithSuffix(first, ' (original)'), 'utf8')).resolves.toBe('old-first');
        await expect(readFile(second, 'utf8')).resolves.toBe('old-second');
        expect(listStagedNames(tempDir)).toEqual([]);
        await expect(readdir(appTempRoot)).resolves.toEqual([]);
    });

    it.runIf(process.platform !== 'win32')('exports the requested newline source through evb-qpdf.wasm and cleans its scope', async () => {
        const source = join(tempDir, 'source\nname.pdf');
        const sibling = join(tempDir, 'source name.pdf');
        const requested = await realPdfLib.PDFDocument.create();
        requested.addPage().drawText('EXACT_EXPORT_SENTINEL');
        const wrong = await realPdfLib.PDFDocument.create();
        wrong.addPage().drawText('WRONG_EXPORT_SIBLING');
        wrong.addPage();
        await writeFile(source, await requested.save());
        await writeFile(sibling, await wrong.save());
        mocks.pdfPageCount = 2;
        mocks.renderPageCount = 1;
        const defaultRun = mocks.runCommand.getMockImplementation()!;
        let subsetVerified = false;
        mocks.runCommand.mockImplementation(async (command: string, args: string[], options?: unknown) => {
            if (command === '/mock/qpdf' && args.includes('--pages')) {
                const result = await realQpdfWasm.runDesktopQpdfWasm(mocks.qpdfCommandByArgs.get(args)!);
                const subset = args.at(-1)!;
                expect((await realPdfLib.PDFDocument.load(await readFile(subset))).getPageCount()).toBe(1);
                const pages = await realQpdfWasm.runDesktopQpdfWasm({command: 'inspect', inspect: {kind: 'pages', inputPath: subset}});
                const content = /content:\s+(\d+) (\d+) R/u.exec(pages.stdout)!;
                const stream = await realQpdfWasm.runDesktopQpdfWasm({
                    command: 'inspect',
                    inspect: {kind: 'object', inputPath: subset, objectNumber: content[1]!, generation: content[2]!, stream: 'filtered'},
                });
                expect(stream.stdout.toUpperCase()).toContain(Buffer.from('EXACT_EXPORT_SENTINEL').toString('hex').toUpperCase());
                subsetVerified = true;
                return result;
            }
            return defaultRun(command, args, options);
        });
        const output = join(tempDir, 'published.png');
        await expect(exportPdfPagesAsImages(source, output, {pageNumbers: [1]})).resolves.toEqual([output]);
        expect(subsetVerified).toBe(true);
        expect((await readFile(output)).length).toBeGreaterThan(0);
        for (const scope of mocks.managedScratchDirs) {
            expect(existsSync(scope.path)).toBe(false);
        }
    });

    it('preserves ascending order of unresolved entries across partial rollback retries', async () => {
        const template = join(tempDir, 'partial-rollback.png');
        const ledger = createStagedFilePublicationLedger();
        const targets = [
            join(tempDir, 'partial-0.png'),
            join(tempDir, 'partial-1.png'),
            join(tempDir, 'partial-2.png'),
            join(tempDir, 'partial-3.png'),
        ];
        let stagedIndex = 0;
        mocks.makeSiblingTempPath.mockImplementation((targetPath) => `${targetPath}.tmp-${++stagedIndex}`);

        for (const [index, targetPath] of targets.entries()) {
            const stagedPath = join(tempDir, `staged-${index}.tmp`);
            await writeFile(targetPath, `original-${index}`);
            await writeFile(stagedPath, `replacement-${index}`);
            await promoteStagedFiles(
                [
                    {
                        stagedPath,
                        targetPath,
                        suffix: '',
                        allowOverwrite: true,
                    },
                ],
                undefined,
                ledger,
            );
        }

        let failRestores = true;
        mocks.atomicReplace.mockImplementation(async (sourcePath: string, targetPath: string) => {
            if (failRestores && (targetPath === targets[0] || targetPath === targets[2])) {
                throw new Error(`restore failed for ${basename(targetPath)}`);
            }
            await realFs.rename(sourcePath, targetPath);
        });

        await expect(rollbackStagedFilePublications(ledger)).rejects.toMatchObject({name: 'ImageExportRollbackError'});
        expect(ledger.promotedFiles.map((entry) => entry.targetPath)).toEqual([targets[0], targets[2]]);
        expect(await readFile(targets[1]!, 'utf8')).toBe('original-1');
        expect(await readFile(targets[3]!, 'utf8')).toBe('original-3');
        expect(await readFile(targets[0]!, 'utf8')).toBe('replacement-0');
        expect(await readFile(targets[2]!, 'utf8')).toBe('replacement-2');

        failRestores = false;
        await rollbackStagedFilePublications(ledger);
        expect(ledger.promotedFiles).toEqual([]);
        for (const [index, targetPath] of targets.entries()) {
            expect(await readFile(targetPath, 'utf8')).toBe(`original-${index}`);
        }
        // Released targets can be promoted again on the same ledger without false duplicate conflicts.
        const retryStaged = join(tempDir, 'retry-0.tmp');
        await writeFile(retryStaged, 'fresh-0');
        await expect(
            promoteStagedFiles(
                [
                    {
                        stagedPath: retryStaged,
                        targetPath: targets[0]!,
                        suffix: '',
                        allowOverwrite: true,
                    },
                ],
                undefined,
                ledger,
            ),
        ).resolves.toEqual([targets[0]]);
        await rollbackStagedFilePublications(ledger);
        expect(await readFile(targets[0]!, 'utf8')).toBe('original-0');
        expect(existsSync(template)).toBe(false);
    });

    it('clears failed-batch and stale EEXIST reservations without dropping another batch reservation on symlink races', async () => {
        const template = join(tempDir, 'shared-ledger.png');
        const ledger = createStagedFilePublicationLedger();

        const targetA = join(tempDir, 'a.png');
        const stagedA = join(tempDir, 'a.staged');
        await writeFile(stagedA, 'page-a');
        await expect(
            promoteStagedFiles(
                [
                    {
                        stagedPath: stagedA,
                        targetPath: targetA,
                        suffix: '',
                        allowOverwrite: true,
                    },
                ],
                undefined,
                ledger,
            ),
        ).resolves.toEqual([targetA]);

        // Competing writer creates b.png as a symlink to a.png after b.png is reserved.
        const targetB = join(tempDir, 'b.png');
        const stagedB = join(tempDir, 'b.staged');
        await writeFile(stagedB, 'page-b');
        let symlinkCreated = false;
        mocks.moveFileToMissingPath.mockImplementation(async (source: string, destination: string) => {
            if (!symlinkCreated && destination === targetB) {
                symlinkCreated = true;
                await symlink(targetA, destination);
            }
            return realAtomicReplace.moveFileToMissingPath(source, destination);
        });
        const publishedB = await promoteStagedFiles(
            [
                {
                    stagedPath: stagedB,
                    targetPath: targetB,
                    suffix: '',
                    allowOverwrite: false,
                },
            ],
            undefined,
            ledger,
        );
        expect(publishedB).toEqual([buildOutputPathWithSuffix(targetB, '-1')]);

        // a.png must still be protected against duplicate overwrite in a later batch.
        const dupStagedA = join(tempDir, 'dup-a.staged');
        await writeFile(dupStagedA, 'overwrite-a');
        await expect(
            promoteStagedFiles(
                [
                    {
                        stagedPath: dupStagedA,
                        targetPath: targetA,
                        suffix: '',
                        allowOverwrite: true,
                    },
                ],
                undefined,
                ledger,
            ),
        ).rejects.toThrow('Duplicate image export target');
        expect(await readFile(targetA, 'utf8')).toBe('page-a');

        // A failing batch must not leak its tentative reservations into the shared ledger.
        const batch2StagedA = join(tempDir, 'batch2-a.staged');
        const batch2StagedB = join(tempDir, 'batch2-b.staged');
        await writeFile(batch2StagedA, 'page-2');
        await writeFile(batch2StagedB, 'dup-page-b1');
        await expect(
            promoteStagedFiles(
                [
                    {
                        stagedPath: batch2StagedA,
                        targetPath: template,
                        suffix: '-page-002',
                        allowOverwrite: false,
                    },
                    {
                        stagedPath: batch2StagedB,
                        targetPath: publishedB[0]!,
                        suffix: '',
                        allowOverwrite: true,
                    },
                ],
                undefined,
                ledger,
            ),
        ).rejects.toThrow('Duplicate image export target');

        // Removing the symlink frees b.png, and page-002 was not leaked by the failed batch.
        await rm(targetB);
        const batch3StagedB = join(tempDir, 'batch3-b.staged');
        const batch3StagedPage2 = join(tempDir, 'batch3-page2.staged');
        await writeFile(batch3StagedB, 'page-b-reused');
        await writeFile(batch3StagedPage2, 'page-2-retry');
        const thirdPublished = await promoteStagedFiles(
            [
                {
                    stagedPath: batch3StagedB,
                    targetPath: targetB,
                    suffix: '',
                    allowOverwrite: false,
                },
                {
                    stagedPath: batch3StagedPage2,
                    targetPath: template,
                    suffix: '-page-002',
                    allowOverwrite: false,
                },
            ],
            undefined,
            ledger,
        );
        expect(thirdPublished).toEqual([targetB, buildOutputPathWithSuffix(template, '-page-002')]);

        await commitStagedFilePublications(ledger);
        expect(ledger.promotedFiles).toEqual([]);
        const afterCommitStaged = join(tempDir, 'after-commit.staged');
        await writeFile(afterCommitStaged, 'after-commit');
        await expect(
            promoteStagedFiles(
                [
                    {
                        stagedPath: afterCommitStaged,
                        targetPath: targetA,
                        suffix: '',
                        allowOverwrite: true,
                    },
                ],
                undefined,
                ledger,
            ),
        ).resolves.toEqual([targetA]);
        await commitStagedFilePublications(ledger);
    });

    it('drains active sibling PPM conversions and preserves scratch if a sibling fails with unproven termination', async () => {
        mocks.renderPageCount = 4;
        mocks.pdfPageCount = 4;
        mocks.nativeImageCombinePath = '/wasm/evb-pdf-image-combine-host.wasm';
        // Concurrency = 2 so pages 1 & 2 start concurrently while pages 3 & 4 remain queued.
        mocks.broker = new JobBroker({
            cpuTokens: 3,
            estimatedResidentBytes: 6 * 1024 ** 3,
            nativeProcesses: 2,
            ioWeight: 4,
        });

        const startedInputs: string[] = [];
        const page2Started = Promise.withResolvers<void>();
        let page2SettledBeforeReject = false;

        mocks.hostConvertImage.mockImplementation(async (options: {inputPath: string; signal?: AbortSignal}) => {
            const inputPath = options.inputPath;
            startedInputs.push(basename(inputPath));
            if (inputPath.endsWith('page-1.ppm')) {
                await page2Started.promise;
                throw Object.assign(new Error('page 1 build mismatch'), {name: 'NativeToolBuildMismatchError'});
            }
            // Page 2 stays active until aborted by page 1's failure, then ends with unproven termination.
            page2Started.resolve();
            await new Promise<void>((resolve) => {
                if (options.signal?.aborted) {
                    resolve();
                    return;
                }
                options.signal?.addEventListener('abort', () => resolve(), {once: true});
            });
            await Promise.resolve();
            page2SettledBeforeReject = true;
            throw markUnprovenNativeTermination(new Error('page 2 writer unverified'), 'page 2 child was not proven dead');
        });

        await expect(exportPdfPagesAsImages('/tmp/input.pdf', join(tempDir, 'drain-siblings.png'))).rejects.toThrow(
            'page 2 writer unverified',
        );

        // Page 2 must have fully settled before exportPdfPagesAsImages rejected, and queued pages 3 & 4 must never start.
        expect(page2SettledBeforeReject).toBe(true);
        expect(startedInputs.sort()).toEqual(['page-1.ppm', 'page-2.ppm']);
        // Unproven termination from sibling page 2 must preserve scratch directory.
        const retained = mocks.managedScratchDirs.filter(({path}) => existsSync(path));
        expect(retained.length).toBeGreaterThan(0);
        for (const {path} of retained) {
            await rm(path, {
                recursive: true,
                force: true,
            });
        }
    });

    it('uses Wasm-only verified conversion for PDF PNG without JS fallback on short write, failure, or missing Wasm (S6)', async () => {
        mocks.pdfPageCount = 1;
        mocks.renderPageCount = 1;
        mocks.stat.mockImplementation(realFs.stat);
        mocks.rename.mockImplementation(realFs.rename);
        mocks.atomicReplace.mockImplementation(realAtomicReplace.atomicReplace);

        // 1. Wasm short write (truncated PNG output) rejects without JS fallback and publishes nothing.
        let capturedP6Path = '';
        let p6ExistedDuringHostCall = false;
        mocks.hostConvertImage.mockImplementationOnce(
            async (options: {inputPath: string; outputPath: string; onTerminationProof?: (p: Promise<boolean>) => void}) => {
                capturedP6Path = options.inputPath;
                p6ExistedDuringHostCall = existsSync(options.inputPath);
                options.onTerminationProof?.(Promise.resolve(true));
                const truncated = Buffer.from([0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a, 0x00, 0x00, 0x00, 0x0d]);
                await writeFile(options.outputPath, truncated);
                return {
                    outputPath: options.outputPath,
                    width: 1,
                    height: 1,
                    channels: 3,
                    bytesWritten: 128,
                    logicalOutputBytes: 128,
                    allocatedOutputDiskBytes: 128,
                    wasmLinearMemoryHighWaterBytes: 0,
                    wasmLinearMemoryEndBytes: 0,
                    elapsedMs: 1,
                };
            },
        );
        const shortWriteTarget = join(tempDir, 'pdf-png-short-write.png');
        await expect(exportPdfPagesAsImages('/tmp/input.pdf', shortWriteTarget)).rejects.toThrow(/short write/u);
        expect(capturedP6Path).not.toBe('');
        expect(p6ExistedDuringHostCall).toBe(true);
        expect(existsSync(shortWriteTarget)).toBe(false);
        expect(mocks.broker!.getSnapshot()).toMatchObject({active: 0, queued: 0});

        // 2. Wasm conversion failure rejects directly without invoking JS fallback.
        mocks.hostConvertImage.mockRejectedValueOnce(new Error('Wasm PNG encode failed'));
        const failTarget = join(tempDir, 'pdf-png-wasm-fail.png');
        await expect(exportPdfPagesAsImages('/tmp/input.pdf', failTarget)).rejects.toThrow('Wasm PNG encode failed');
        expect(existsSync(failTarget)).toBe(false);

        // 3. Missing host Wasm rejects directly without falling back to JS PNG encoder.
        mocks.nativeImageCombinePath = null;
        const missingWasmTarget = join(tempDir, 'pdf-png-missing-wasm.png');
        await expect(exportPdfPagesAsImages('/tmp/input.pdf', missingWasmTarget)).rejects.toThrow(
            'Native PNG output service is unavailable for image export',
        );
        expect(existsSync(missingWasmTarget)).toBe(false);
    });
});
