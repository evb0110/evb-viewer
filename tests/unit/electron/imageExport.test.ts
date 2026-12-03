import type * as TViMockJobBroker from '@electron/resources/jobBroker';
import type * as TViMockPdfRasterHost from '@electron/pdf/pdfRasterHost';
import type * as TViMockPdfDerivedView from '@electron/pdf/pdfDerivedView';
import type * as TPdfLib from 'pdf-lib';
import type * as TAtomicReplace from '@electron/utils/atomicReplace';
import type * as TManagedScratch from '@electron/utils/managedScratchTemp';

import {execFile} from 'node:child_process';
import {promisify} from 'node:util';
import {basename, dirname, join} from 'path';
import {existsSync, readFileSync, readdirSync} from 'fs';
import {chmod, copyFile, mkdtemp, mkdir, readFile, readdir, rm, symlink, writeFile} from 'fs/promises';
import type * as FsPromises from 'fs/promises';
import type * as WorkerTask from '@electron/utils/workerTask';
import * as workerTask from '@electron/utils/workerTask';
import * as utifModule from 'utif';
import type {ITiffEncoderModule} from '@pdf-core/tiffEncoding';
import {getUnprovenNativeTerminationDetail, markUnprovenNativeTermination} from '@electron/utils/nativeTerminationProof';
import {decode as decodePng, encode as encodePng} from 'fast-png';
import {addPngPhysicalResolution} from '@pdf-core/addPngPhysicalResolution';
import {resolvePdfRasterDimensions} from '@pdf-core/popplerPageGeometry';
import {readImageDpi} from '@electron/image/imageDpi';
import {requireDocumentRef} from '@contracts/documentRef';
import {requirePageNumber} from '@contracts/pageNumbers';
import {readBrowserRasterImageMetadata, readBrowserTiffFrameDpi} from '@app/platform/browser-api/browserRasterImageMetadata';
import {loadBrowserPdfjsDocument} from '@app/platform/browser-api/loadBrowserPdfjsDocument';
import * as browserPicker from '@app/platform/browser-api/browserFilePickerAdapter';
import {browserDocumentStore} from '@app/platform/browserDocumentStore';

import {
    createStopPoint,
    listStagedNames,
    refuseCompletionAppend,
    restartAfterCrash,
} from '@tests/unit/electron/helpers/crashedExportRestart';
import {afterEach, beforeEach, describe, expect, it, vi} from 'vitest';

vi.mock('@app/platform/browser-api/loadBrowserPdfjsDocument', () => ({loadBrowserPdfjsDocument: vi.fn()}));

interface IManagedScratchDir {
    path: string;
    prefix: string;
}

interface IImageExportProgressForTest {
    phase: string;
    processed: number;
}

interface IRenderedRasterSize {
    width: number;
    height: number;
}

