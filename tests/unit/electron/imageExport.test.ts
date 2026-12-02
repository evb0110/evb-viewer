import type * as TViMockOriginalModule from '@electron/pdf/nativeToolPaths';
import type * as TViMockJobBroker from '@electron/resources/jobBroker';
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
import {decode as decodePng} from 'fast-png';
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
    nativeImageCombinePath: null as string | null,
    pdfPageOpsPath: '/mock/evb_pdf_page_ops.wasm' as string | null,
    pdfimagesPath: undefined as string | undefined,
    popplerDataDir: undefined as string | undefined,
    popplerFontConfigDir: undefined as string | undefined,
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

vi.mock('@electron/pdf/nativeToolPaths', async (importOriginal) => ({
    ...(await importOriginal<typeof TViMockOriginalModule>()),
    getPdfNativeToolPaths: () => ({
        pdftoppm: '/mock/pdftoppm',
        pdfinfo: '/mock/pdfinfo',
        pdfimages: mocks.pdfimagesPath,
        popplerDataDir: mocks.popplerDataDir,
        popplerFontConfigDir: mocks.popplerFontConfigDir,
    }),
}));

// A flush matters only across a power cut, which no unit test can make. On a
// busy disk each one waits for the disk's whole journal, seconds at a time.
vi.mock('@electron/utils/fsyncPath', () => ({
    fsyncDirectory: async () => undefined,
    fsyncDirectorySync: () => undefined,
    fsyncFile: async () => undefined,
    fsyncFileSync: () => undefined,
}));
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
    resolveNativePdfImageCombinePath: () => mocks.nativeImageCombinePath,
}));
vi.mock('@electron/features/image-export/main/tryCombinePagesWithNativeTiffCombiner', async () => {
    const actual = await vi.importActual<typeof FsPromises>('fs/promises');
    return {
        tryCombinePagesWithNativeTiffCombiner: async (
            pagePaths: string[],
            outputPath: string,
            tempOutputPath: string,
            signal?: AbortSignal,
            _dpi?: number,
            _onTerminationProof?: unknown,
            _combineThreads?: number,
            cancelGroup?: string,
        ) => {
            if (!mocks.nativeTiffCombineEnabled) {
                return false;
            }

            mocks.nativeTiffCombinePageGroups.push([...pagePaths]);
            mocks.nativeTiffCombineCancelGroups.push(cancelGroup);
            if (mocks.nativeTiffCombineStopMidWrite) {
                await actual.writeFile(tempOutputPath, Buffer.from('partial-native-tiff'));
                return mocks.nativeTiffCombineStopMidWrite();
            }
            if (mocks.nativeTiffCombineBlock) {
                await new Promise<void>((resolve, reject) => {
                    const handleAbort = () => {
                        signal?.removeEventListener('abort', handleAbort);
                        reject(signal?.reason ?? new DOMException('TIFF combine canceled', 'AbortError'));
                    };
                    if (signal?.aborted) {
                        handleAbort();
                        return;
                    }
                    signal?.addEventListener('abort', handleAbort, {once: true});
                });
            }

            await actual.writeFile(outputPath, Buffer.from('mock-native-tiff'));
            return true;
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
const {IMAGE_EXPORT_MAX_NETPBM_READ_BYTES, resolveImageExportConcurrency} =
    await import('@electron/features/image-export/main/imageExportResourceLimits');
const {buildOutputPathWithSuffix} = await import('@electron/utils/boundedPathComponent');
const {resolveSuffixedOutputPathConflicts} = await import('@electron/features/image-export/main/imageExportPathPlanning');
const {combinePagesIntoMultiPageTiffLocal} = await import('@electron/features/image-export/main/combinePagesIntoMultiPageTiffLocal');
const {TiffCombineWorkerStartupError} = await import('@electron/features/image-export/main/tiffCombineWorkerStartupError');
const {JobBroker, resolveMainJobBrokerCapacity} = await import('@electron/resources/jobBroker');
const {buildMultiPageTiffOutputSuffixes} = await import('@pdf-core/imageExportFileName');

const UTIF = utifModule as typeof utifModule & ITiffEncoderModule;
const realPdfLib = await vi.importActual<typeof TPdfLib>('pdf-lib');
const realNativeTools = await vi.importActual<typeof TViMockOriginalModule>('@electron/pdf/nativeToolPaths');
const realQpdfWasm = await vi.importActual<typeof import('@electron/native-tools/qpdfWasmWorkerClient')>(
    '@electron/native-tools/qpdfWasmWorkerClient',
);
const realPageOpsWasm = await vi.importActual<typeof import('@node-runtime/pdfPageOpsWasmRunner')>('@node-runtime/pdfPageOpsWasmRunner');
const realPageOpsWorkerClient = await vi.importActual<typeof import('@electron/native-tools/pdfPageOpsWorkerClient')>(
    '@electron/native-tools/pdfPageOpsWorkerClient',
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

function resolveRealPdfToolPaths() {
    return realNativeTools.resolvePdfNativeToolPaths({
        isPackaged: true,
        nativeToolsBase: join(process.cwd(), 'resources'),
        platformArch: `${process.platform}-${process.arch}`,
    });
}

// macOS checks a freshly extracted executable and its libraries on their first
// launch. After `pnpm install` that took 3.5-7 s for these tools and pushed the
// real-PDF export case past its budget. Launch each once at collection, outside
// any test budget; a missing tool still fails that case, not the whole file.
const realPdfToolVersionFlags = {
    pdfinfo: '-v',
    pdftoppm: '-v',
} as const;
await Promise.allSettled([
    ...(Object.keys(realPdfToolVersionFlags) as Array<keyof typeof realPdfToolVersionFlags>).map(async (tool) =>
        runFile(resolveRealPdfToolPaths()[tool], [realPdfToolVersionFlags[tool]]),
    ),
    realQpdfWasm.runDesktopQpdfWasm(['--version']),
]);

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
        mocks.nativeImageCombinePath = null;
        mocks.pdfPageOpsPath = '/mock/evb_pdf_page_ops.wasm';
        mocks.pdfimagesPath = undefined;
        mocks.popplerDataDir = undefined;
        mocks.popplerFontConfigDir = undefined;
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
                            xPoints: 0,
                            yPoints: 0,
                            widthPoints,
                            heightPoints,
                            mediaXPoints: 0,
                            mediaYPoints: 0,
                            mediaWidthPoints: widthPoints,
                            mediaHeightPoints: heightPoints,
                            rotation: 0,
                            userUnit: 1,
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

            if (command === mocks.pdfimagesPath) {
                const firstPageArgIndex = args.indexOf('-f');
                const lastPageArgIndex = args.indexOf('-l');
                const firstPage = firstPageArgIndex >= 0 ? Number.parseInt(String(args[firstPageArgIndex + 1]), 10) : 1;
                const lastPage = lastPageArgIndex >= 0 ? Number.parseInt(String(args[lastPageArgIndex + 1]), 10) : mocks.pdfPageCount;

                return {
                    stdout: [
                        'page   num  type   width height color comp bpc  enc interp  object ID x-ppi y-ppi size ratio',
                        ...Array.from({length: lastPage - firstPage + 1}, (_, index) => {
                            const page = firstPage + index;
                            return `${String(page).padStart(4, ' ')}     0 image     100   100  rgb     3   8  image  no         1  0   ${mocks.sourceImageDpi}   ${mocks.sourceImageDpi} 1.0K 1.0%`;
                        }),
                    ].join('\n'),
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

        expect(mocks.runCommand).toHaveBeenCalledWith(
            '/mock/pdftoppm',
            expect.any(Array),
            expect.objectContaining({
                cancelGroup: 'tiff-export-1',
                timeoutMs: 180_000,
                commandLabel: 'pdftoppm(export-tiff)',
                signal: controller.signal,
            }),
        );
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
        const defaultRunCommand = mocks.runCommand.getMockImplementation();
        if (!defaultRunCommand) {
            throw new Error('Expected default command mock');
        }
        mocks.runCommand.mockImplementation(async (command: string, args: string[], options?: Record<string, unknown>) => {
            if (command === '/mock/pdftoppm') {
                const firstPageArgIndex = args.indexOf('-f');
                const firstPage = firstPageArgIndex >= 0 ? Number.parseInt(String(args[firstPageArgIndex + 1]), 10) : 1;
                if (firstPage > 1) {
                    const firstWindowPaths = mocks.tiffWorkerPageGroups[0] ?? [];
                    firstWindowReleasedBeforeSecondRender =
                        firstWindowPaths.length > 0 && firstWindowPaths.every((pagePath) => !existsSync(pagePath));
                }
            }
            return defaultRunCommand(command, args, options);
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
        const defaultRunCommand = mocks.runCommand.getMockImplementation();
        if (!defaultRunCommand) {
            throw new Error('Expected default command mock');
        }
        mocks.runCommand.mockImplementation(async (command: string, args: string[], options?: Record<string, unknown>) => {
            if (command === '/mock/pdftoppm' && Number(args[args.indexOf('-f') + 1]) > 1) {
                controller.abort();
            }
            return defaultRunCommand(command, args, options);
        });
        const outputPath = join(tempDir, 'canceled-after-first-part.tiff');

        await expect(exportPdfAsMultiPageTiff('/tmp/input.pdf', outputPath, {signal: controller.signal})).rejects.toThrow(
            'The operation was aborted',
        );

        expect(mocks.tiffWorkerPageGroups).toHaveLength(1);
        expect(readdirSync(tempDir)).toEqual(['mock-tiff-worker.js']);
    });

    it('renders every page at its source resolution instead of upscaling it', async () => {
        mocks.pdfimagesPath = '/mock/pdfimages';
        mocks.renderPageCount = 6;
        mocks.pdfPageCount = 6;

        const outputPath = join(tempDir, 'native-scale.png');

        await expect(exportPdfPagesAsImages('/tmp/input.pdf', outputPath)).resolves.toHaveLength(6);

        expect(mocks.renderedRasterSizes).toHaveLength(6);
        expect(mocks.renderedRasterSizes.every((size) => size.width === 2198 && size.height === 3350)).toBe(true);
    });

    it('probes the source resolution a bounded number of times regardless of render chunking', async () => {
        mocks.pdfimagesPath = '/mock/pdfimages';
        // Nine render chunks still reject probing once per chunk (budget: eight).
        mocks.renderPageCount = 45;
        mocks.pdfPageCount = 45;

        const outputPath = join(tempDir, 'sampled-probe.png');

        await expect(exportPdfPagesAsImages('/tmp/input.pdf', outputPath)).resolves.toHaveLength(45);

        const renderChunkCount = mocks.runCommand.mock.calls.filter(([command]) => command === '/mock/pdftoppm').length;
        expect(renderChunkCount).toBe(9);

        const probedPageCount = mocks.runCommand.mock.calls
            .filter(([command]) => command === '/mock/pdfimages')
            .reduce((total, call) => {
                const args = call[1];
                const firstPage = Number.parseInt(String(args[args.indexOf('-f') + 1]), 10);
                const lastPage = Number.parseInt(String(args[args.indexOf('-l') + 1]), 10);
                return total + (lastPage - firstPage + 1);
            }, 0);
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
        expect(mocks.runCommand).not.toHaveBeenCalledWith('/mock/pdftoppm', expect.any(Array), expect.anything());
    });

    it('refuses a PDF image export above the output-path budget before rendering', async () => {
        mocks.pdfPageCount = 100_001;
        const defaultRunCommand = mocks.runCommand.getMockImplementation();
        if (!defaultRunCommand) {
            throw new Error('Expected default command mock');
        }
        mocks.runCommand.mockImplementation(async (command: string, args: string[], options?: {onStdout?: (chunk: string) => void}) => {
            if (command === '/mock/pdftoppm') {
                throw new Error('PDF rendering must not start for an oversized output');
            }
            return defaultRunCommand(command, args, options);
        });

        const outputPath = join(tempDir, 'oversized-output-path-budget.png');

        await expect(exportPdfPagesAsImages('/tmp/input.pdf', outputPath)).rejects.toMatchObject({name: 'ImageExportOutputBudgetError'});
        expect(mocks.runCommand).not.toHaveBeenCalledWith('/mock/pdftoppm', expect.any(Array), expect.anything());
        expect(readdirSync(tempDir)).toEqual([]);
    });

    it('keeps an oversized page inside the PPM read limit instead of scaling it up past the limit', async () => {
        mocks.pdfimagesPath = '/mock/pdfimages';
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

        // Observe the planned DPI at the renderer boundary, then settle the
        // export before cleanup. Rendering and publishing 6,000 real files
        // adds no coverage of the streamed-metadata planning regression.
        const renderStopped = new Error('DPI planning observed');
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
                if (command === '/mock/pdftoppm') {
                    mocks.requestedRenderDpis.push(Number.parseFloat(String(args[args.indexOf('-r') + 1])));
                    throw renderStopped;
                }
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
        mocks.pdfimagesPath = '/mock/pdfimages';
        mocks.renderPageCount = 1;
        mocks.pdfPageCount = 1;
        const defaultRunCommand = mocks.runCommand.getMockImplementation();
        if (!defaultRunCommand) {
            throw new Error('Expected default command mock');
        }

        mocks.runCommand.mockImplementation(async (command: string, args: string[]) => {
            if (command === '/mock/pdfimages') {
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

    it.each(['/mock/evb_pdf_page_ops.wasm', '/mock/pdfimages'])(
        'fails a scoped export and keeps its pages while %s may still read them',
        async (probe) => {
            mocks.pdfimagesPath = '/mock/pdfimages';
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
                if (command === probe) {
                    const inputIndex = args.indexOf('--input');
                    probedPdfPath = inputIndex >= 0 ? args[inputIndex + 1]! : args.at(-1)!;
                    throw markUnprovenNativeTermination(new Error(`${probe} timed out`), `${probe} was not proven dead`);
                }
                return defaultRunCommand(command, args, options);
            });
            const outputPath = join(tempDir, 'scoped-probe.png');

            await expect(
                exportPdfPagesAsImages('/tmp/input.pdf', outputPath, {
                    pageNumbers: [2],
                    scratch: {using: (prefix, run) => realManagedScratch.usingManagedScratchScope(prefix, appTempRoot, run)},
                }),
            ).rejects.toThrow(`${probe} timed out`);

            await expect(readFile(probedPdfPath, 'utf8')).resolves.toBe('%PDF-1.7 subset');
            expect(existsSync(outputPath)).toBe(false);
        },
    );

    it('passes bundled Poppler runtime environment to export Poppler commands', async () => {
        mocks.pdfimagesPath = '/mock/pdfimages';
        mocks.popplerDataDir = '/mock/poppler/share/poppler';
        mocks.popplerFontConfigDir = '/mock/poppler/etc/fonts';
        mocks.renderPageCount = 1;
        mocks.pdfPageCount = 1;

        const outputPath = join(tempDir, 'poppler-env.png');
        await expect(exportPdfPagesAsImages('/tmp/input.pdf', outputPath)).resolves.toEqual([outputPath]);

        const expectedEnv = {
            POPPLER_DATADIR: '/mock/poppler/share/poppler',
            FONTCONFIG_PATH: '/mock/poppler/etc/fonts',
            FONTCONFIG_FILE: join(mocks.popplerFontConfigDir, 'fonts.conf'),
        };
        const pdfimagesCall = mocks.runCommand.mock.calls.find(([command]) => command === '/mock/pdfimages');
        expect(pdfimagesCall?.[2]).toMatchObject({env: expectedEnv});
        const pdftoppmCall = mocks.runCommand.mock.calls.find(([command]) => command === '/mock/pdftoppm');
        expect(pdftoppmCall?.[2]).toMatchObject({env: expectedEnv});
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

        const pdftoppmCall = mocks.runCommand.mock.calls.find(([command]) => command === '/mock/pdftoppm');
        expect(pdftoppmCall?.[1]).toContain('-jpeg');
        expect(pdftoppmCall?.[1]).not.toContain('-png');
        expect(pdftoppmCall?.[1]).not.toContain('-tiff');
        expect(await readFile(firstOutputPath, 'utf8')).toBe('page-1-jpg');
        expect(await readFile(secondOutputPath, 'utf8')).toBe('page-2-jpg');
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
        expect(mocks.runCommand.mock.calls.filter(([command]) => command === '/mock/pdftoppm')).toHaveLength(2);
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
        const render = mocks.runCommand.getMockImplementation()!;
        let renderedJobs = 0;
        mocks.runCommand.mockImplementation(async (command: string, args: string[], options?: {onStdout?: (chunk: string) => void}) => {
            const result = await render(command, args, options);
            if (command === '/mock/pdftoppm') {
                const color = renderedJobs++ === 0 ? [255, 0, 0] : [0, 0, 255];
                for (const page of [1, 2]) {
                    await writeFile(`${args.at(-1)}-${page}.ppm`, Buffer.concat([Buffer.from('P6\n1 1\n255\n'), Buffer.from(color)]));
                }
            }
            return result;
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
        const render = mocks.runCommand.getMockImplementation()!;
        mocks.runCommand.mockImplementation(async (command: string, args: string[], options?: {onStdout?: (chunk: string) => void}) => {
            const result = await render(command, args, options);
            if (command === '/mock/pdftoppm') {
                await rm(`${args.at(-1)}-2.ppm`);
            }
            return result;
        });
        const target = join(tempDir, 'incomplete.png');
        await expect(exportPdfPagesAsImages('/tmp/input.pdf', target)).rejects.toThrow(
            'PDF image export did not render every planned page',
        );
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
        const toolPaths = resolveRealPdfToolPaths();
        const pdfimages = join(dirname(toolPaths.pdfinfo), process.platform === 'win32' ? 'pdfimages.exe' : 'pdfimages');
        mocks.pdfimagesPath = '/mock/pdfimages';
        mocks.stat.mockImplementation(realFs.stat);
        mocks.rename.mockImplementation(realFs.rename);
        mocks.atomicReplace.mockImplementation(realAtomicReplace.atomicReplace);
        mocks.popplerDataDir = toolPaths.popplerDataDir;
        mocks.popplerFontConfigDir = toolPaths.popplerFontConfigDir;
        const commands: Record<string, string> = {
            '/mock/pdfinfo': toolPaths.pdfinfo,
            '/mock/pdftoppm': toolPaths.pdftoppm,
            '/mock/pdfimages': pdfimages,
        };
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
                if (command === mocks.pdfPageOpsPath) {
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
        const toolPaths = resolveRealPdfToolPaths();
        mocks.stat.mockImplementation(realFs.stat);
        mocks.rename.mockImplementation(realFs.rename);
        mocks.makeSiblingTempPath.mockImplementation(realAtomicReplace.makeSiblingTempPath);
        mocks.atomicReplace.mockImplementation(realAtomicReplace.atomicReplace);
        mocks.popplerDataDir = toolPaths.popplerDataDir;
        mocks.popplerFontConfigDir = toolPaths.popplerFontConfigDir;
        const commands: Record<string, string> = {
            '/mock/pdfinfo': toolPaths.pdfinfo,
            '/mock/pdftoppm': toolPaths.pdftoppm,
        };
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
                if (command === mocks.pdfPageOpsPath) {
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
    });

    it('exports TIFF page images when the target extension is TIF', async () => {
        mocks.renderPageCount = 1;
        mocks.pdfPageCount = 1;

        const outputPath = join(tempDir, 'exported.tif');

        await expect(exportPdfPagesAsImages('/tmp/input.pdf', outputPath)).resolves.toEqual([outputPath]);

        const pdftoppmCall = mocks.runCommand.mock.calls.find(([command]) => command === '/mock/pdftoppm');
        expect(pdftoppmCall?.[1]).toContain('-tiff');
        expect(pdftoppmCall?.[1]).not.toContain('-png');
        expect(pdftoppmCall?.[1]).not.toContain('-jpeg');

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

        const pdftoppmCall = mocks.runCommand.mock.calls.find(([command]) => command === '/mock/pdftoppm');
        expect(pdftoppmCall?.[1]).not.toContain('-png');
        expectSinglePixelPng(new Uint8Array(await readFile(outputPath)), [1, 0, 0]);
    });

    it('writes fallback PNG density before the first image data chunk', async () => {
        mocks.renderPageCount = 1;
        mocks.pdfPageCount = 1;

        const outputPath = join(tempDir, 'density.png');

        await expect(exportPdfPagesAsImages('/tmp/input.pdf', outputPath)).resolves.toEqual([outputPath]);

        const bytes = new Uint8Array(await readFile(outputPath));
        const chunkTypes = pngChunkTypes(bytes);
        expect(chunkTypes.indexOf('pHYs')).toBeGreaterThan(0);
        expect(chunkTypes.indexOf('pHYs')).toBeLessThan(chunkTypes.indexOf('IDAT'));
        expect(readImageDpi(bytes, '.png')).toBe(300);
        expectSinglePixelPng(bytes, [1, 0, 0]);
    });

    it('uses native PPM-to-PNG encoding when the Rust image combiner is available', async () => {
        mocks.renderPageCount = 1;
        mocks.pdfPageCount = 1;
        mocks.nativeImageCombinePath = '/native/evb-pdf-image-combine';

        const outputPath = join(tempDir, 'exported.png');

        await expect(exportPdfPagesAsImages('/tmp/input.pdf', outputPath)).resolves.toEqual([outputPath]);

        expect(mocks.runCommand).toHaveBeenCalledWith(
            '/native/evb-pdf-image-combine',
            [
                '--format',
                'png',
                '--dpi',
                '300',
                '--output',
                expect.stringMatching(/page-1\.png$/u),
                '--',
                expect.stringMatching(/page-1\.ppm$/u),
            ],
            expect.objectContaining({commandLabel: 'evb-pdf-image-combine(ppm-to-png)'}),
        );
        expect(await readFile(outputPath, 'utf8')).toBe('native-png');
    });

    it('does not replace an unproven native PNG writer with JavaScript output', async () => {
        mocks.renderPageCount = 1;
        mocks.pdfPageCount = 1;
        mocks.nativeImageCombinePath = '/native/evb-pdf-image-combine';
        const defaultRunCommand = mocks.runCommand.getMockImplementation();
        if (!defaultRunCommand) {
            throw new Error('Expected default command mock');
        }
        mocks.runCommand.mockImplementation(async (command: string, args: string[], options?: unknown) => {
            if (command !== mocks.nativeImageCombinePath) {
                return defaultRunCommand(command, args, options);
            }
            const outputPath = args[args.indexOf('--output') + 1];
            if (typeof outputPath !== 'string') {
                throw new Error('Expected native image combiner output path');
            }
            // The encoder timed out and its tree was not proven dead, so it
            // may still be writing the PNG the JavaScript encoder would reuse.
            await writeFile(outputPath, 'late-native-png');
            throw markUnprovenNativeTermination(
                new Error('evb-pdf-image-combine(ppm-to-png) timed out'),
                'evb-pdf-image-combine(ppm-to-png) process tree was not proven dead',
            );
        });

        const outputPath = join(tempDir, 'unproven.png');

        await expect(exportPdfPagesAsImages('/tmp/input.pdf', outputPath)).rejects.toThrow('timed out');
        expect(existsSync(outputPath)).toBe(false);
        const retained = mocks.managedScratchDirs.filter(({path}) => existsSync(path));
        expect(retained).not.toHaveLength(0);
        const files = (await Promise.all(retained.map(({path}) => readdir(path)))).flat();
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
        mocks.nativeImageCombinePath = '/native/evb-pdf-image-combine';
        const input = join(tempDir, 'native-owned.ppm');
        const output = join(tempDir, 'native-owned.png');
        const original = Buffer.concat([Buffer.from('P6\n1 1\n255\n'), Buffer.from([17, 33, 55])]);
        await writeFile(input, original);
        const failure = Object.assign(new Error(name), {name});
        mocks.runCommand.mockImplementationOnce(async () => {
            await writeFile(output, 'native partial output');
            throw failure;
        });
        await expect(convertRenderedPpmToImage(input, 'png', new AbortController().signal, 'group-only')).rejects.toBe(failure);
        expect(await readFile(input)).toEqual(original);
        expect(await readFile(output, 'utf8')).toBe('native partial output');
    });

    it('falls back to JavaScript PNG encoding after a native encoder failure that was proven dead', async () => {
        mocks.renderPageCount = 1;
        mocks.pdfPageCount = 1;
        mocks.nativeImageCombinePath = '/native/evb-pdf-image-combine';
        const defaultRunCommand = mocks.runCommand.getMockImplementation();
        if (!defaultRunCommand) {
            throw new Error('Expected default command mock');
        }
        mocks.runCommand.mockImplementation(async (command: string, args: string[], options?: unknown) => {
            if (command !== mocks.nativeImageCombinePath) {
                return defaultRunCommand(command, args, options);
            }
            throw new Error('evb-pdf-image-combine(ppm-to-png) exited with status 1');
        });

        const outputPath = join(tempDir, 'proven-failure.png');

        await expect(exportPdfPagesAsImages('/tmp/input.pdf', outputPath)).resolves.toEqual([outputPath]);
        expectSinglePixelPng(new Uint8Array(await readFile(outputPath)), [1, 0, 0]);
    });

    it('rejects oversized rendered PPM fallback output before reading it into memory', async () => {
        mocks.renderPageCount = 1;
        mocks.pdfPageCount = 1;
        mocks.stat.mockImplementation(async (path: string) => ({
            isFile: () => true,
            size: path.endsWith('.ppm') ? 193 * 1024 * 1024 : 1024,
        }));

        const outputPath = join(tempDir, 'oversized.png');

        await expect(exportPdfPagesAsImages('/tmp/input.pdf', outputPath)).rejects.toThrow(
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
        const defaultRunCommand = mocks.runCommand.getMockImplementation();
        if (!defaultRunCommand) {
            throw new Error('Expected default command mock');
        }

        mocks.runCommand.mockImplementation(async (command: string, args: string[]) => {
            if (command !== '/mock/pdftoppm') {
                return defaultRunCommand(command, args);
            }

            const prefix = args[args.length - 1];
            if (typeof prefix !== 'string') {
                throw new Error('Expected pdftoppm output prefix');
            }
            await writeFile(`${prefix}-1.ppm`, Buffer.concat([Buffer.from('P6\n1 1\n255\n'), Buffer.from([1, 0, 0])]));
            controller.abort();
            return {
                stdout: '',
                stderr: '',
                exitCode: 0,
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
        const blockerDone = originalBrokerRun(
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

        const outputPath = join(tempDir, 'leased.tiff');
        try {
            const exportPromise = exportPdfAsMultiPageTiff('/tmp/input.pdf', outputPath, {cancelGroup: 'tiff-lease-test'});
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
            expect(mocks.nativeTiffCombineCancelGroups).toEqual(['tiff-startup-fallback-test']);
            expect(mocks.broker.getSnapshot().active).toBe(0);
        } finally {
            workerSpy.mockRestore();
        }
    });

    it('forwards cancelGroup to local native fallback when the TIFF combine worker is missing', async () => {
        mocks.nativeTiffCombineEnabled = true;
        const outputPath = join(tempDir, 'missing-worker-fallback.tiff');
        await expect(exportPdfAsMultiPageTiff('/tmp/input.pdf', outputPath, {cancelGroup: 'tiff-missing-worker-group'})).resolves.toEqual([
            outputPath,
        ]);
        expect(mocks.nativeTiffCombineCancelGroups).toEqual(['tiff-missing-worker-group']);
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

    it('bounds native PPM-to-PNG conversion concurrency to 1 on 2-core / 4 GiB broker capacity and scales on high-tier capacity', async () => {
        const gib = 1024 ** 3;
        mocks.renderPageCount = 4;
        mocks.pdfPageCount = 4;
        mocks.nativeImageCombinePath = '/native/evb-pdf-image-combine';
        const defaultRunCommand = mocks.runCommand.getMockImplementation()!;

        const measurePeakConcurrency = async (
            capacity: ReturnType<typeof resolveMainJobBrokerCapacity>,
            waitForConcurrentSiblings: number,
        ) => {
            mocks.broker = new JobBroker(capacity);
            let active = 0;
            let peak = 0;
            const barrier = Promise.withResolvers<void>();
            mocks.runCommand.mockImplementation(async (command: string, args: string[], options?: unknown) => {
                if (command !== mocks.nativeImageCombinePath) {
                    return defaultRunCommand(command, args, options);
                }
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
                    return await defaultRunCommand(command, args, options);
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
        mocks.nativeImageCombinePath = '/native/evb-pdf-image-combine';
        // Concurrency = 2 so pages 1 & 2 start concurrently while pages 3 & 4 remain queued.
        mocks.broker = new JobBroker({
            cpuTokens: 3,
            estimatedResidentBytes: 6 * 1024 ** 3,
            nativeProcesses: 2,
            ioWeight: 4,
        });

        const defaultRunCommand = mocks.runCommand.getMockImplementation()!;
        const startedInputs: string[] = [];
        const page2Started = Promise.withResolvers<void>();
        let page2SettledBeforeReject = false;

        mocks.runCommand.mockImplementation(async (command: string, args: string[], options?: {signal?: AbortSignal}) => {
            if (command !== mocks.nativeImageCombinePath) {
                return defaultRunCommand(command, args, options);
            }
            const inputPath = args.at(-1)!;
            startedInputs.push(basename(inputPath));
            if (inputPath.endsWith('page-1.ppm')) {
                await page2Started.promise;
                throw Object.assign(new Error('page 1 build mismatch'), {name: 'NativeToolBuildMismatchError'});
            }
            // Page 2 stays active until aborted by page 1's failure, then ends with unproven termination.
            page2Started.resolve();
            await new Promise<void>((resolve) => {
                if (options?.signal?.aborted) {
                    resolve();
                    return;
                }
                options?.signal?.addEventListener('abort', () => resolve(), {once: true});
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
});