const mocks = vi.hoisted(() => ({
    runCommand: vi.fn(),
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
    tiffWorkerPath: null as string | null,
    tiffWorkerPageGroups: [] as string[][],
    tiffWorkerStarted: Promise.withResolvers<undefined>(),
    tiffWorkerBlock: false,
    nativeTiffCombineEnabled: false,
    nativeTiffCombinePageGroups: [] as string[][],
    nativeTiffCombineCancelGroups: [] as Array<string | undefined>,
    nativeTiffCombineBlock: false,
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
vi.mock('@electron/native-tools/qpdfWasmWorkerClient', () => ({
    resolveDesktopQpdfPath: () => '/mock/qpdf',
    runDesktopQpdfWasm: (args: string[], options?: unknown) => mocks.runCommand('/mock/qpdf', args, options),
}));
vi.mock('@electron/image/tryCreatePdfWithNativeImageCombiner', () => ({
    isNativePdfImageCombineDisabled: () => mocks.nativeImageCombinePath === null,
}));
vi.mock('@node-runtime/pdfImageCombineHostWasmRunner', async (importOriginal) => {
    const actualRunner = await importOriginal<typeof import('@node-runtime/pdfImageCombineHostWasmRunner')>();
    const actual = await vi.importActual<typeof FsPromises>('fs/promises');
    return {
        ...actualRunner,
        tryResolvePdfImageCombineHostWasmPath: () =>
            mocks.nativeImageCombinePath ?? (mocks.nativeTiffCombineEnabled ? '/wasm/evb-pdf-image-combine-host.wasm' : null),
        runPdfImageCombineHostConvertImageInWorker: (options: {
            wasmPath: string;
            format: 'png' | 'jpeg' | 'tiff-single';
            inputPath: string;
            outputPath: string;
            dpi?: number;
            signal?: AbortSignal;
            onTerminationProof?: (proof: Promise<boolean>) => void;
        }) => mocks.hostConvertImage(options),
        runPdfImageCombineHostTiffInWorker: async (options: {
            inputPaths: readonly string[];
            outputPath: string;
            stagedOutputPath?: string;
            signal?: AbortSignal;
            dpi?: number;
        }) => {
            if (!mocks.nativeTiffCombineEnabled) {
                throw new Error('host WASM TIFF combine disabled');
            }
            mocks.nativeTiffCombinePageGroups.push([...options.inputPaths]);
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
vi.mock('@electron/utils/workerTask', async () => {
    const actual = await vi.importActual<typeof WorkerTask>('@electron/utils/workerTask');
    return {
        ...actual,
        resolveUnpackedWorkerPath: (...args: Parameters<typeof actual.resolveUnpackedWorkerPath>) =>
            args[1] === 'image-export-tiff-worker.js' && mocks.tiffWorkerPath !== null
                ? mocks.tiffWorkerPath
                : actual.resolveUnpackedWorkerPath(...args),
        runResultWorkerTask: async (options: {signal?: AbortSignal; workerData: unknown}) => {
            const workerData = options.workerData as {
                task?: unknown;
                sourcePath?: unknown;
                pngPath?: unknown;
                dpi?: unknown;
                deleteSourcePages?: unknown;
                outputPath?: unknown;
                pagePaths?: unknown;
            };
            if (workerData.task === 'ppm-to-png') {
                if (
                    typeof workerData.sourcePath !== 'string' ||
                    typeof workerData.pngPath !== 'string' ||
                    typeof workerData.dpi !== 'number'
                ) {
                    throw new Error('Invalid mock PPM-to-PNG worker payload');
                }
                const {convertRenderedPpmToPngJs} = await import('@electron/features/image-export/main/convertPpmToPngJs');
                await convertRenderedPpmToPngJs(workerData.sourcePath, workerData.pngPath, workerData.dpi, options.signal);
                return undefined;
            }
            if (
                typeof workerData.outputPath !== 'string' ||
                !Array.isArray(workerData.pagePaths) ||
                !workerData.pagePaths.every((path): path is string => typeof path === 'string')
            ) {
                throw new Error('Invalid mock TIFF worker payload');
            }

            mocks.tiffWorkerPageGroups.push([...workerData.pagePaths]);
            mocks.tiffWorkerStarted.resolve(undefined);
            if (mocks.tiffWorkerBlock) {
                await new Promise<void>((resolve, reject) => {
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

            const actualFs = await vi.importActual<typeof FsPromises>('fs/promises');
            await actualFs.writeFile(workerData.outputPath, Buffer.from('mock-worker-tiff'));
            if (workerData.deleteSourcePages === true) {
                await Promise.all(workerData.pagePaths.map((path) => actualFs.rm(path, {force: true})));
            }
            return undefined;
        },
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
const {
    IMAGE_EXPORT_MAX_NETPBM_READ_BYTES,
    assertImageExportVolumeFreeSpace,
    estimateImageExportVolumeBudgets,
    resolveImageExportConcurrency,
    splitPlannedPagesForRenderWindow,
} = await import('@electron/features/image-export/main/imageExportResourceLimits');
const {assertExportRenderDimensionsWithinLimit, resolveExportRenderDpi} = await import('@pdf-core/imageExportResolution');
const {buildOutputPathWithSuffix} = await import('@electron/utils/boundedPathComponent');
const {resolveSuffixedOutputPathConflicts} = await import('@electron/features/image-export/main/imageExportPathPlanning');
const {combinePagesIntoMultiPageTiffLocal} = await import('@electron/features/image-export/main/combinePagesIntoMultiPageTiffLocal');
const {TiffCombineWorkerStartupError} = await import('@electron/features/image-export/main/tiffCombineWorkerStartupError');
const {JobBroker, resolveMainJobBrokerCapacity} = await import('@electron/resources/jobBroker');
const {buildMultiPageTiffOutputSuffixes} = await import('@pdf-core/imageExportFileName');

const UTIF = utifModule as typeof utifModule & ITiffEncoderModule;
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
const runFile = promisify(execFile);
const RESTORED_ON_NEXT_START =
    'Some files the export replaced could not be put back yet. EVB Viewer puts them back the next time it starts.';

// What an incomplete rollback tells a person about the files the export replaced.
function readRollbackOutcome(failure: unknown) {
    const errors = failure instanceof AggregateError ? failure.errors : [];
    return errors.find((error): error is Error => error instanceof Error && error.name === 'ImageExportRollbackError')?.message;
}

await Promise.allSettled([realQpdfWasm.runDesktopQpdfWasm(['--version'])]);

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

function pngChunkTypes(bytes: Uint8Array) {
    const view = new DataView(bytes.buffer, bytes.byteOffset, bytes.byteLength);
    const types: string[] = [];
    for (let offset = 8; offset + 8 <= bytes.byteLength;) {
        const length = view.getUint32(offset, false);
        types.push(String.fromCharCode(...bytes.subarray(offset + 4, offset + 8)));
        offset += 12 + length;
    }
    return types;
}

function expectSinglePixelPng(bytes: Uint8Array, rgb: [number, number, number]) {
    const decoded = decodePng(bytes);
    expect(decoded.width).toBe(1);
    expect(decoded.height).toBe(1);
    expect(decoded.channels).toBe(3);
    expect(Array.from(decoded.data.slice(0, 3))).toEqual(rgb);
}

function countTiffDirectories(bytes: Uint8Array) {
    const view = new DataView(bytes.buffer, bytes.byteOffset, bytes.byteLength);
    let offset = view.getUint32(4, false);
    let count = 0;

    while (offset !== 0) {
        expect(offset + 2).toBeLessThanOrEqual(bytes.byteLength);
        const entryCount = view.getUint16(offset, false);
        const nextPointerOffset = offset + 2 + entryCount * 12;
        expect(nextPointerOffset + 4).toBeLessThanOrEqual(bytes.byteLength);
        offset = view.getUint32(nextPointerOffset, false);
        count += 1;
        expect(count).toBeLessThan(256);
    }

    return count;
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
        mocks.tiffWorkerPath = null;
        mocks.tiffWorkerPageGroups.length = 0;
        mocks.tiffWorkerStarted = Promise.withResolvers<undefined>();
        mocks.tiffWorkerBlock = false;
        mocks.nativeTiffCombineEnabled = false;
        mocks.nativeTiffCombinePageGroups.length = 0;
        mocks.nativeTiffCombineCancelGroups.length = 0;
        mocks.nativeTiffCombineBlock = false;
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

    it('aborts image export while its page-count protocol wait is pending', async () => {
        const outputPath = join(tempDir, 'page-count-canceled.png');
        const controller = new AbortController();
        let pageCountSignal: AbortSignal | undefined;
        const pageCountStarted = Promise.withResolvers<undefined>();
        mocks.runCommand.mockImplementationOnce(
            (
                _command: string,
                _args: string[],
                options: {
                    cancelGroup?: string;
                    signal?: AbortSignal;
                },
            ) => {
                pageCountSignal = options.signal;
                pageCountStarted.resolve(undefined);
                return new Promise((_resolve, reject) => {
                    options.signal?.addEventListener('abort', () => reject(options.signal?.reason), {once: true});
                });
            },
        );

        const exportPromise = exportPdfPagesAsImages('/tmp/input.pdf', outputPath, {
            cancelGroup: 'image-export-page-count',
            signal: controller.signal,
        });

        await pageCountStarted.promise;
        expect(pageCountSignal).toBe(controller.signal);
        expect(mocks.runCommand).toHaveBeenCalledWith(
            '/mock/qpdf',
            ['--show-npages', '/tmp/input.pdf'],
            expect.objectContaining({
                cancelGroup: 'image-export-page-count',
                signal: controller.signal,
            }),
        );

        controller.abort(new DOMException('page count canceled', 'AbortError'));

        await expect(exportPromise).rejects.toThrow('page count canceled');
        expect(mocks.runCommand).toHaveBeenCalledTimes(1);
    });

    it('reports multi-page TIFF render and combine progress', async () => {
        const outputPath = join(tempDir, 'progress.tiff');
        const progress = vi.fn();

        await expect(exportPdfAsMultiPageTiff('/tmp/input.pdf', outputPath, {onProgress: progress})).resolves.toEqual([outputPath]);

        expect(progress).toHaveBeenCalledWith({
            phase: 'rendering',
            processed: 0,
            total: 2,
            percent: 0,
        });
        expect(progress).toHaveBeenCalledWith({
            phase: 'rendering',
            processed: 2,
            total: 2,
            percent: 90,
        });
        expect(progress).toHaveBeenCalledWith({
            phase: 'combining',
            processed: 1,
            total: 1,
            percent: 100,
        });
    });

    it('stops multi-page TIFF descriptor planning after rendering is canceled', async () => {
        mocks.renderPageCount = 4;
        mocks.pdfPageCount = 4;
        const controller = new AbortController();
        const outputPath = join(tempDir, 'descriptor-planning-canceled.tiff');

        await expect(
            exportPdfAsMultiPageTiff('/tmp/input.pdf', outputPath, {
                signal: controller.signal,
                onProgress: (progress) => {
                    if (progress.phase === 'rendering' && progress.processed === progress.total) {
                        controller.abort(new DOMException('descriptor planning canceled', 'AbortError'));
                    }
                },
            }),
        ).rejects.toMatchObject({
            name: 'AbortError',
            message: 'descriptor planning canceled',
        });

        expect(mocks.tiffDescriptorReadCount).toBe(0);
        expect(existsSync(outputPath)).toBe(false);
        expect(existsSync(`${outputPath}.tmp`)).toBe(false);
    });

    it('combines each TIFF render window before rendering the next window', async () => {
        mocks.renderPageCount = 50;
        mocks.pdfPageCount = 50;
        mocks.tiffWorkerPath = join(tempDir, 'mock-tiff-worker.js');
        await writeFile(mocks.tiffWorkerPath, 'mock worker');
        let siblingCount = 0;
        mocks.makeSiblingTempPath.mockImplementation((targetPath: string) => `${targetPath}.${++siblingCount}.tmp`);
        let firstWindowReleasedBeforeSecondRender = false;
        const defaultOpenJob = mocks.openPdfRasterJob.getMockImplementation()!;
        mocks.openPdfRasterJob.mockImplementation(async (options: TViMockPdfRasterHost.IOpenPdfRasterJobOptions) => {
            if (mocks.rasterJobOpens.length > 0) {
                const firstWindowPaths = mocks.tiffWorkerPageGroups[0] ?? [];
                firstWindowReleasedBeforeSecondRender =
                    firstWindowPaths.length > 0 && firstWindowPaths.every((pagePath) => !existsSync(pagePath));
            }
            return defaultOpenJob(options);
        });

        const outputPath = join(tempDir, 'windowed.tiff');
        await expect(exportPdfAsMultiPageTiff('/tmp/input.pdf', outputPath)).resolves.toEqual([
            join(tempDir, 'windowed-part-001.tiff'),
            join(tempDir, 'windowed-part-002.tiff'),
        ]);

        expect(mocks.tiffWorkerPageGroups).toHaveLength(2);
        expect(mocks.tiffWorkerPageGroups.map((group) => group.length)).toEqual([25, 25]);
        expect(firstWindowReleasedBeforeSecondRender).toBe(true);
        expect(mocks.tiffWorkerPageGroups.flat().every((pagePath) => !existsSync(pagePath))).toBe(true);
    });

    it('cancels a TIFF combine without publishing output or retaining scratch', async () => {
        mocks.renderPageCount = 2;
        mocks.pdfPageCount = 2;
        mocks.tiffWorkerPath = join(tempDir, 'mock-tiff-worker.js');
        await writeFile(mocks.tiffWorkerPath, 'mock worker');
        mocks.tiffWorkerBlock = true;
        const controller = new AbortController();
        const outputPath = join(tempDir, 'combine-canceled.tiff');
        const exportPromise = exportPdfAsMultiPageTiff('/tmp/input.pdf', outputPath, {signal: controller.signal});

        await mocks.tiffWorkerStarted.promise;
        controller.abort(new DOMException('combine canceled', 'AbortError'));

        await expect(exportPromise).rejects.toMatchObject({
            name: 'AbortError',
            message: 'combine canceled',
        });
        expect(existsSync(outputPath)).toBe(false);
        expect(existsSync(`${outputPath}.tmp`)).toBe(false);
        expect(mocks.tiffWorkerPageGroups).toHaveLength(1);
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
        mocks.tiffWorkerPath = join(tempDir, 'mock-tiff-worker.js');
        await writeFile(mocks.tiffWorkerPath, 'mock worker');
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

        expect(mocks.tiffWorkerPageGroups).toHaveLength(1);
        expect(readdirSync(tempDir)).toEqual(['mock-tiff-worker.js']);
    });

    it('renders every page at its source resolution instead of upscaling it', async () => {
        mocks.enableI1SourceDpiProbe = true;
        mocks.renderPageCount = 6;
        mocks.pdfPageCount = 6;

        const outputPath = join(tempDir, 'native-scale.png');

        await expect(exportPdfPagesAsImages('/tmp/input.pdf', outputPath)).resolves.toHaveLength(6);

        expect(mocks.renderedRasterSizes).toHaveLength(6);
        expect(mocks.renderedRasterSizes.every((size) => size.width === 2198 && size.height === 3350)).toBe(true);
    });

    it('probes the source resolution a bounded number of times regardless of render chunking', async () => {
        mocks.enableI1SourceDpiProbe = true;
        // Nine render chunks still reject probing once per chunk (budget: eight).
        mocks.renderPageCount = 45;
        mocks.pdfPageCount = 45;

        const outputPath = join(tempDir, 'sampled-probe.png');

        await expect(exportPdfPagesAsImages('/tmp/input.pdf', outputPath)).resolves.toHaveLength(45);

        const renderChunkCount = mocks.rasterJobOpens.length;
        expect(renderChunkCount).toBe(9);
        expect(mocks.runCommand).not.toHaveBeenCalledWith('/mock/pdftoppm', expect.any(Array), expect.anything());

        const probedPageCount = mocks.runCommand.mock.calls
            .filter(([, args]) => args[0] === 'inspect-scan-cleanup-pdf' && !args.includes('--close-session'))
            .reduce((total, call) => {
                const args = call[1];
                const pagesIdx = args.indexOf('--pages');
                const pagesList =
                    pagesIdx >= 0
                        ? String(args[pagesIdx + 1] ?? '')
                              .split(',')
                              .filter(Boolean)
                        : [];
                return total + pagesList.length;
            }, 0);
        expect(probedPageCount).toBeGreaterThan(0);
        expect(probedPageCount).toBeLessThanOrEqual(8);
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

    it('allows staged image output to exceed the former document-wide byte cap', async () => {
        mocks.renderPageCount = 60;
        mocks.pdfPageCount = 60;
        mocks.stat.mockImplementation(async () => ({
            isFile: () => true,
            size: 40 * 1024 * 1024,
        }));

        const outputPath = join(tempDir, 'large-document.png');

        await expect(exportPdfPagesAsImages('/tmp/input.pdf', outputPath)).resolves.toHaveLength(60);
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

    it('refuses a PDF image export above the output-path budget before rendering', async () => {
        mocks.pdfPageCount = 100_001;
        mocks.openPdfRasterJob.mockImplementation(async () => {
            throw new Error('PDF rendering must not start for an oversized output');
        });

        const outputPath = join(tempDir, 'oversized-output-path-budget.png');

        await expect(exportPdfPagesAsImages('/tmp/input.pdf', outputPath)).rejects.toMatchObject({name: 'ImageExportOutputBudgetError'});
        expect(mocks.openPdfRasterJob).not.toHaveBeenCalled();
        expect(mocks.runCommand).not.toHaveBeenCalledWith('/mock/pdftoppm', expect.any(Array), expect.anything());
        expect(readdirSync(tempDir)).toEqual([]);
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

    it('plans export DPI from the complete pdfinfo output when a huge first page precedes thousands of pages', async () => {
        // Regression for EXP-001: the bounded stdout capture keeps only the last
        // ~256 KiB of pdfinfo output, so a huge page 1 inside a 6,000-page
        // document used to be invisible to DPI planning and the export could
        // choose an unsafe DPI for it. The mock reproduces that tail-only
        // buffer while still streaming the full output through onStdout.
        const hugePageSize = {
            widthPts: 2000,
            heightPts: 2000,
        };
        mocks.pdfPageCount = 6_000;
        mocks.pageSizeOverrides[1] = hugePageSize;
        mocks.statfs.mockResolvedValue({
            bavail: 1_000_000_000,
            bsize: 4096,
        });

        // Observe the planned DPI at the renderer boundary, then settle the
        // export before cleanup. Rendering and publishing 6,000 real files
        // adds no coverage of the streamed-metadata planning regression.
        const renderStopped = new Error('DPI planning observed');
        const defaultOpenJob = mocks.openPdfRasterJob.getMockImplementation()!;
        mocks.openPdfRasterJob.mockImplementation(async (options: TViMockPdfRasterHost.IOpenPdfRasterJobOptions) => {
            const job = await defaultOpenJob(options);
            return {
                ...job,
                renderPage: async (request: TViMockPdfRasterHost.IPdfRasterPageRequest) => {
                    mocks.requestedRenderDpis.push(request.dpi);
                    throw renderStopped;
                },
            };
        });
        const defaultRunCommand = mocks.runCommand.getMockImplementation()!;
        mocks.runCommand.mockImplementation(
            async (
                command: string,
                args: string[],
                options?: {
                    onStdout?: (chunk: string) => void;
                    rejectOnStdoutTruncation?: boolean;
                },
            ) => {
                // The real runner rejects output past its retained 256 KiB unless
                // the caller says the streamed output is enough.
                let streamedBytes = 0;
                const result = await defaultRunCommand(command, args, {
                    ...options,
                    onStdout: (chunk: string) => {
                        streamedBytes += Buffer.byteLength(chunk);
                        options?.onStdout?.(chunk);
                    },
                });
                if (streamedBytes > 262_144 && options?.rejectOnStdoutTruncation !== false) {
                    throw new Error('stdout exceeded 262144 bytes');
                }
                return result;
            },
        );

        const outputPath = join(tempDir, 'huge-first-page.png');
        await expect(exportPdfPagesAsImages('/tmp/input.pdf', outputPath)).rejects.toBe(renderStopped);

        const ppmHeaderReserveBytes = 64 * 1024;
        const maxRenderDimension = Math.floor(Math.sqrt((IMAGE_EXPORT_MAX_NETPBM_READ_BYTES - ppmHeaderReserveBytes) / 3));
        const hugePageSafeDpi = Math.floor((maxRenderDimension * 72) / hugePageSize.widthPts);
        expect(hugePageSafeDpi).toBeLessThan(300);
        expect(mocks.requestedRenderDpis.length).toBeGreaterThan(0);
        expect(mocks.requestedRenderDpis.every((dpi) => dpi === hugePageSafeDpi)).toBe(true);
        expect(readdirSync(tempDir)).toEqual([]);
    }, 60_000);

    it('uses the default export DPI when the source-resolution probe fails', async () => {
        mocks.enableI1SourceDpiProbe = true;
        mocks.renderPageCount = 1;
        mocks.pdfPageCount = 1;
        const defaultRunCommand = mocks.runCommand.getMockImplementation();
        if (!defaultRunCommand) {
            throw new Error('Expected default command mock');
        }

        mocks.runCommand.mockImplementation(async (command: string, args: string[]) => {
            if (args[0] === 'inspect-scan-cleanup-pdf') {
                throw new Error('probe timed out');
            }
            return defaultRunCommand(command, args);
        });

        const outputPath = join(tempDir, 'fallback.png');

        await expect(exportPdfPagesAsImages('/tmp/input.pdf', outputPath)).resolves.toEqual([outputPath]);

        expect(mocks.renderedRasterSizes[0]).toEqual({
            width: 1832,
            height: 2792,
        });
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

    it('detects source export DPI purely through I1 page-ops Wasm with zero Poppler binary invocations', async () => {
        mocks.enableI1SourceDpiProbe = true;
        mocks.renderPageCount = 1;
        mocks.pdfPageCount = 1;

        const outputPath = join(tempDir, 'i1-wasm-only.png');
        await expect(exportPdfPagesAsImages('/tmp/input.pdf', outputPath)).resolves.toEqual([outputPath]);

        const i1Call = mocks.runCommand.mock.calls.find(([, args]) => args[0] === 'inspect-scan-cleanup-pdf');
        expect(i1Call).toBeDefined();
        expect(mocks.runCommand.mock.calls.some(([command]) => /pdfimages|pdftoppm/iu.test(command))).toBe(false);
        expect(mocks.openPdfRasterJob).toHaveBeenCalledTimes(1);
    });

    it('keeps the full TIFF directory chain intact well past the legacy UTIF header limit', async () => {
        const outputPath = join(tempDir, 'large-local-combine.tiff');
        const pagePaths: string[] = [];
        const pageCount = 120;

        for (let index = 0; index < pageCount; index += 1) {
            const pagePath = join(tempDir, `page-${String(index + 1).padStart(3, '0')}.tif`);
            const pageBytes = Buffer.from(UTIF.encodeImage(new Uint8Array([index, 0, 0, 255]), 1, 1));
            await writeFile(pagePath, pageBytes);
            pagePaths.push(pagePath);
        }

        await combinePagesIntoMultiPageTiffLocal(pagePaths, outputPath);

        const outputBytes = new Uint8Array(await readFile(outputPath));
        expect(countTiffDirectories(outputBytes)).toBe(pageCount);

        const ifds = UTIF.decode(outputBytes);
        expect(ifds).toHaveLength(pageCount);
        expect(ifds[0]?.t273?.[0] ?? 0).toBeGreaterThan(20_000);

        UTIF.decodeImage(outputBytes, ifds[pageCount - 1]!);
        const lastRgba = UTIF.toRGBA8(ifds[pageCount - 1]!);
        expect(Array.from(lastRgba.slice(0, 4))).toEqual([pageCount - 1, 0, 0, 255]);
    });

    it('removes local TIFF source pages after a successful native combine', async () => {
        mocks.nativeTiffCombineEnabled = true;
        const pagePaths = [join(tempDir, 'native-page-1.tif'), join(tempDir, 'native-page-2.tif'), join(tempDir, 'native-page-3.tif')];
        await Promise.all(pagePaths.map((pagePath) => writeFile(pagePath, 'source')));
        const outputPath = join(tempDir, 'native-combined.tiff');

        await combinePagesIntoMultiPageTiffLocal(pagePaths, outputPath, {deleteSourcePages: true});

        expect(existsSync(outputPath)).toBe(true);
        expect(pagePaths.every((pagePath) => !existsSync(pagePath))).toBe(true);
        expect(mocks.nativeTiffCombinePageGroups).toEqual([pagePaths]);
    });

    it('honors an already-aborted signal before the local TIFF fallback reads pages', async () => {
        const controller = new AbortController();
        controller.abort(new DOMException('cancelled', 'AbortError'));

        await expect(
            combinePagesIntoMultiPageTiffLocal([join(tempDir, 'missing-page.tif')], join(tempDir, 'cancelled.tiff'), controller.signal),
        ).rejects.toMatchObject({name: 'AbortError'});

        expect(mocks.atomicReplace).not.toHaveBeenCalled();
    });

    it('rejects a deferred local TIFF WriteStream error without replacing the target', async () => {
        const pagePath = join(tempDir, 'page.tif');
        const outputPath = join(tempDir, 'stream-error.tiff');
        await writeFile(pagePath, Buffer.from(UTIF.encodeImage(new Uint8Array([1, 2, 3, 255]), 1, 1)));
        await import('node:fs/promises').then(({mkdir}) => mkdir(`${outputPath}.tmp`));

        await expect(combinePagesIntoMultiPageTiffLocal([pagePath], outputPath, {tempPath: `${outputPath}.tmp`})).rejects.toBeInstanceOf(
            Error,
        );

        expect(mocks.atomicReplace).not.toHaveBeenCalled();
    });

    it('rejects large TIFF exports when worker startup fails and local fallback is unsafe', async () => {
        mocks.stat.mockImplementation(async (path: string) => ({
            isFile: () => true,
            size: path.includes('-1.tif') || path.includes('-2.tif') ? 32 * 1024 * 1024 : 1024,
        }));

        const outputPath = join(tempDir, 'large-export.tiff');

        await expect(exportPdfAsMultiPageTiff('/tmp/input.pdf', outputPath)).rejects.toThrow(
            'TIFF combine worker unavailable and local fallback is disabled for exports larger than 2 pages or 16MB',
        );
    });

    it('copies a page rendered on another device into its stage beside the target', async () => {
        mocks.renderPageCount = 1;
        mocks.pdfPageCount = 1;
        mocks.rename.mockRejectedValue(Object.assign(new Error('Cross-device link'), {code: 'EXDEV'}));

        const outputPath = join(tempDir, 'exported.png');

        await expect(exportPdfPagesAsImages('/tmp/input.pdf', outputPath)).resolves.toEqual([outputPath]);

        expectSinglePixelPng(new Uint8Array(await readFile(outputPath)), [1, 0, 0]);
        expect(listStagedNames(tempDir)).toEqual([]);
    });

    it('refuses an extensionless accepted image destination', async () => {
        await expect(exportPdfPagesAsImages('/tmp/input.pdf', join(tempDir, 'exported'))).rejects.toThrow('Choose a file name ending in');
    });

    it('exports JPEG page images when the target extension is JPG', async () => {
        const outputPath = join(tempDir, 'exported.jpg');
        const firstOutputPath = join(tempDir, 'exported-001.jpg');
        const secondOutputPath = join(tempDir, 'exported-002.jpg');

        await expect(exportPdfPagesAsImages('/tmp/input.pdf', outputPath)).resolves.toEqual([firstOutputPath, secondOutputPath]);

        expect(mocks.runCommand).not.toHaveBeenCalledWith('/mock/pdftoppm', expect.any(Array), expect.anything());
        expect(mocks.openPdfRasterJob).toHaveBeenCalledTimes(1);
        expect(mocks.hostConvertImage).toHaveBeenCalledWith(
            expect.objectContaining({
                format: 'jpeg',
                jpegQuality: 75,
                dpi: 300,
            }),
        );
        expect(await readFile(firstOutputPath, 'utf8')).toContain('page-1-jpg');
        expect(await readFile(secondOutputPath, 'utf8')).toContain('page-2-jpg');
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

    it.each([
        'a'.repeat(247),
        'a'.repeat(248),
        'a'.repeat(251),
        'a'.repeat(300),
        '文'.repeat(83),
        '😀'.repeat(63),
        `${'a'.repeat(245)}-001`,
    ])('preserves page and conflict suffixes across render chunks for %s', async (stem) => {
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
    it.each([1, 2, 3])('keeps both overlapping exports and their distinct pixels, run %i', async () => {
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

    it('overwrites the selected single image target at the component limit', async () => {
        mocks.pdfPageCount = 1;
        mocks.renderPageCount = 1;
        let stagedIndex = 0;
        mocks.makeSiblingTempPath.mockImplementation(() => join(tempDir, `.single-${++stagedIndex}.tmp`));
        const target = join(tempDir, `${'a'.repeat(251)}.png`);
        await writeFile(target, 'old image');

        await expect(exportPdfPagesAsImages('/tmp/input.pdf', target)).resolves.toEqual([target]);
        expectSinglePixelPng(await readFile(target), [1, 0, 0]);
        expect(readdirSync(tempDir)).toEqual([basename(target)]);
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

    it('uses a durable atomic copy for rollback backups', async () => {
        mocks.makeSiblingTempPath.mockImplementation((targetPath: string) => `${targetPath}.tmp`);
        const targetPath = join(tempDir, 'durable-backup.png');
        const stagedPath = join(tempDir, 'durable-backup.staged');
        const ledger = createStagedFilePublicationLedger();
        await writeFile(targetPath, 'original');
        await writeFile(stagedPath, 'replacement');

        await promoteStagedFiles(
            [
                {
                    stagedPath,
                    suffix: '',
                    allowOverwrite: true,
                    targetPath,
                },
            ],
            undefined,
            ledger,
        );

        expect(mocks.copyFileAtomic).toHaveBeenCalledWith(targetPath, `${targetPath}.tmp`, expect.objectContaining({durable: true}));
        await rollbackStagedFilePublications(ledger);
        expect(await readFile(targetPath, 'utf8')).toBe('original');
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

    it('keeps the first unproven termination among the errors an export wraps', () => {
        const rollbackFailure = new Error('restore failed');
        const firstWriter = markUnprovenNativeTermination(new Error('first writer'), 'first writer still alive');
        const secondWriter = markUnprovenNativeTermination(new Error('second writer'), 'second writer still alive');

        const combined = new AggregateError([rollbackFailure, firstWriter, secondWriter], 'export failed');

        expect(combined).toBeInstanceOf(AggregateError);
        expect(combined.message).toBe('export failed');
        expect(combined.errors).toEqual([rollbackFailure, firstWriter, secondWriter]);
        expect(getUnprovenNativeTerminationDetail(combined)).toBe('first writer still alive');
        expect(getUnprovenNativeTerminationDetail(new AggregateError([rollbackFailure], 'export failed'))).toBeUndefined();
    });

    it.each(
        [
            {
                name: 'Letter fallback',
                width: 612,
                height: 792,
                sourceDpi: null,
                dpi: 300,
                pixels: [2550, 3300],
            },
            {
                name: '600 DPI scan',
                width: 72,
                height: 108,
                sourceDpi: 600,
                dpi: 600,
                pixels: [600, 900],
            },
            {
                name: '96 DPI scan',
                width: 72,
                height: 108,
                sourceDpi: 96,
                dpi: 96,
                pixels: [96, 144],
            },
            {
                name: 'dimension guard',
                width: 10000,
                height: 72,
                sourceDpi: null,
                dpi: 58,
                pixels: [8056, 58],
            },
        ].flatMap((fixture) =>
            ['png', 'jpeg', 'tiff', 'multipage-tiff'].map((format) => ({
                ...fixture,
                format,
            })),
        ),
    )('exports matching browser and desktop pixel dimensions and density for $name $format', async (fixture) => {
        const {createCanvas, DOMMatrix, ImageData, Path2D, loadImage} = await import('@napi-rs/canvas');
        vi.stubGlobal('DOMMatrix', DOMMatrix);
        vi.stubGlobal('ImageData', ImageData);
        vi.stubGlobal('Path2D', Path2D);
        vi.stubGlobal('document', {
            createElement: (tag: string) => {
                if (tag !== 'canvas') {
                    throw new Error(`Unexpected element: ${tag}`);
                }
                return createCanvas(1, 1);
            },
        });
        const pdfjs = await import('pdfjs-dist/legacy/build/pdf.mjs');
        const {createBrowserImageExportCapability} = await import('@app/platform/browser-api/createBrowserImageExportCapability');
        const worker = vi.spyOn(workerTask, 'runResultWorkerTask');
        if (fixture.format === 'multipage-tiff') {
            const {build} = await import('esbuild');
            mocks.tiffWorkerPath = join(tempDir, 'image-export-tiff-worker.mjs');
            await build({
                entryPoints: ['electron/features/image-export/main/tiffCombineWorker.ts'],
                outfile: mocks.tiffWorkerPath,
                bundle: true,
                platform: 'node',
                format: 'esm',
                external: ['electron'],
                tsconfig: 'tsconfig.base.json',
            });
            const actual = await vi.importActual<typeof WorkerTask>('@electron/utils/workerTask');
            worker.mockImplementation(actual.runResultWorkerTask);
        }
        const realHostWasmPath = realHostWasmRunner.resolvePdfImageCombineHostWasmPath();
        mocks.nativeImageCombinePath = realHostWasmPath;
        mocks.stat.mockImplementation(realFs.stat);
        mocks.rename.mockImplementation(realFs.rename);
        mocks.atomicReplace.mockImplementation(realAtomicReplace.atomicReplace);
        const commands: Record<string, string> = {};
        mocks.hostConvertImage.mockImplementation(
            (options: Parameters<typeof realHostWasmRunner.runPdfImageCombineHostConvertImageInWorker>[0]) =>
                realHostWasmRunner.runPdfImageCombineHostConvertImageInWorker(options),
        );
        mocks.openPdfRasterJob.mockImplementation(async (options: TViMockPdfRasterHost.IOpenPdfRasterJobOptions) => {
            options.signal?.throwIfAborted();
            mocks.rasterJobOpens.push(options);
            const stagedDir = await mkdtemp(join(options.scratchRoot ?? tempDir, 'real-pdfjs-raster-'));
            const proof = Promise.withResolvers<boolean>();
            options.brokerRun?.onTerminationProof(proof.promise);
            const pdfBytes = await realFs.readFile(options.sourcePath);
            const loadingTask = pdfjs.getDocument({data: new Uint8Array(pdfBytes), useSystemFonts: true});
            const doc = await loadingTask.promise;
            let seq = 0;
            return {
                jobId: 'real-pdfjs-job',
                revisionId: 'real-rev',
                numPages: doc.numPages,
                rendererPid: process.pid,
                rendererStartTime: 'real',
                engineIdentity: 'pdfjs-node',
                stagedDir,
                sourceWitness: {dev: '1', ino: '1', size: String(pdfBytes.byteLength), mtimeNs: '1'},
                renderPage: async (request: TViMockPdfRasterHost.IPdfRasterPageRequest) => {
                    mocks.rasterPageRequests.push(request);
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
                    const scale = (request.dpi * request.userUnit) / 72;
                    const viewport = pdfPage.getViewport({scale, rotation: request.rotation});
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
                    jobId: 'real-pdfjs-job',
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
                    const result = await realQpdfWasm.runDesktopQpdfWasm(args, {
                        ...(options?.signal === undefined ? {} : {signal: options.signal}),
                    });
                    options?.onStdout?.(result.stdout);
                    return result;
                }
                const result = await runFile(commands[command]!, args, {
                    env: options?.env,
                    signal: options?.signal,
                });
                options?.onStdout?.(result.stdout);
                return {
                    ...result,
                    exitCode: 0,
                };
            },
        );
        const pdf = await realPdfLib.PDFDocument.create();
        const page = pdf.addPage([fixture.width, fixture.height]);
        if (fixture.sourceDpi) {
            const scan = createCanvas(fixture.pixels[0]!, fixture.pixels[1]!);
            scan.getContext('2d').fillRect(0, 0, scan.width, scan.height);
            page.drawImage(await pdf.embedPng(scan.toBuffer('image/png')), {
                x: 0,
                y: 0,
                width: fixture.width,
                height: fixture.height,
            });
        } else {
            page.drawLine({
                start: {
                    x: 0,
                    y: 0,
                },
                end: {
                    x: fixture.width,
                    y: fixture.height,
                },
                thickness: 0.1,
            });
        }
        const sourceBytes = await pdf.save();
        const sourcePath = join(tempDir, 'parity.pdf');
        await writeFile(sourcePath, sourceBytes);
        const outputRef = requireDocumentRef('browser://documents/export-parity');
        let browserBytes = new Uint8Array();
        const store = vi.spyOn(browserDocumentStore, 'createStoredDocument').mockResolvedValue(outputRef);
        const recent = vi.spyOn(browserDocumentStore, 'touchRecentFile').mockResolvedValue(undefined);
        const picker = vi.spyOn(browserPicker, 'pickSaveTarget');
        const save = vi.spyOn(browserPicker, 'saveBytesToPickerOrDownload');
        const sink = vi.spyOn(browserPicker, 'openBrowserOutputSink').mockImplementation(async () => {
            const chunks: Uint8Array[] = [];
            return {
                write: async (chunk) => {
                    chunks.push(chunk.slice());
                },
                close: async () => {
                    browserBytes = new Uint8Array(Buffer.concat(chunks));
                },
                abort: async () => true,
            };
        });
        try {
            const format = fixture.format;
            const extension = format.includes('tiff') ? 'tiff' : format;
            const fileName = `export.${extension}`;
            picker.mockResolvedValue({
                canceled: false,
                fileName,
                handle: null,
            });
            save.mockImplementation(async (bytes) => {
                browserBytes = (bytes as Uint8Array<ArrayBuffer>).slice();
                return {
                    canceled: false,
                    fileName,
                    handle: null,
                };
            });
            const task = pdfjs.getDocument({
                data: sourceBytes.slice(),
                useSystemFonts: true,
            });
            vi.mocked(loadBrowserPdfjsDocument).mockResolvedValue(await task.promise);
            const browser = createBrowserImageExportCapability();
            const browserResult =
                format === 'multipage-tiff'
                    ? await browser.exportPdfToMultiPageTiff(outputRef, [requirePageNumber(1)])
                    : await browser.exportPdfToImages(outputRef, [requirePageNumber(1)]);
            expect(browserResult.success).toBe(true);
            const desktopPath = join(tempDir, `desktop-${fileName}`);
            if (format === 'multipage-tiff') {
                await exportPdfAsMultiPageTiff(sourcePath, desktopPath);
            } else {
                await exportPdfPagesAsImages(sourcePath, desktopPath);
            }
            const desktopBytes = new Uint8Array(await readFile(desktopPath));
            const dimensions = async (bytes: Uint8Array) => {
                if (extension === 'tiff') {
                    const frames = UTIF.decode(bytes);
                    expect(frames).toHaveLength(1);
                    const frame = frames[0]!;
                    UTIF.decodeImage(bytes, frame);
                    expect(UTIF.toRGBA8(frame).byteLength).toBe(frame.width! * frame.height! * 4);
                    return {
                        pixels: [frame.width, frame.height],
                        dpi: readBrowserTiffFrameDpi(frame),
                    };
                }
                const image = await loadImage(Buffer.from(bytes));
                const metadata = readBrowserRasterImageMetadata(bytes, `.${extension}`);
                if (!metadata) {
                    throw new Error('The exported raster has no readable metadata');
                }
                return {
                    pixels: [image.width, image.height],
                    dpi: metadata.dpi,
                };
            };
            const desktopImage = await dimensions(desktopBytes);
            const browserImage = await dimensions(browserBytes);
            console.info(
                `export parity ${fixture.name} ${format}: browser=${browserImage.pixels.join('x')}@${browserImage.dpi} desktop=${desktopImage.pixels.join('x')}@${desktopImage.dpi}`,
            );
            expect(desktopImage.pixels).toEqual(fixture.pixels);
            expect(browserImage.pixels).toEqual(desktopImage.pixels);
            expect(desktopImage.dpi).toBe(fixture.dpi);
            expect(browserImage.dpi).toBe(fixture.dpi);
        } finally {
            store.mockRestore();
            recent.mockRestore();
            picker.mockRestore();
            save.mockRestore();
            sink.mockRestore();
            worker.mockRestore();
            vi.unstubAllGlobals();
        }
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
                    const result = await realQpdfWasm.runDesktopQpdfWasm(args, {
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

    it('exports TIFF page images when the target extension is TIF', async () => {
        mocks.renderPageCount = 1;
        mocks.pdfPageCount = 1;

        const outputPath = join(tempDir, 'exported.tif');

        await expect(exportPdfPagesAsImages('/tmp/input.pdf', outputPath)).resolves.toEqual([outputPath]);

        expect(mocks.runCommand).not.toHaveBeenCalledWith('/mock/pdftoppm', expect.any(Array), expect.anything());
        expect(mocks.openPdfRasterJob).toHaveBeenCalledTimes(1);
        expect(mocks.hostConvertImage).toHaveBeenCalledWith(
            expect.objectContaining({
                format: 'tiff-single',
                dpi: 300,
            }),
        );

        const outputBytes = new Uint8Array(await readFile(outputPath));
        const ifds = UTIF.decode(outputBytes);
        expect(ifds).toHaveLength(1);
        UTIF.decodeImage(outputBytes, ifds[0]!);
        expect(Array.from(UTIF.toRGBA8(ifds[0]!).slice(0, 4))).toEqual([255, 0, 0, 255]);
    });

    it('renders PNG exports through raw PPM before encoding to avoid slow native PNG output', async () => {
        mocks.renderPageCount = 1;
        mocks.pdfPageCount = 1;

        const outputPath = join(tempDir, 'exported.png');

        await expect(exportPdfPagesAsImages('/tmp/input.pdf', outputPath)).resolves.toEqual([outputPath]);

        expect(mocks.runCommand).not.toHaveBeenCalledWith('/mock/pdftoppm', expect.any(Array), expect.anything());
        expect(mocks.openPdfRasterJob).toHaveBeenCalledTimes(1);
        expectSinglePixelPng(new Uint8Array(await readFile(outputPath)), [1, 0, 0]);
    });

    it('writes fallback PNG density before the first image data chunk for the shared DjVu converter', async () => {
        const {convertRenderedPpmToImage} = await import('@electron/features/image-export/main/export');
        mocks.nativeImageCombinePath = null;
        mocks.stat.mockImplementation(realFs.stat);
        mocks.rename.mockImplementation(realFs.rename);

        const ppmPath = join(tempDir, 'density.ppm');
        const outputPath = join(tempDir, 'density.png');
        await writeFile(ppmPath, Buffer.concat([Buffer.from('P6\n1 1\n255\n'), Buffer.from([1, 0, 0])]));

        await expect(convertRenderedPpmToImage(ppmPath, 'png', undefined, undefined, 300)).resolves.toBe(outputPath);

        const bytes = new Uint8Array(await readFile(outputPath));
        const chunkTypes = pngChunkTypes(bytes);
        expect(chunkTypes.indexOf('pHYs')).toBeGreaterThan(0);
        expect(chunkTypes.indexOf('pHYs')).toBeLessThan(chunkTypes.indexOf('IDAT'));
        expect(readImageDpi(bytes, '.png')).toBe(300);
        expectSinglePixelPng(bytes, [1, 0, 0]);
    });

    it('uses host-I/O WASM PPM-to-PNG encoding when evb-pdf-image-combine-host.wasm is available', async () => {
        mocks.renderPageCount = 1;
        mocks.pdfPageCount = 1;
        mocks.nativeImageCombinePath = '/wasm/evb-pdf-image-combine-host.wasm';
        const nativePngBytes = addPngPhysicalResolution(
            encodePng({
                width: 1,
                height: 1,
                channels: 3,
                depth: 8,
                data: new Uint8Array([42, 84, 126]),
            }),
            300,
        );
        mocks.hostConvertImage.mockImplementationOnce(
            async (options: {outputPath: string; onTerminationProof?: (p: Promise<boolean>) => void}) => {
                options.onTerminationProof?.(Promise.resolve(true));
                await writeFile(options.outputPath, nativePngBytes);
                return {
                    outputPath: options.outputPath,
                    width: 1,
                    height: 1,
                    channels: 3,
                    bytesWritten: nativePngBytes.byteLength,
                    logicalOutputBytes: nativePngBytes.byteLength,
                    allocatedOutputDiskBytes: nativePngBytes.byteLength,
                    wasmLinearMemoryHighWaterBytes: 0,
                    wasmLinearMemoryEndBytes: 0,
                    elapsedMs: 1,
                };
            },
        );

        const outputPath = join(tempDir, 'exported.png');

        await expect(exportPdfPagesAsImages('/tmp/input.pdf', outputPath)).resolves.toEqual([outputPath]);

        expect(mocks.hostConvertImage).toHaveBeenCalledWith(
            expect.objectContaining({
                wasmPath: '/wasm/evb-pdf-image-combine-host.wasm',
                format: 'png',
                dpi: 300,
                outputPath: expect.stringMatching(/page-1\.png$/u),
                inputPath: expect.stringMatching(/page-1\.ppm$/u),
                onTerminationProof: expect.any(Function),
            }),
        );
        expect(Buffer.compare(await readFile(outputPath), nativePngBytes)).toBe(0);
    });

    it('uses host-I/O WASM for JPEG and single-page TIFF conversion with broker lease and termination proof', async () => {
        const {convertRenderedPpmToImage} = await import('@electron/features/image-export/main/export');
        mocks.nativeImageCombinePath = '/wasm/evb-pdf-image-combine-host.wasm';

        const jpegPpm = join(tempDir, 'page-jpeg.ppm');
        await writeFile(jpegPpm, Buffer.concat([Buffer.from('P6\n1 1\n255\n'), Buffer.from([12, 34, 56])]));
        const jpegOut = await convertRenderedPpmToImage(jpegPpm, 'jpeg', undefined, 'group-jpeg', 240);
        expect(jpegOut).toBe(join(tempDir, 'page-jpeg.jpg'));
        expect(mocks.hostConvertImage).toHaveBeenCalledWith(
            expect.objectContaining({
                wasmPath: '/wasm/evb-pdf-image-combine-host.wasm',
                format: 'jpeg',
                dpi: 240,
                inputPath: jpegPpm,
                outputPath: jpegOut,
                onTerminationProof: expect.any(Function),
            }),
        );

        const tiffPpm = join(tempDir, 'page-tiff.ppm');
        await writeFile(tiffPpm, Buffer.concat([Buffer.from('P6\n1 1\n255\n'), Buffer.from([12, 34, 56])]));
        const tiffOut = await convertRenderedPpmToImage(tiffPpm, 'tiff', undefined, 'group-tiff', 300);
        expect(tiffOut).toBe(join(tempDir, 'page-tiff.tif'));
        expect(mocks.hostConvertImage).toHaveBeenCalledWith(
            expect.objectContaining({
                wasmPath: '/wasm/evb-pdf-image-combine-host.wasm',
                format: 'tiff-single',
                dpi: 300,
                inputPath: tiffPpm,
                outputPath: tiffOut,
                onTerminationProof: expect.any(Function),
            }),
        );
        expect(mocks.broker!.getSnapshot()).toMatchObject({active: 0, queued: 0});
    });

    it('starts the 3-minute host-WASM export timeout only after broker admission and times out hung admitted workers', async () => {
        const {convertRenderedPpmToImage} = await import('@electron/features/image-export/main/export');
        mocks.nativeImageCombinePath = '/wasm/evb-pdf-image-combine-host.wasm';
        mocks.broker = new JobBroker({
            cpuTokens: 1,
            estimatedResidentBytes: 1024 ** 3,
            nativeProcesses: 1,
            ioWeight: 1,
        });

        const queuedPpm = join(tempDir, 'queued-page.ppm');
        await writeFile(queuedPpm, Buffer.concat([Buffer.from('P6\n1 1\n255\n'), Buffer.from([12, 34, 56])]));

        vi.useFakeTimers();
        try {
            const releaseBlocker = Promise.withResolvers<void>();
            const blockerAdmitted = Promise.withResolvers<void>();
            const blockerRun = mocks.broker.run(
                {
                    ownerId: 'blocker',
                    kind: 'pdf-image-combine-convert',
                    priority: 'user',
                    resources: {
                        cpuTokens: 1,
                        estimatedResidentBytes: 512 * 1024 * 1024,
                        nativeProcesses: 1,
                        ioWeight: 1,
                    },
                },
                async () => {
                    blockerAdmitted.resolve();
                    await releaseBlocker.promise;
                },
            );
            await blockerAdmitted.promise;

            let observedSignalAbortedAtAdmission: boolean | undefined;
            const queuedJpegLabel = Buffer.from('queued-then-admitted-jpeg');
            const queuedJpegBytes = Buffer.concat([
                Buffer.from([0xff, 0xd8, 0xff, 0xfe, 0x00, queuedJpegLabel.length + 2]),
                queuedJpegLabel,
                Buffer.from([0xff, 0xd9]),
            ]);
            mocks.hostConvertImage.mockImplementationOnce(
                async (options: {outputPath: string; signal?: AbortSignal; onTerminationProof?: (p: Promise<boolean>) => void}) => {
                    observedSignalAbortedAtAdmission = options.signal?.aborted;
                    await writeFile(options.outputPath, queuedJpegBytes);
                    return {
                        outputPath: options.outputPath,
                        bytesWritten: queuedJpegBytes.byteLength,
                        wasmLinearMemoryHighWaterBytes: 1024,
                        wasmLinearMemoryEndBytes: 1024,
                        elapsedMs: 1,
                    };
                },
            );

            const queuedConvertPromise = convertRenderedPpmToImage(queuedPpm, 'jpeg', undefined, 'group-queued', 300);
            // Advance past the 3-minute execution timeout while the request is still queued behind the blocker.
            await vi.advanceTimersByTimeAsync(4 * 60 * 1000);
            expect(mocks.hostConvertImage).not.toHaveBeenCalled();

            // Release the blocker so the queued request is admitted with a fresh 3-minute execution budget.
            releaseBlocker.resolve();
            await blockerRun;
            const queuedOut = await queuedConvertPromise;
            expect(observedSignalAbortedAtAdmission).toBe(false);
            expect(await readFile(queuedOut, 'utf8')).toContain('queued-then-admitted-jpeg');

            // Now verify an admitted hung worker DOES time out at 3 minutes and invokes onTerminationProof.
            const hungPpm = join(tempDir, 'hung-page.ppm');
            await writeFile(hungPpm, Buffer.concat([Buffer.from('P6\n1 1\n255\n'), Buffer.from([12, 34, 56])]));
            let terminationProofReported = false;
            mocks.hostConvertImage.mockImplementationOnce(
                async (options: {signal?: AbortSignal; onTerminationProof?: (p: Promise<boolean>) => void}) =>
                    new Promise((_resolve, reject) => {
                        options.signal?.addEventListener(
                            'abort',
                            () => {
                                terminationProofReported = true;
                                options.onTerminationProof?.(Promise.resolve(true));
                                reject(Object.assign(new Error('aborted'), {name: 'AbortError'}));
                            },
                            {once: true},
                        );
                    }),
            );

            const hungConvertPromise = convertRenderedPpmToImage(hungPpm, 'jpeg', undefined, 'group-hung', 300);
            const hungAssertion = expect(hungConvertPromise).rejects.toThrow(
                'evb-pdf-image-combine-host(ppm-to-jpeg) timed out after 180000ms',
            );
            await vi.advanceTimersByTimeAsync(3 * 60 * 1000 + 10);
            await hungAssertion;
            expect(terminationProofReported).toBe(true);
            expect(mocks.broker.getSnapshot()).toMatchObject({active: 0, queued: 0});
        } finally {
            vi.useRealTimers();
        }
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

    it.each([
        ['doc.png', 'doc.tif'],
        ['page.', 'page.tif'],
        ['x.tif.png', 'x.tif.tif'],
        ['document', 'document.tif'],
    ])('refuses TIFF destination %s and preserves the unchosen %s', async (picked, unchosen) => {
        const pickedPath = join(tempDir, picked);
        const unchosenPath = join(tempDir, unchosen);
        await writeFile(pickedPath, 'chosen original');
        await writeFile(unchosenPath, 'unchosen original');
        await expect(exportPdfAsMultiPageTiff('/tmp/input.pdf', pickedPath)).rejects.toThrow('Choose a file name ending in .tif, .tiff');
        expect(await readFile(pickedPath, 'utf8')).toBe('chosen original');
        expect(await readFile(unchosenPath, 'utf8')).toBe('unchosen original');
    });

    it.each(['doc.TIF', 'doc.TiFf', '日本語 ё.tiff'])('saves TIFF at the accepted %s', async (picked) => {
        const pickedPath = join(tempDir, picked);
        const paths = await exportPdfAsMultiPageTiff('/tmp/input.pdf', pickedPath);
        expect(paths).toEqual([pickedPath]);
        expect(UTIF.decode(await readFile(pickedPath))).toHaveLength(2);
    });

    it.each(['NativeToolBuildMismatchError', 'AbortError'])('propagates %s before starting a PNG fallback', async (name) => {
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
        expect(await readFile(output, 'utf8')).toBe('native partial output');
    });

    it('falls back to JavaScript PNG encoding on the shared DjVu converter after a host-WASM failure proven dead', async () => {
        const {convertRenderedPpmToImage} = await import('@electron/features/image-export/main/export');
        mocks.nativeImageCombinePath = '/wasm/evb-pdf-image-combine-host.wasm';
        mocks.stat.mockImplementation(realFs.stat);
        mocks.rename.mockImplementation(realFs.rename);
        mocks.hostConvertImage.mockRejectedValueOnce(new Error('evb-pdf-image-combine-host(ppm-to-png) failed'));

        const ppmPath = join(tempDir, 'proven-failure.ppm');
        const outputPath = join(tempDir, 'proven-failure.png');
        await writeFile(ppmPath, Buffer.concat([Buffer.from('P6\n1 1\n255\n'), Buffer.from([1, 0, 0])]));

        await expect(convertRenderedPpmToImage(ppmPath, 'png', undefined, undefined, 300)).resolves.toBe(outputPath);
        expectSinglePixelPng(new Uint8Array(await readFile(outputPath)), [1, 0, 0]);
    });

    it('rejects oversized rendered PPM fallback output before reading it into memory', async () => {
        const {convertRenderedPpmToImage} = await import('@electron/features/image-export/main/export');
        mocks.nativeImageCombinePath = null;
        mocks.stat.mockImplementation(async (path: string) => ({
            isFile: () => true,
            size: path.endsWith('.ppm') ? 193 * 1024 * 1024 : 1024,
        }));

        const ppmPath = join(tempDir, 'oversized.ppm');
        await writeFile(ppmPath, Buffer.concat([Buffer.from('P6\n1 1\n255\n'), Buffer.from([1, 0, 0])]));

        await expect(convertRenderedPpmToImage(ppmPath, 'png', undefined, undefined, 300)).rejects.toThrow(
            'Rendered PPM output exceeds safe read limit (192MB)',
        );
    });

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

    it('keeps an existing TIFF target when source validation fails before promotion', async () => {
        mocks.renderPageCount = 1;
        mocks.pdfPageCount = 1;
        const outputPath = join(tempDir, 'source-changed.tiff');
        await writeFile(outputPath, 'original-output');

        await expect(
            exportPdfAsMultiPageTiff('/tmp/input.pdf', outputPath, {
                beforePublish: async () => {
                    throw new Error('source changed during export');
                },
            }),
        ).rejects.toThrow('source changed during export');

        expect(await readFile(outputPath, 'utf8')).toBe('original-output');
        expect(readdirSync(tempDir)).toEqual(['source-changed.tiff']);
    });

    it('removes staged image outputs when export is canceled before promotion', async () => {
        mocks.renderPageCount = 1;
        mocks.pdfPageCount = 1;
        const controller = new AbortController();
        const defaultOpenJob = mocks.openPdfRasterJob.getMockImplementation()!;
        mocks.openPdfRasterJob.mockImplementation(async (options: TViMockPdfRasterHost.IOpenPdfRasterJobOptions) => {
            const job = await defaultOpenJob(options);
            const originalRenderPage = job.renderPage;
            return {
                ...job,
                renderPage: async (request: TViMockPdfRasterHost.IPdfRasterPageRequest) => {
                    const rendered = await originalRenderPage(request);
                    controller.abort();
                    return rendered;
                },
            };
        });

        const outputPath = join(tempDir, 'canceled.png');

        await expect(exportPdfPagesAsImages('/tmp/input.pdf', outputPath, {signal: controller.signal})).rejects.toThrow(
            'The operation was aborted',
        );

        expect(existsSync(outputPath)).toBe(false);
        expect(listStagedNames(tempDir)).toEqual([]);
    });

    it('keeps the rendered TIFF pages of a window whose native writer may still read them', async () => {
        mocks.renderPageCount = 2;
        mocks.pdfPageCount = 2;
        mocks.nativeTiffCombineEnabled = true;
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

    it('removes rendered TIFF page temps during multi-page TIFF combine before promotion', async () => {
        mocks.renderPageCount = 2;
        mocks.pdfPageCount = 2;
        const outputPath = join(tempDir, 'cleanup.tiff');
        let firstRenderedPagePath = '';
        let checkedBeforePublish = false;

        const recordRenderedPageTemp = (progress: IImageExportProgressForTest) => {
            if (progress.phase === 'rendering' && progress.processed === 2) {
                const renderDir = mocks.managedScratchDirs.find((dir) => dir.prefix === 'pdfExport-')?.path;
                const nestedRenderDir = renderDir ? readdirSync(renderDir).find((entry) => entry.startsWith('render-pages-')) : undefined;
                firstRenderedPagePath = renderDir && nestedRenderDir ? join(renderDir, nestedRenderDir, 'page-1.tif') : '';
            }
        };

        await expect(
            exportPdfAsMultiPageTiff('/tmp/input.pdf', outputPath, {
                onProgress: recordRenderedPageTemp,
                beforePublish: () => {
                    checkedBeforePublish = true;
                    expect(firstRenderedPagePath).not.toBe('');
                    expect(existsSync(firstRenderedPagePath)).toBe(false);
                },
            }),
        ).resolves.toEqual([outputPath]);

        expect(checkedBeforePublish).toBe(true);
        expect(existsSync(outputPath)).toBe(true);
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

    it('starts crash recovery at or after the last filesystem write', async () => {
        const appTempRoot = join(tempDir, 'app-temp');
        const scratchPath = await realManagedScratch.createManagedScratchTempDir('pdfExport-', appTempRoot);
        const scratchStat = await realFs.lstat(scratchPath);
        vi.useFakeTimers({
            toFake: ['Date'],
            now: Math.floor(Math.max(scratchStat.mtimeMs, scratchStat.ctimeMs)) - 1,
        });
        try {
            await restartAfterCrash(appTempRoot);
            expect(existsSync(scratchPath)).toBe(false);
        } finally {
            vi.useRealTimers();
        }
    });

    it('removes the staged TIFF of a multi-page export stopped before publishing, on the next start', async () => {
        mocks.renderPageCount = 2;
        mocks.pdfPageCount = 2;
        mocks.makeSiblingTempPath.mockImplementation(realAtomicReplace.makeSiblingTempPath);
        const outputPath = join(tempDir, 'interrupted.tiff');
        await writeFile(join(tempDir, '.fedcba9876543210.tmp'), 'not recorded');
        await writeFile(join(tempDir, 'unrelated.tmp'), 'keep');
        const publish = createStopPoint();
        void exportPdfAsMultiPageTiff('/tmp/input.pdf', outputPath, {beforePublish: publish.stop});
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

    it('removes the temporary file of a local TIFF writer that stopped mid-write, on the next start', async () => {
        mocks.renderPageCount = 2;
        mocks.pdfPageCount = 2;
        mocks.makeSiblingTempPath.mockImplementation(realAtomicReplace.makeSiblingTempPath);
        // The writer's first page read stops once its temporary file exists.
        const writerRead = Promise.withResolvers<undefined>();
        mocks.holdReads = (path) => {
            const held = basename(dirname(path)).startsWith('render-pages-') && listStagedNames(tempDir).length > 0;
            if (held) {
                writerRead.resolve(undefined);
            }
            return held;
        };
        const outputPath = join(tempDir, 'interrupted-writer.tiff');
        void exportPdfAsMultiPageTiff('/tmp/input.pdf', outputPath);
        await writerRead.promise;
        expect(listStagedNames(tempDir)).toHaveLength(1);
        mocks.holdReads = null;

        await restartAfterCrash(tempDir);

        expect(listStagedNames(tempDir)).toEqual([]);
        expect(existsSync(outputPath)).toBe(false);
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

    it('removes the temporary output of a native TIFF writer that stopped mid-write, on the next start', async () => {
        mocks.renderPageCount = 2;
        mocks.pdfPageCount = 2;
        mocks.nativeTiffCombineEnabled = true;
        const midWrite = createStopPoint();
        mocks.nativeTiffCombineStopMidWrite = () => midWrite.stop();
        mocks.makeSiblingTempPath.mockImplementation(realAtomicReplace.makeSiblingTempPath);
        const outputPath = join(tempDir, 'interrupted-native.tiff');
        void exportPdfAsMultiPageTiff('/tmp/input.pdf', outputPath);
        await midWrite.reached;
        expect(listStagedNames(tempDir)).toHaveLength(1);

        await restartAfterCrash(tempDir);

        expect(listStagedNames(tempDir)).toEqual([]);
        expect(existsSync(outputPath)).toBe(false);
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

    it.skipIf(modeIgnored)('restores the originals a split TIFF export replaced when recording its completion fails', async () => {
        mocks.renderPageCount = 26;
        mocks.pdfPageCount = 26;
        mocks.tiffWorkerPath = join(tempDir, 'mock-tiff-worker.js');
        await writeFile(mocks.tiffWorkerPath, 'mock worker');
        const appTempRoot = join(tempDir, 'app-temp');
        const scratch = usePublicationOnDisk(appTempRoot);
        const targets = [join(tempDir, 'book-part-001.tiff'), join(tempDir, 'book-part-002.tiff')];
        mocks.beforeAppend = refuseCompletionAppend;

        await expect(
            exportPdfAsMultiPageTiff('/tmp/input.pdf', join(tempDir, 'book.tiff'), {
                scratch,
                beforePublish: () => writeOriginals(targets),
            }),
        ).rejects.toThrow('EACCES');

        await expect(readTargets(targets)).resolves.toEqual(['old-1', 'old-2']);
        expect(listStagedNames(tempDir)).toEqual([]);
        await expect(readdir(appTempRoot)).resolves.toEqual([]);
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

    it.skipIf(modeIgnored)('keeps a record it could not apply past the sweep age, so a later start restores the originals', async () => {
        const appTempRoot = join(tempDir, 'app-temp');
        const {first, second} = await crashAfterFirstReplacement(appTempRoot);
        // The destination is read-only at the first start; the sweep age is zero.
        await chmod(tempDir, 0o555);
        try {
            await restartAfterCrash(appTempRoot);
        } finally {
            await chmod(tempDir, 0o755);
        }
        await expect(readFile(first, 'utf8')).resolves.toBe('new-first');

        await restartAfterCrash(appTempRoot);

        await expect(readFile(first, 'utf8')).resolves.toBe('old-first');
        await expect(readFile(second, 'utf8')).resolves.toBe('old-second');
        expect(listStagedNames(tempDir)).toEqual([]);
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

    it('keeps one visible original when the start that moved it stopped before unlinking the hidden name', async () => {
        const appTempRoot = join(tempDir, 'app-temp');
        const {first} = await crashAfterFirstReplacement(appTempRoot);
        await writeFile(join(tempDir, 'saved'), 'saved-after-crash');
        await realFs.rename(join(tempDir, 'saved'), first);
        const hidden = listStagedNames(tempDir).map((name) => join(tempDir, name));
        const firstBackup = hidden.find((path) => readFileSync(path, 'utf8') === 'old-first');
        // The move linked the backup to its visible name, then the start stopped.
        await realFs.link(firstBackup!, join(tempDir, 'first (original).png'));

        await restartAfterCrash(appTempRoot);

        await expect(readFile(join(tempDir, 'first (original).png'), 'utf8')).resolves.toBe('old-first');
        expect(existsSync(join(tempDir, 'first (original 2).png'))).toBe(false);
        expect(listStagedNames(tempDir)).toEqual([]);
    });

    it('settles the record of an export stopped before its backup existed once its target is gone', async () => {
        usePublicationOnDisk(join(tempDir, 'app-temp'));
        const appTempRoot = join(tempDir, 'app-temp');
        const targetPath = join(tempDir, 'first.png');
        await Promise.all([writeFile(targetPath, 'old-first'), writeFile(join(tempDir, 'first.staged'), 'new-first')]);
        const scratchPath = await realManagedScratch.createManagedScratchTempDir('pdfExport-', appTempRoot);
        const copying = createStopPoint();
        // The process stops before the backup copy creates anything.
        mocks.copyFileAtomic.mockImplementation(() => copying.stop());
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
        await copying.reached;
        await rm(targetPath);

        await restartAfterCrash(appTempRoot);

        await expect(readdir(appTempRoot)).resolves.toEqual([]);
        expect(listStagedNames(tempDir)).toEqual([]);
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
                const result = await realQpdfWasm.runDesktopQpdfWasm(args);
                const subset = args.at(-1)!;
                expect((await realPdfLib.PDFDocument.load(await readFile(subset))).getPageCount()).toBe(1);
                const pages = await realQpdfWasm.runDesktopQpdfWasm(['--show-pages', subset]);
                const content = /content:\s+(\d+) (\d+) R/u.exec(pages.stdout)!;
                const stream = await realQpdfWasm.runDesktopQpdfWasm([
                    `--show-object=${content[1]},${content[2]}`,
                    '--filtered-stream-data',
                    subset,
                ]);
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

    it.each(process.platform === 'win32' ? ['ordinary'] : ['ordinary', 'newline'])(
        'retains subset bytes in the injected scope on a marked failure (%s)',
        async (spelling) => {
            const source = join(tempDir, spelling === 'newline' ? 'source\nname.pdf' : 'source.pdf');
            await writeFile(source, '%PDF-1.7\n%%EOF\n');
            mocks.pdfPageCount = 2;
            const defaultRun = mocks.runCommand.getMockImplementation()!;
            const error = markUnprovenNativeTermination(new Error('subset qpdf timeout'), 'subset writer still alive');
            let subsetPath = '';
            const injectedScopes: string[] = [];
            mocks.runCommand.mockImplementation(async (command: string, args: string[], options?: unknown) => {
                if (command === '/mock/qpdf' && args.includes('--pages')) {
                    subsetPath = args.at(-1)!;
                    await writeFile(subsetPath, 'partially written subset');
                    throw error;
                }
                return defaultRun(command, args, options);
            });
            const output = join(tempDir, 'unpublished.png');
            try {
                await expect(
                    exportPdfPagesAsImages(source, output, {
                        pageNumbers: [1],
                        scratch: {
                            using: (prefix, run) =>
                                realManagedScratch.usingManagedScratchScope(prefix, tempDir, (scope) => {
                                    injectedScopes.push(scope);
                                    return run(scope);
                                }),
                        },
                    }),
                ).rejects.toBe(error);
                expect(await readFile(subsetPath, 'utf8')).toBe('partially written subset');
                expect(dirname(subsetPath)).toBe(injectedScopes[0]);
                expect(existsSync(output)).toBe(false);
            } finally {
                // The seam has no live child. Dispose only this test's retained fixtures.
                await Promise.all(
                    [...injectedScopes, ...mocks.managedScratchDirs.map((scope) => scope.path)].map((path) =>
                        realFs.rm(path, {
                            recursive: true,
                            force: true,
                        }),
                    ),
                );
            }
        },
    );

    it('acquires a mainJobBroker lease and forwards combineThreads for the TIFF combine worker', async () => {
        mocks.broker = new JobBroker({
            cpuTokens: 4,
            estimatedResidentBytes: 4 * 1024 ** 3,
            nativeProcesses: 1,
            ioWeight: 8,
        });
        mocks.tiffWorkerPath = join(tempDir, 'mock-tiff-worker.mjs');
        await writeFile(mocks.tiffWorkerPath, '');
        const workerSpy = vi.spyOn(workerTask, 'runResultWorkerTask');
        const originalBrokerRun = mocks.broker.run.bind(mocks.broker);
        const combineQueued = Promise.withResolvers<void>();
        const brokerRunSpy = vi.spyOn(mocks.broker, 'run').mockImplementation((request, work) => {
            if (request.kind === 'pdf-tiff-combine') {
                combineQueued.resolve();
            }
            return originalBrokerRun(request, work);
        });
        const blockerGate = Promise.withResolvers<void>();
        let blockerDone: Promise<void> = Promise.resolve();

        const outputPath = join(tempDir, 'leased.tiff');
        try {
            const exportPromise = exportPdfAsMultiPageTiff('/tmp/input.pdf', outputPath, {
                cancelGroup: 'tiff-lease-test',
                onProgress: (progress) => {
                    if (progress.phase === 'rendering' && progress.processed === progress.total) {
                        blockerDone = originalBrokerRun(
                            {
                                ownerId: 'blocker',
                                kind: 'native-command',
                                priority: 'user',
                                resources: {
                                    cpuTokens: 1,
                                    estimatedResidentBytes: 64 * 1024 * 1024,
                                    nativeProcesses: 1,
                                    ioWeight: 1,
                                },
                            },
                            () => blockerGate.promise,
                        );
                    }
                },
            });
            await combineQueued.promise;
            await new Promise<void>((resolve) => queueMicrotask(resolve));
            expect(workerSpy).not.toHaveBeenCalled();
            expect(mocks.broker.getSnapshot()).toMatchObject({
                active: 1,
                queued: 1,
            });

            blockerGate.resolve();
            await blockerDone;

            await expect(exportPromise).resolves.toEqual([outputPath]);
            expect(workerSpy).toHaveBeenCalledTimes(1);
            expect(workerSpy).toHaveBeenCalledWith(
                expect.objectContaining({
                    workerData: expect.objectContaining({combineThreads: 1}),
                }),
            );
            expect(mocks.broker.getSnapshot().active).toBe(0);
        } finally {
            blockerGate.resolve();
            await blockerDone.catch(() => undefined);
            brokerRunSpy.mockRestore();
            workerSpy.mockRestore();
        }
    });

    it('retains the mainJobBroker lease when the TIFF combine worker ends without termination proof', async () => {
        mocks.tiffWorkerPath = join(tempDir, 'mock-tiff-worker-unproven.mjs');
        await writeFile(mocks.tiffWorkerPath, '');
        const workerError = markUnprovenNativeTermination(new Error('combine worker hung'), 'worker still alive');
        const workerSpy = vi.spyOn(workerTask, 'runResultWorkerTask').mockImplementationOnce(async (options) => {
            const fullOptions = options as {
                onTerminationProof?: (proof: Promise<boolean>) => void;
            };
            fullOptions.onTerminationProof?.(Promise.resolve(false));
            throw workerError;
        });
        const outputPath = join(tempDir, 'unproven-worker.tiff');
        try {
            await expect(exportPdfAsMultiPageTiff('/tmp/input.pdf', outputPath, {cancelGroup: 'tiff-unproven-test'})).rejects.toBe(
                workerError,
            );
            expect(mocks.broker!.getSnapshot()).toMatchObject({
                active: 1,
                used: {nativeProcesses: 1},
            });
        } finally {
            workerSpy.mockRestore();
            await Promise.all(
                mocks.managedScratchDirs.map(({path}) =>
                    realFs.rm(path, {
                        recursive: true,
                        force: true,
                    }),
                ),
            );
        }
    });

    it('releases the worker lease before running local fallback on TiffCombineWorkerStartupError', async () => {
        mocks.broker = new JobBroker({
            cpuTokens: 4,
            estimatedResidentBytes: 4 * 1024 ** 3,
            nativeProcesses: 1,
            ioWeight: 8,
        });
        mocks.tiffWorkerPath = join(tempDir, 'mock-tiff-worker-startup-err.mjs');
        await writeFile(mocks.tiffWorkerPath, '');
        const workerSpy = vi
            .spyOn(workerTask, 'runResultWorkerTask')
            .mockRejectedValueOnce(new TiffCombineWorkerStartupError('worker failed to start'));
        let nestedLeaseAcquired = false;
        mocks.nativeTiffCombineEnabled = true;
        mocks.nativeTiffCombineStopMidWrite = async () => {
            expect(mocks.broker!.getSnapshot().active).toBe(0);
            await mocks.broker!.run(
                {
                    ownerId: 'nested-fallback',
                    kind: 'native-command',
                    priority: 'user',
                    resources: {
                        cpuTokens: 1,
                        estimatedResidentBytes: 64 * 1024 * 1024,
                        nativeProcesses: 1,
                        ioWeight: 1,
                    },
                },
                async () => {
                    nestedLeaseAcquired = true;
                },
            );
            return false;
        };
        const outputPath = join(tempDir, 'startup-fallback.tiff');
        try {
            await expect(
                exportPdfAsMultiPageTiff('/tmp/input.pdf', outputPath, {cancelGroup: 'tiff-startup-fallback-test'}),
            ).resolves.toEqual([outputPath]);
            expect(nestedLeaseAcquired).toBe(true);
            expect(mocks.nativeTiffCombinePageGroups).toHaveLength(1);
            expect(mocks.broker.getSnapshot().active).toBe(0);
        } finally {
            workerSpy.mockRestore();
        }
    });

    it('invokes local host-Wasm TIFF combine fallback when the TIFF combine worker is missing', async () => {
        mocks.nativeTiffCombineEnabled = true;
        const outputPath = join(tempDir, 'missing-worker-fallback.tiff');
        await expect(exportPdfAsMultiPageTiff('/tmp/input.pdf', outputPath, {cancelGroup: 'tiff-missing-worker-group'})).resolves.toEqual([
            outputPath,
        ]);
        expect(mocks.nativeTiffCombinePageGroups).toHaveLength(1);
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

    it('promotes and rolls back many single-file batches via the shared ledger cleanly', async () => {
        const template = join(tempDir, 'many-batches.png');
        const ledger = createStagedFilePublicationLedger();
        const totalBatches = 120;
        const publishedPaths: string[] = [];

        for (let page = 1; page <= totalBatches; page += 1) {
            const stagedPath = join(tempDir, `many-${page}.staged`);
            await writeFile(stagedPath, `page-${page}`);
            const promoted = await promoteStagedFiles(
                [
                    {
                        stagedPath,
                        targetPath: template,
                        suffix: `-page-${String(page).padStart(3, '0')}`,
                        allowOverwrite: false,
                    },
                ],
                undefined,
                ledger,
            );
            publishedPaths.push(...promoted);
        }

        expect(publishedPaths).toHaveLength(totalBatches);
        expect(ledger.promotedFiles).toHaveLength(totalBatches);

        // Duplicate target against the very first batch is still caught by the shared ledger.
        const dupStaged = join(tempDir, 'many-dup.staged');
        await writeFile(dupStaged, 'dup');
        await expect(
            promoteStagedFiles(
                [
                    {
                        stagedPath: dupStaged,
                        targetPath: publishedPaths[0]!,
                        suffix: '',
                        allowOverwrite: true,
                    },
                ],
                undefined,
                ledger,
            ),
        ).rejects.toThrow('Duplicate image export target');

        await rollbackStagedFilePublications(ledger);
        expect(ledger.promotedFiles).toEqual([]);
        for (const publishedPath of publishedPaths) {
            expect(existsSync(publishedPath)).toBe(false);
        }
        // Re-promoting page 1 reuses the original filename after rollback released it.
        const reuseStaged = join(tempDir, 'many-reuse.staged');
        await writeFile(reuseStaged, 'reused-page-1');
        await expect(
            promoteStagedFiles(
                [
                    {
                        stagedPath: reuseStaged,
                        targetPath: template,
                        suffix: '-page-001',
                        allowOverwrite: false,
                    },
                ],
                undefined,
                ledger,
            ),
        ).resolves.toEqual([publishedPaths[0]]);
        await rollbackStagedFilePublications(ledger);
    });

    it('sizes image export concurrency from broker capacity and host profile without oversubscribing constrained hosts', () => {
        const gib = 1024 ** 3;
        const lowProfile = {
            logicalCpus: 2,
            totalRamBytes: 4 * gib,
            safeMode: false,
            detectedTier: 'low' as const,
            performanceMode: 'auto' as const,
            tier: 'low' as const,
        };
        const mediumProfile = {
            logicalCpus: 4,
            totalRamBytes: 8 * gib,
            safeMode: false,
            detectedTier: 'medium' as const,
            performanceMode: 'auto' as const,
            tier: 'medium' as const,
        };
        const high8Profile = {
            logicalCpus: 8,
            totalRamBytes: 16 * gib,
            safeMode: false,
            detectedTier: 'high' as const,
            performanceMode: 'auto' as const,
            tier: 'high' as const,
        };
        const high16Profile = {
            logicalCpus: 16,
            totalRamBytes: 32 * gib,
            safeMode: false,
            detectedTier: 'high' as const,
            performanceMode: 'auto' as const,
            tier: 'high' as const,
        };
        const high32Profile = {
            logicalCpus: 32,
            totalRamBytes: 64 * gib,
            safeMode: false,
            detectedTier: 'high' as const,
            performanceMode: 'auto' as const,
            tier: 'high' as const,
        };

        expect(
            resolveImageExportConcurrency({
                capacity: resolveMainJobBrokerCapacity(lowProfile),
                hostProfile: lowProfile,
            }),
        ).toBe(1);
        expect(
            resolveImageExportConcurrency({
                capacity: resolveMainJobBrokerCapacity(lowProfile),
                hostProfile: null,
            }),
        ).toBe(1);
        expect(
            resolveImageExportConcurrency({
                capacity: resolveMainJobBrokerCapacity(high16Profile),
                hostProfile: {
                    ...high16Profile,
                    performanceMode: 'low',
                },
            }),
        ).toBe(1);
        expect(
            resolveImageExportConcurrency({
                capacity: resolveMainJobBrokerCapacity(mediumProfile),
                hostProfile: mediumProfile,
            }),
        ).toBe(2);
        expect(
            resolveImageExportConcurrency({
                capacity: resolveMainJobBrokerCapacity(high8Profile),
                hostProfile: high8Profile,
            }),
        ).toBe(4);
        expect(
            resolveImageExportConcurrency({
                capacity: resolveMainJobBrokerCapacity(high16Profile),
                hostProfile: high16Profile,
            }),
        ).toBe(8);
        expect(
            resolveImageExportConcurrency({
                capacity: resolveMainJobBrokerCapacity(high32Profile),
                hostProfile: high32Profile,
            }),
        ).toBe(12);
    });

    it('bounds host-WASM PPM-to-PNG conversion concurrency to 1 on 2-core / 4 GiB broker capacity and scales on high-tier capacity', async () => {
        const gib = 1024 ** 3;
        mocks.renderPageCount = 4;
        mocks.pdfPageCount = 4;
        mocks.nativeImageCombinePath = '/wasm/evb-pdf-image-combine-host.wasm';
        const defaultHostConvert = mocks.hostConvertImage.getMockImplementation()!;

        const measurePeakConcurrency = async (
            capacity: ReturnType<typeof resolveMainJobBrokerCapacity>,
            waitForConcurrentSiblings: number,
        ) => {
            mocks.broker = new JobBroker(capacity);
            let active = 0;
            let peak = 0;
            const barrier = Promise.withResolvers<void>();
            mocks.hostConvertImage.mockImplementation(async (options: Parameters<typeof defaultHostConvert>[0]) => {
                active += 1;
                peak = Math.max(peak, active);
                try {
                    if (waitForConcurrentSiblings > 1) {
                        if (active >= waitForConcurrentSiblings) {
                            barrier.resolve();
                        }
                        await barrier.promise;
                    } else {
                        await Promise.resolve();
                    }
                    return await defaultHostConvert(options);
                } finally {
                    active -= 1;
                }
            });
            await exportPdfPagesAsImages('/tmp/input.pdf', join(tempDir, `concurrency-${capacity.cpuTokens}.png`));
            return peak;
        };

        const lowPeak = await measurePeakConcurrency(
            resolveMainJobBrokerCapacity({
                logicalCpus: 2,
                totalRamBytes: 4 * gib,
                safeMode: false,
                detectedTier: 'low',
                performanceMode: 'auto',
                tier: 'low',
            }),
            1,
        );
        const highPeak = await measurePeakConcurrency(
            resolveMainJobBrokerCapacity({
                logicalCpus: 8,
                totalRamBytes: 16 * gib,
                safeMode: false,
                detectedTier: 'high',
                performanceMode: 'auto',
                tier: 'high',
            }),
            4,
        );

        expect(lowPeak).toBe(1);
        expect(highPeak).toBe(4);
    });

    it('offloads JS PNG fallback encoding to a real worker_thread with DPI metadata and abort cleanup', async () => {
        mocks.nativeImageCombinePath = null;
        const {build} = await import('esbuild');
        mocks.tiffWorkerPath = join(tempDir, 'image-export-ppm-worker.mjs');
        await build({
            entryPoints: ['electron/features/image-export/main/tiffCombineWorker.ts'],
            outfile: mocks.tiffWorkerPath,
            bundle: true,
            platform: 'node',
            format: 'esm',
            external: ['electron'],
            tsconfig: 'tsconfig.base.json',
        });
        const actualWorkerTask = await vi.importActual<typeof WorkerTask>('@electron/utils/workerTask');
        const workerSpy = vi.spyOn(workerTask, 'runResultWorkerTask').mockImplementation(actualWorkerTask.runResultWorkerTask);
        try {
            mocks.stat.mockImplementation(realFs.stat);
            mocks.rename.mockImplementation(realFs.rename);
            mocks.atomicReplace.mockImplementation(realAtomicReplace.atomicReplace);
            const {convertRenderedPpmToImage} = await import('@electron/features/image-export/main/export');

            const rgbPpm = join(tempDir, 'worker-rgb.ppm');
            await writeFile(rgbPpm, Buffer.concat([Buffer.from('P6\n2 1\n255\n'), Buffer.from([12, 34, 56, 200, 100, 50])]));
            const rgbPngPath = await convertRenderedPpmToImage(rgbPpm, 'png', undefined, undefined, 240);
            expect(rgbPngPath).toBe(join(tempDir, 'worker-rgb.png'));
            expect(existsSync(rgbPpm)).toBe(false);
            expect(workerSpy).toHaveBeenCalledWith(
                expect.objectContaining({
                    workerPath: mocks.tiffWorkerPath,
                    workerData: expect.objectContaining({
                        task: 'ppm-to-png',
                        dpi: 240,
                    }),
                }),
            );
            const decodedRgb = decodePng(await readFile(rgbPngPath));
            expect(decodedRgb.width).toBe(2);
            expect(decodedRgb.height).toBe(1);
            expect(decodedRgb.channels).toBe(3);
            expect(Array.from(decodedRgb.data)).toEqual([12, 34, 56, 200, 100, 50]);
            expect(readImageDpi(new Uint8Array(await readFile(rgbPngPath)), '.png')).toBe(240);

            // Grayscale lossless collapse also runs inside the worker thread.
            const grayPpm = join(tempDir, 'worker-gray.ppm');
            await writeFile(grayPpm, Buffer.concat([Buffer.from('P6\n1 1\n255\n'), Buffer.from([99, 99, 99])]));
            const grayPngPath = await convertRenderedPpmToImage(grayPpm, 'png', undefined, undefined, 300);
            const decodedGray = decodePng(await readFile(grayPngPath));
            expect(decodedGray.channels).toBe(1);
            expect(Array.from(decodedGray.data)).toEqual([99]);

            // Already-aborted signal rejects before writing PNG and preserves source PPM.
            const abortedPpm = join(tempDir, 'worker-aborted.ppm');
            await writeFile(abortedPpm, Buffer.concat([Buffer.from('P6\n1 1\n255\n'), Buffer.from([1, 2, 3])]));
            const controller = new AbortController();
            controller.abort();
            await expect(convertRenderedPpmToImage(abortedPpm, 'png', controller.signal, undefined, 300)).rejects.toMatchObject({
                name: 'AbortError',
            });
            expect(existsSync(join(tempDir, 'worker-aborted.png'))).toBe(false);
            expect(existsSync(abortedPpm)).toBe(true);
        } finally {
            workerSpy.mockRestore();
        }
    });

    it('admits JS PNG fallback conversions through mainJobBroker and releases leases cleanly', async () => {
        mocks.nativeImageCombinePath = null;
        const {convertRenderedPpmToImage} = await import('@electron/features/image-export/main/export');
        mocks.stat.mockImplementation(realFs.stat);
        mocks.rename.mockImplementation(realFs.rename);

        const ppmPath = join(tempDir, 'broker-admitted.ppm');
        await writeFile(ppmPath, Buffer.concat([Buffer.from('P6\n1 1\n255\n'), Buffer.from([10, 20, 30])]));

        // Saturate the broker so the JS fallback must wait for admission rather than bypassing it.
        const blockingLease = await mocks.broker!.acquire({
            ownerId: 'blocker',
            kind: 'blocking-job',
            priority: 'user',
            resources: mocks.broker!.getSnapshot().capacity,
        });
        let settled = false;
        const conversionPromise = convertRenderedPpmToImage(ppmPath, 'png', undefined, 'group-1', 300).finally(() => {
            settled = true;
        });

        await vi.waitFor(() => expect(mocks.broker!.getSnapshot().queued).toBe(1));
        expect(settled).toBe(false);

        blockingLease.release();
        const pngPath = await conversionPromise;
        expectSinglePixelPng(new Uint8Array(await readFile(pngPath)), [10, 20, 30]);
        expect(mocks.broker!.getSnapshot()).toMatchObject({
            active: 0,
            queued: 0,
        });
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

    it('passes physical DPI (never dpi*UserUnit), imageExport preset, pdf-default layers, display+enable annotations, enclosing brokerRun, and I1 complexity', async () => {
        mocks.enableI1SourceDpiProbe = true;
        mocks.sourceImageDpi = 400; // raw 400 / UserUnit 2 => physical 200 DPI
        mocks.pdfPageCount = 2;
        mocks.renderPageCount = 2;
        mocks.pageSizeOverrides = {
            1: {
                widthPts: 200,
                heightPts: 300,
                xPoints: 10,
                yPoints: 20,
                mediaXPoints: 0,
                mediaYPoints: 0,
                mediaWidthPoints: 250,
                mediaHeightPoints: 350,
                rotation: 90,
                userUnit: 2,
            },
            2: {
                widthPts: 200,
                heightPts: 300,
                rotation: 270,
                userUnit: 1,
            },
        };
        const outputPath = join(tempDir, 'cutover-contract.jpg');

        await expect(exportPdfPagesAsImages('/tmp/input.pdf', outputPath)).resolves.toEqual([
            join(tempDir, 'cutover-contract-001.jpg'),
            join(tempDir, 'cutover-contract-002.jpg'),
        ]);

        expect(mocks.openPdfRasterJob).toHaveBeenCalledTimes(1);
        expect(mocks.rasterJobOpens[0]).toMatchObject({
            limitPreset: 'imageExport',
            brokerRun: expect.objectContaining({
                broker: expect.anything(),
                lease: expect.objectContaining({
                    resources: expect.objectContaining({
                        cpuTokens: 1,
                        nativeProcesses: 1,
                    }),
                }),
            }),
        });
        expect(mocks.rasterPageRequests).toHaveLength(2);
        // Physical DPI for page 1 (raw 400 / UserUnit 2 = 200) and page 2 (raw 400 / UserUnit 1 = 400) => max physical = 400 DPI.
        expect(mocks.rasterPageRequests[0]).toMatchObject({
            page: 1,
            dpi: 400,
            userUnit: 2,
            rotation: 90,
            box: {xPoints: 10, yPoints: 20, widthPoints: 200, heightPoints: 300},
            intent: 'display',
            layerPolicy: 'pdf-default',
            annotations: 'enable',
            channels: 3,
            complexity: expect.objectContaining({
                hasTransparencyGroup: true,
                inventoryComplete: true,
                largestImagesDecodedBytes: [100 * 100 * 4, 0],
            }),
        });
        expect(mocks.rasterPageRequests[1]).toMatchObject({
            page: 2,
            dpi: 400,
            userUnit: 1,
            rotation: 270,
        });
        expect(mocks.hostConvertImage).toHaveBeenCalledWith(
            expect.objectContaining({
                format: 'jpeg',
                dpi: 400,
                jpegQuality: 75,
            }),
        );
        expect(mocks.broker!.getSnapshot()).toMatchObject({active: 0, queued: 0});
    });

    it('uses createPdfDerivedView(remove-crop) for off-crop MediaBox requests and disposes only after K1 renderer proof', async () => {
        mocks.pdfPageCount = 1;
        mocks.renderPageCount = 1;
        mocks.pageSizeOverrides = {
            1: {
                widthPts: 200,
                heightPts: 200,
                xPoints: 0,
                yPoints: 0,
                mediaXPoints: 0,
                mediaYPoints: 0,
                mediaWidthPoints: 200,
                mediaHeightPoints: 200,
                cropXPoints: 20,
                cropYPoints: 20,
                cropWidthPoints: 100,
                cropHeightPoints: 100,
                renderBox: 'mediabox',
                rotation: 0,
                userUnit: 1,
            },
        };
        const outputPath = join(tempDir, 'off-crop.png');

        await expect(exportPdfPagesAsImages('/tmp/input.pdf', outputPath)).resolves.toEqual([outputPath]);

        expect(mocks.createPdfDerivedView).toHaveBeenCalledTimes(1);
        expect(mocks.derivedViewRequests[0]).toMatchObject({
            kind: 'remove-crop',
            sourcePath: '/tmp/input.pdf',
            pages: [1],
            brokerRun: expect.anything(),
        });
        expect(mocks.rasterJobOpens[0]).toMatchObject({
            derivedView: expect.objectContaining({kind: 'remove-crop'}),
        });
        expect(mocks.broker!.getSnapshot()).toMatchObject({active: 0, queued: 0});
    });

    it('rechecks dimensions after the 1-DPI floor and refuses pages exceeding 8,190 px before opening a raster job', async () => {
        expect(resolveExportRenderDpi(300, [{widthPts: 700_000, heightPts: 1000}])).toBe(1);
        expect(() => assertExportRenderDimensionsWithinLimit(9_723, 14, 1)).toThrow(RangeError);

        mocks.pdfPageCount = 1;
        mocks.renderPageCount = 1;
        mocks.pageSizeOverrides = {
            1: {
                widthPts: 700_000,
                heightPts: 1_000,
            },
        };
        const outputPath = join(tempDir, 'oversized-after-floor.png');

        await expect(exportPdfPagesAsImages('/tmp/input.pdf', outputPath)).rejects.toThrow(
            /exceeds the image export raster limit \(8190px \/ 67076100 pixels\)/u,
        );
        expect(mocks.openPdfRasterJob).not.toHaveBeenCalled();
        expect(mocks.broker!.getSnapshot()).toMatchObject({active: 0, queued: 0});
    });

    it('shortens render windows when byte admission demands and never runs concurrent raster host sessions', async () => {
        const mib = 1024 * 1024;
        const giantPages = Array.from({length: 5}, (_, index) => ({
            pageNumber: index + 1,
            pnmBytes: 192 * mib,
        }));
        const split = splitPlannedPagesForRenderWindow(giantPages, {
            maxWindowPages: 5,
            maxRasterScratchBytes: 1024 * mib,
        });
        // 4 pages of 192 MiB P6 => 192*2 + 16 + 3*192 = 976 MiB <= 1024 MiB; page 5 would need 1168 MiB > 1024 MiB.
        expect(split.map((window) => window.length)).toEqual([4, 1]);

        // Even on a 16-core broker with 5 giant pages, only ONE raster host session runs at a time.
        mocks.broker = new JobBroker({
            cpuTokens: 16,
            estimatedResidentBytes: 16 * 1024 ** 3,
            nativeProcesses: 8,
            ioWeight: 16,
        });
        mocks.pdfPageCount = 5;
        mocks.renderPageCount = 5;
        mocks.pageWidthPts = 1_960;
        mocks.pageHeightPts = 1_960;
        let activeRasterHosts = 0;
        let peakRasterHosts = 0;
        const defaultOpenJob = mocks.openPdfRasterJob.getMockImplementation()!;
        mocks.openPdfRasterJob.mockImplementation(async (options: TViMockPdfRasterHost.IOpenPdfRasterJobOptions) => {
            activeRasterHosts += 1;
            peakRasterHosts = Math.max(peakRasterHosts, activeRasterHosts);
            const job = await defaultOpenJob(options);
            const originalClose = job.close;
            return {
                ...job,
                close: async (closeOptions?: {keepStagedOutputs?: boolean; reason?: string}) => {
                    try {
                        return await originalClose(closeOptions);
                    } finally {
                        activeRasterHosts -= 1;
                    }
                },
            };
        });

        const outputPath = join(tempDir, 'giant-window-split.png');
        await expect(exportPdfPagesAsImages('/tmp/input.pdf', outputPath)).resolves.toHaveLength(5);
        expect(peakRasterHosts).toBe(1);
        expect(mocks.rasterJobOpens.length).toBe(2);
        expect(mocks.broker.getSnapshot()).toMatchObject({active: 0, queued: 0});
    });

    it('charges scratch and destination volumes separately when they reside on different filesystems', async () => {
        const budgets = estimateImageExportVolumeBudgets({
            pageCount: 4,
            renderDpi: 300,
            pageSizes: [{widthPts: 612, heightPts: 792}],
            windowMaxPages: 25,
            multiPageTiff: true,
            backupSiblingBytes: 2 * 1024 * 1024,
        });
        expect(budgets.opfsAndDownloadBytes).toBeGreaterThan(0);
        expect(budgets.retainedTiffPagesBytes).toBeGreaterThan(0);
        expect(budgets.combiningWriterBytes).toBeGreaterThan(0);
        expect(budgets.backupSiblingBytes).toBe(2 * 1024 * 1024);
        expect(budgets.scratchBytes).toBeGreaterThan(budgets.opfsAndDownloadBytes);
        expect(budgets.destinationBytes).toBeGreaterThan(budgets.backupSiblingBytes);

        // Simulate scratch on dev 10n (low free space) and destination on dev 20n (plenty of free space).
        mocks.stat.mockImplementation(async (dirPath: string) => ({
            isFile: () => false,
            size: 0,
            dev: dirPath.includes('scratch') ? 10n : 20n,
        }));
        mocks.statfs.mockImplementation(async (dirPath: string) => ({
            bavail: dirPath.includes('scratch') ? 1 : 100_000_000,
            bsize: 4096,
        }));

        await expect(assertImageExportVolumeFreeSpace('/tmp/scratch-vol', '/tmp/dest-vol', budgets)).rejects.toThrow(
            'Image export does not have enough free space for projected staging',
        );
    });

    it('keeps source P6 intact if converted output verification fails and returns broker to baseline on K1 aborts', async () => {
        mocks.pdfPageCount = 1;
        mocks.renderPageCount = 1;
        let capturedP6Path = '';
        mocks.hostConvertImage.mockImplementationOnce(
            async (options: {inputPath: string; outputPath: string; onTerminationProof?: (p: Promise<boolean>) => void}) => {
                capturedP6Path = options.inputPath;
                options.onTerminationProof?.(Promise.resolve(true));
                // Write an empty (0-byte) output file to fail verification before P6 release.
                await writeFile(options.outputPath, Buffer.alloc(0));
                return {
                    outputPath: options.outputPath,
                    width: 1,
                    height: 1,
                    channels: 3,
                    bytesWritten: 0,
                    logicalOutputBytes: 0,
                    allocatedOutputDiskBytes: 0,
                    wasmLinearMemoryHighWaterBytes: 0,
                    wasmLinearMemoryEndBytes: 0,
                    elapsedMs: 1,
                };
            },
        );
        mocks.stat.mockImplementation(async (targetPath: string) => {
            if (targetPath.endsWith('.jpg')) {
                return {isFile: () => true, size: 0};
            }
            return {isFile: () => true, size: 1024};
        });

        await expect(exportPdfPagesAsImages('/tmp/input.pdf', join(tempDir, 'empty-jpeg.jpg'))).rejects.toThrow(
            'Image export encoder produced an invalid output file',
        );
        expect(capturedP6Path).not.toBe('');
        expect(mocks.broker!.getSnapshot()).toMatchObject({active: 0, queued: 0});

        // K1 abort at open and render both return broker to baseline (active === 0).
        const openAbort = new AbortController();
        mocks.openPdfRasterJob.mockImplementationOnce(async (options: TViMockPdfRasterHost.IOpenPdfRasterJobOptions) => {
            const proof = Promise.withResolvers<boolean>();
            options.brokerRun?.onTerminationProof(proof.promise);
            openAbort.abort();
            proof.resolve(true);
            throw Object.assign(new Error('Aborted during open'), {name: 'AbortError'});
        });
        await expect(
            exportPdfPagesAsImages('/tmp/input.pdf', join(tempDir, 'abort-open.png'), {signal: openAbort.signal}),
        ).rejects.toMatchObject({
            name: 'AbortError',
        });
        expect(mocks.broker!.getSnapshot()).toMatchObject({active: 0, queued: 0});
    });

    it('carries top two decoded image sizes, conservative transparency charge, and actual inventoryComplete from real I1 wire payloads into D21 complexity admission (S2)', async () => {
        const {PDF_RASTER_LIMIT_PRESETS} = await import('@contracts/pdfRasterJob');
        const {estimatePdfRasterPageResources, resolvePdfRasterOpenLimits} = await import('@electron/pdf/pdfRasterHost');
        const sourcePath = join(tempDir, 'i1-two-images-transparency.pdf');
        await writeFile(sourcePath, '%PDF-1.7\n%%EOF\n');

        mocks.pdfPageCount = 3;
        mocks.renderPageCount = 3;
        mocks.pageWidthPts = 612;
        mocks.pageHeightPts = 792;
        const defaultRunCommand = mocks.runCommand.getMockImplementation()!;
        mocks.runCommand.mockImplementation(async (command: string, args: string[], options?: {onStdout?: (chunk: string) => void}) => {
            if (args[0] === 'inspect-scan-cleanup-pdf') {
                if (args.includes('--close-session')) {
                    return {stdout: '', stderr: '', exitCode: 0};
                }
                // Real I1 inspect-scan-cleanup-pdf wire payload omits hasTransparencyGroup.
                return {
                    stdout: JSON.stringify({
                        pageCount: 3,
                        pages: [
                            {
                                pageNumber: 1,
                                rasterInventoryComplete: true,
                                hasAnnotations: false,
                                rasterUses: [
                                    {
                                        kind: 'image',
                                        widthPx: 3000,
                                        heightPx: 2000,
                                        bitsPerComponent: 8,
                                        objectNumber: 10,
                                        xPpi: 300,
                                        yPpi: 300,
                                        filters: ['DCTDecode'],
                                        encoding: 'jpeg',
                                        hasJbig2Globals: false,
                                        hasDecodeParms: false,
                                        placement: [1, 0, 0, 1, 0, 0],
                                    },
                                    {
                                        kind: 'image',
                                        widthPx: 2500,
                                        heightPx: 2000,
                                        bitsPerComponent: 8,
                                        objectNumber: 11,
                                        xPpi: 300,
                                        yPpi: 300,
                                        filters: ['DCTDecode'],
                                        encoding: 'jpeg',
                                        hasJbig2Globals: false,
                                        hasDecodeParms: false,
                                        placement: [1, 0, 0, 1, 0, 0],
                                    },
                                    {
                                        kind: 'image',
                                        widthPx: 1000,
                                        heightPx: 1000,
                                        bitsPerComponent: 8,
                                        objectNumber: 12,
                                        xPpi: 300,
                                        yPpi: 300,
                                        filters: ['DCTDecode'],
                                        encoding: 'jpeg',
                                        hasJbig2Globals: false,
                                        hasDecodeParms: false,
                                        placement: [1, 0, 0, 1, 0, 0],
                                    },
                                ],
                            },
                            {
                                pageNumber: 2,
                                rasterInventoryComplete: true,
                                hasAnnotations: false,
                                rasterUses: [
                                    {
                                        kind: 'image',
                                        widthPx: 1200,
                                        heightPx: 1000,
                                        bitsPerComponent: 8,
                                        objectNumber: 20,
                                        xPpi: 300,
                                        yPpi: 300,
                                        filters: ['DCTDecode'],
                                        encoding: 'jpeg',
                                        hasJbig2Globals: false,
                                        hasDecodeParms: false,
                                        placement: [1, 0, 0, 1, 0, 0],
                                    },
                                ],
                            },
                            {
                                pageNumber: 3,
                                rasterInventoryComplete: false,
                                rasterInventoryIncompleteReason: 'extgstate-smask-group',
                                hasAnnotations: false,
                                rasterUses: [
                                    {
                                        kind: 'image',
                                        widthPx: 1500,
                                        heightPx: 1000,
                                        bitsPerComponent: 8,
                                        objectNumber: 30,
                                        xPpi: 300,
                                        yPpi: 300,
                                        filters: ['DCTDecode'],
                                        encoding: 'jpeg',
                                        hasJbig2Globals: false,
                                        hasDecodeParms: false,
                                        placement: [1, 0, 0, 1, 0, 0],
                                    },
                                ],
                            },
                        ],
                    }),
                    stderr: '',
                    exitCode: 0,
                };
            }
            return defaultRunCommand(command, args, options);
        });

        await expect(exportPdfPagesAsImages(sourcePath, join(tempDir, 's2-complexity.png'))).resolves.toHaveLength(3);

        const firstImageBytes = 3000 * 2000 * 4;
        const secondImageBytes = 2500 * 2000 * 4;
        expect(mocks.rasterPageRequests).toHaveLength(3);
        expect(mocks.rasterPageRequests[0]?.complexity).toMatchObject({
            hasTransparencyGroup: true,
            inventoryComplete: true,
            largestImagesDecodedBytes: [firstImageBytes, secondImageBytes],
        });
        expect(mocks.rasterPageRequests[1]?.complexity).toMatchObject({
            hasTransparencyGroup: true,
            inventoryComplete: true,
            largestImagesDecodedBytes: [1200 * 1000 * 4, 0],
        });
        expect(mocks.rasterPageRequests[2]?.complexity).toMatchObject({
            hasTransparencyGroup: true,
            inventoryComplete: false,
            largestImagesDecodedBytes: [1500 * 1000 * 4, 0],
        });

        const imageExportLimits = resolvePdfRasterOpenLimits(PDF_RASTER_LIMIT_PRESETS.imageExport);
        const expectedLeaseResidentBytes = estimatePdfRasterPageResources(
            imageExportLimits,
            mocks.rasterPageRequests[0]!.complexity,
        ).estimatedResidentBytes;
        const singleImageOnlyResidentBytes = estimatePdfRasterPageResources(imageExportLimits, {
            ...mocks.rasterPageRequests[0]!.complexity!,
            largestImagesDecodedBytes: [firstImageBytes, 0],
        }).estimatedResidentBytes;
        const noTransparencyResidentBytes = estimatePdfRasterPageResources(imageExportLimits, {
            ...mocks.rasterPageRequests[0]!.complexity!,
            hasTransparencyGroup: false,
        }).estimatedResidentBytes;
        expect(expectedLeaseResidentBytes - singleImageOnlyResidentBytes).toBe(secondImageBytes);
        expect(expectedLeaseResidentBytes - noTransparencyResidentBytes).toBe(256 * 1024 * 1024);
        expect(mocks.rasterJobOpens[0]?.brokerRun?.lease.resources.estimatedResidentBytes).toBe(expectedLeaseResidentBytes);
        expect(mocks.rasterJobOpens[0]?.complexity).toMatchObject({
            hasTransparencyGroup: true,
            inventoryComplete: true,
            largestImagesDecodedBytes: [firstImageBytes, secondImageBytes],
        });
    });

    it('estimates full retained destination output across all windows and rejects a 3 GiB multi-window export on a 2.5 GiB destination volume (S3)', async () => {
        const gib = 1024 ** 3;
        // 983.04 pts @ 300 DPI => 4096x4096 px => 64 MiB/page output estimate; 48 pages => 3 GiB total across multiple windows.
        const budgets = estimateImageExportVolumeBudgets({
            pageCount: 48,
            renderDpi: 300,
            pageSizes: [{widthPts: 983.04, heightPts: 983.04}],
            windowMaxPages: 25,
            multiPageTiff: false,
            backupSiblingBytes: 0,
        });
        expect(budgets.encodedWindowBytes).toBeLessThanOrEqual(2 * gib);
        expect(budgets.destinationOutputBytes).toBe(3 * gib);
        expect(budgets.destinationBytes).toBe(3 * gib);

        // Scratch volume (dev 10n) has plenty of free space (20 GiB); destination volume (dev 20n) has only 2.5 GiB free.
        mocks.stat.mockImplementation(async (dirPath: string) => ({
            isFile: () => false,
            size: 0,
            dev: dirPath.includes('scratch') ? 10n : 20n,
        }));
        const bsize = 4096;
        const twoPointFiveGibBlocks = Math.floor((2.5 * gib) / bsize);
        const twentyGibBlocks = Math.floor((20 * gib) / bsize);
        mocks.statfs.mockImplementation(async (dirPath: string) => ({
            bavail: dirPath.includes('scratch') ? twentyGibBlocks : twoPointFiveGibBlocks,
            bsize,
        }));

        await expect(assertImageExportVolumeFreeSpace('/tmp/scratch-vol', '/tmp/dest-vol', budgets)).rejects.toThrow(
            'Image export does not have enough free space for projected staging',
        );

        // Once destination has 3.5 GiB free, the same 3 GiB multi-window export is admitted.
        const threePointFiveGibBlocks = Math.floor((3.5 * gib) / bsize);
        mocks.statfs.mockImplementation(async (dirPath: string) => ({
            bavail: dirPath.includes('scratch') ? twentyGibBlocks : threePointFiveGibBlocks,
            bsize,
        }));
        await expect(assertImageExportVolumeFreeSpace('/tmp/scratch-vol', '/tmp/dest-vol', budgets)).resolves.toBeUndefined();
    });

    it('sums destination estimates from actual page width x height so a 500-page US Letter PNG export fits on an 18 GiB shared volume (S7)', async () => {
        const gib = 1024 ** 3;
        const letterPage = {widthPts: 612, heightPts: 792};
        const perPageBytes = Math.ceil((612 * 300) / 72) * Math.ceil((792 * 300) / 72) * 4;
        expect(perPageBytes).toBe(2550 * 3300 * 4);

        const perPageSizes = Array.from({length: 500}, () => ({...letterPage}));
        const fullArrayBudgets = estimateImageExportVolumeBudgets({
            pageCount: 500,
            renderDpi: 300,
            pageSizes: perPageSizes,
            windowMaxPages: 5,
            multiPageTiff: false,
            backupSiblingBytes: 0,
        });
        const uniformSummaryBudgets = estimateImageExportVolumeBudgets({
            pageCount: 500,
            renderDpi: 300,
            pageSizes: [letterPage],
            windowMaxPages: 5,
            multiPageTiff: false,
            backupSiblingBytes: 0,
        });
        expect(fullArrayBudgets).toEqual(uniformSummaryBudgets);
        expect(fullArrayBudgets.destinationOutputBytes).toBe(500 * perPageBytes);
        expect(fullArrayBudgets.scratchBytes + fullArrayBudgets.destinationBytes).toBeLessThanOrEqual(18 * gib);

        // Mixed document: 499 Letter pages + 1 wide 1224x792 page should sum actual per-page areas, not 500x largest page.
        const mixedSizes = [...Array.from({length: 499}, () => ({...letterPage})), {widthPts: 1224, heightPts: 792}];
        const widePageBytes = Math.ceil((1224 * 300) / 72) * Math.ceil((792 * 300) / 72) * 4;
        const mixedBudgets = estimateImageExportVolumeBudgets({
            pageCount: 500,
            renderDpi: 300,
            pageSizes: mixedSizes,
            windowMaxPages: 5,
            multiPageTiff: false,
            backupSiblingBytes: 0,
        });
        expect(mixedBudgets.destinationOutputBytes).toBe(499 * perPageBytes + widePageBytes);

        // S8: Mixed-size TIFF preflight uses the renderer's byte-based window splitter (1 x 7850x7850 + 24 x 6000x6000 @ 300 DPI).
        const mixedTiffSizes = [
            {widthPts: (7850 * 72) / 300, heightPts: (7850 * 72) / 300},
            ...Array.from({length: 24}, () => ({widthPts: (6000 * 72) / 300, heightPts: (6000 * 72) / 300})),
        ];
        const mixedTiffBudgets = estimateImageExportVolumeBudgets({
            pageCount: 25,
            renderDpi: 300,
            pageSizes: mixedTiffSizes,
            windowMaxPages: 25,
            multiPageTiff: true,
            backupSiblingBytes: 0,
        });
        const expectedFirstWindowEncoded = 7850 * 7850 * 4 + 7 * (6000 * 6000 * 4);
        expect(mixedTiffBudgets.encodedWindowBytes).toBeGreaterThanOrEqual(expectedFirstWindowEncoded);
        expect(mixedTiffBudgets.combiningWriterBytes).toBe(mixedTiffBudgets.encodedWindowBytes);
        expect(mixedTiffBudgets.retainedTiffPagesBytes).toBe(mixedTiffBudgets.encodedWindowBytes);

        // Shared volume (same dev 42n) with 18 GiB free must admit the 500-page US Letter PNG export.
        mocks.stat.mockImplementation(async () => ({
            isFile: () => false,
            size: 0,
            dev: 42n,
        }));
        const bsize = 4096;
        const eighteenGibBlocks = Math.floor((18 * gib) / bsize);
        mocks.statfs.mockImplementation(async () => ({
            bavail: eighteenGibBlocks,
            bsize,
        }));
        await expect(assertImageExportVolumeFreeSpace('/tmp/shared/scratch', '/tmp/shared/out', fullArrayBudgets)).resolves.toBeUndefined();

        // End-to-end check through exportPdfPagesAsImages: readExportPhysicalPageGeometrySummary must emit actual
        // 612x792 page sizes (never 792x792), admitting the 500-page Letter export on the 18 GiB shared volume.
        mocks.pdfPageCount = 500;
        mocks.pageWidthPts = 612;
        mocks.pageHeightPts = 792;
        const admittedSignal = new Error('500-page Letter PNG export admitted on 18 GiB volume');
        const defaultOpenJob = mocks.openPdfRasterJob.getMockImplementation()!;
        mocks.openPdfRasterJob.mockImplementationOnce(async (options: TViMockPdfRasterHost.IOpenPdfRasterJobOptions) => {
            const job = await defaultOpenJob(options);
            return {
                ...job,
                renderPage: async () => {
                    throw admittedSignal;
                },
            };
        });
        await expect(exportPdfPagesAsImages('/tmp/letter-500.pdf', join(tempDir, 'letter-500.png'))).rejects.toBe(admittedSignal);
    });

    it('reports strictly monotonic progress across multi-window adaptive TIFF exports and reserves 100% for final completion (S4)', async () => {
        mocks.pdfPageCount = 5;
        mocks.renderPageCount = 5;
        // Giant pages force splitPlannedPagesForRenderWindow to split 5 pages into 2 adaptive windows (4 + 1).
        mocks.pageWidthPts = 1_960;
        mocks.pageHeightPts = 1_960;
        mocks.tiffWorkerPath = join(tempDir, 'mock-tiff-worker.js');
        await writeFile(mocks.tiffWorkerPath, '');

        const updates: Array<{phase: string; processed: number; total: number; percent?: number}> = [];
        let publishedBefore100 = false;
        const outputPath = join(tempDir, 'adaptive-monotonic.tiff');

        const result = await exportPdfAsMultiPageTiff('/tmp/input.pdf', outputPath, {
            onProgress: (progress) => {
                updates.push({...progress});
            },
            beforePublish: () => {
                publishedBefore100 = updates.every((entry) => (entry.percent ?? 0) < 100);
            },
        });

        expect(result).toHaveLength(2);
        expect(publishedBefore100).toBe(true);
        expect(updates.length).toBeGreaterThanOrEqual(6);
        const percents = updates.map((entry) => entry.percent ?? 0);
        for (let index = 1; index < percents.length; index += 1) {
            expect(percents[index]!).toBeGreaterThanOrEqual(percents[index - 1]!);
        }
        expect(percents[0]).toBe(0);
        expect(percents.slice(0, -1).every((value) => value < 100)).toBe(true);
        expect(percents.at(-1)).toBe(100);
    });

    it('retains broker lease, managed scratch directory, and derived view stage on unproven renderer exit (S5)', async () => {
        const {PdfRasterHostError} = await import('@electron/pdf/pdfRasterHost');
        mocks.pdfPageCount = 1;
        mocks.renderPageCount = 1;
        mocks.pageSizeOverrides = {
            1: {
                widthPts: 200,
                heightPts: 200,
                xPoints: 0,
                yPoints: 0,
                mediaXPoints: 0,
                mediaYPoints: 0,
                mediaWidthPoints: 200,
                mediaHeightPoints: 200,
                cropXPoints: 20,
                cropYPoints: 20,
                cropWidthPoints: 100,
                cropHeightPoints: 100,
                renderBox: 'mediabox',
                rotation: 0,
                userUnit: 1,
            },
        };

        const trackedScratchDirs: string[] = [];
        let derivedViewStageDir = '';
        let derivedViewPdfPath = '';
        const defaultCreateDerivedView = mocks.createPdfDerivedView.getMockImplementation()!;
        mocks.createPdfDerivedView.mockImplementationOnce(async (options: TViMockPdfDerivedView.ICreatePdfDerivedViewOptions) => {
            // Simulate an already-proven page-ops worker inside the same managed scratch scope.
            realManagedScratch.recordManagedScratchTerminationProof(Promise.resolve(true));
            const view = await defaultCreateDerivedView(options);
            derivedViewStageDir = view.stageDir;
            derivedViewPdfPath = view.path;
            return view;
        });

        mocks.openPdfRasterJob.mockImplementationOnce(async (options: TViMockPdfRasterHost.IOpenPdfRasterJobOptions) => {
            const stagedDir = await mkdtemp(join(options.scratchRoot ?? tempDir, 'unproven-raster-'));
            const proof = Promise.withResolvers<boolean>();
            options.brokerRun?.onTerminationProof(proof.promise);
            options.derivedView?.trackConsumerTerminationProof(proof.promise);
            return {
                jobId: 'unproven-job',
                revisionId: 'unproven-rev',
                numPages: 1,
                rendererPid: 99999,
                rendererStartTime: 'unproven-start',
                engineIdentity: 'pdfjs-mock',
                stagedDir,
                sourceWitness: {dev: '1', ino: '1', size: '16', mtimeNs: '1'},
                renderPage: async () => {
                    throw Object.assign(new Error('Aborted during tile render'), {name: 'AbortError'});
                },
                getMetrics: () => ({
                    jobId: 'unproven-job',
                    rendererPid: 99999,
                    rendererStartTime: 'unproven-start',
                    engineIdentity: 'pdfjs-mock',
                    rangeRequests: 1,
                    aggregateReadBytes: 16,
                    uniqueReadBytes: 16,
                    pagesRendered: 0,
                    peakScratchReservedBytes: 1024,
                    peakRendererWorkingSetKb: 1024,
                    openDurationMs: 1,
                    closeDurationMs: 1,
                    terminationProven: false,
                }),
                close: async () => {
                    proof.resolve(false);
                    const detail = 'Hidden PDF raster renderer PID 99999 could not be proven exited';
                    throw markUnprovenNativeTermination(new PdfRasterHostError('close', 'TERMINATION_UNPROVEN', detail), detail);
                },
                cleanupStagedOutputs: async () => undefined,
            };
        });

        const err = await exportPdfPagesAsImages('/tmp/input.pdf', join(tempDir, 'unproven-exit.png'), {
            scratch: {
                using: (prefix, run) =>
                    realManagedScratch.usingManagedScratchScope(prefix, tempDir, async (scratchPath) => {
                        trackedScratchDirs.push(scratchPath);
                        return run(scratchPath);
                    }),
            },
        }).catch((error: unknown) => error);

        try {
            expect(getUnprovenNativeTerminationDetail(err)).toContain('PID 99999');
            // 1. Broker lease is retained while renderer termination is unproven.
            expect(mocks.broker!.getSnapshot().active).toBe(1);
            // 2. Managed scratch directories (outer + inner render window) are retained.
            expect(trackedScratchDirs.length).toBeGreaterThanOrEqual(2);
            for (const dir of trackedScratchDirs) {
                expect(existsSync(dir)).toBe(true);
            }
            // 3. Derived view stage directory and staged PDF are retained.
            expect(derivedViewStageDir).not.toBe('');
            expect(existsSync(derivedViewStageDir)).toBe(true);
            expect(existsSync(derivedViewPdfPath)).toBe(true);
        } finally {
            for (const dir of trackedScratchDirs) {
                await rm(dir, {recursive: true, force: true}).catch(() => undefined);
            }
        }
    });

    it('uses Wasm-only verified conversion for PDF PNG without JS fallback on short write, failure, or missing Wasm (S6)', async () => {
        const convertJsModule = await import('@electron/features/image-export/main/convertPpmToPngJs');
        const jsFallbackSpy = vi.spyOn(convertJsModule, 'convertRenderedPpmToPngJs');
        const workerSpy = vi.spyOn(workerTask, 'runResultWorkerTask');
        try {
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
            expect(jsFallbackSpy).not.toHaveBeenCalled();
            expect(workerSpy).not.toHaveBeenCalled();
            expect(existsSync(shortWriteTarget)).toBe(false);
            expect(mocks.broker!.getSnapshot()).toMatchObject({active: 0, queued: 0});

            // 2. Wasm conversion failure rejects directly without invoking JS fallback.
            mocks.hostConvertImage.mockRejectedValueOnce(new Error('Wasm PNG encode failed'));
            const failTarget = join(tempDir, 'pdf-png-wasm-fail.png');
            await expect(exportPdfPagesAsImages('/tmp/input.pdf', failTarget)).rejects.toThrow('Wasm PNG encode failed');
            expect(jsFallbackSpy).not.toHaveBeenCalled();
            expect(workerSpy).not.toHaveBeenCalled();
            expect(existsSync(failTarget)).toBe(false);

            // 3. Missing host Wasm rejects directly without falling back to JS PNG encoder.
            mocks.nativeImageCombinePath = null;
            const missingWasmTarget = join(tempDir, 'pdf-png-missing-wasm.png');
            await expect(exportPdfPagesAsImages('/tmp/input.pdf', missingWasmTarget)).rejects.toThrow(
                'Native PNG output service is unavailable for image export',
            );
            expect(jsFallbackSpy).not.toHaveBeenCalled();
            expect(workerSpy).not.toHaveBeenCalled();
            expect(existsSync(missingWasmTarget)).toBe(false);
        } finally {
            jsFallbackSpy.mockRestore();
            workerSpy.mockRestore();
        }
    });
});
