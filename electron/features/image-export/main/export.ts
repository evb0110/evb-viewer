import {existsSync} from 'fs';
import {te} from '@electron/te';
import {copyFile, mkdtemp, mkdir, open, rename, rm, stat, unlink} from 'fs/promises';
import {basename, dirname, join} from 'path';
import {fileURLToPath} from 'url';
import type {ResourceLimits} from 'worker_threads';
import {sortBy, uniq} from 'es-toolkit/array';
import {clamp} from 'es-toolkit/math';
import {createAbortError} from '@contracts/isAbortError';
import {PDF_RASTER_LIMIT_PRESETS, type IPdfRasterBox, type TPdfRasterQuarterRotation} from '@contracts/pdfRasterJob';
import {isErrnoException, isRecord} from '@contracts/runtimeGuards';
import type {TImageExportProgressPhase} from '@contracts/imageExportPlatformFeature';
import {computePnmByteLength} from '@ocr-core/ppmRaster';
import {getPdfPageCount} from '@electron/pdf/pdfPageCount';
import {createPdfPageSizeStore, type IPdfPageSize, type IPdfPageSizeStore} from '@electron/pdf/pdfPageSizes';
import {createPdfDerivedView, PdfDerivedViewError, type IPdfDerivedView} from '@electron/pdf/pdfDerivedView';
import {
    PDF_RASTER_DEFAULT_MAX_SCRATCH_BYTES,
    PdfRasterHostError,
    estimatePdfRasterPageResources,
    openPdfRasterJob,
    resolvePdfRasterOpenLimits,
    type IPdfRasterJob,
    type IPdfRasterPageComplexity,
} from '@electron/pdf/pdfRasterHost';
import {fsyncFile, fsyncDirectory} from '@electron/utils/fsyncPath';
import {runQpdfCommand} from '@electron/features/page-ops/publicNative';
import {resolveNativePageOpsPath} from '@electron/features/page-ops/public/nativePageOpsPath';
import {createPdfJobDecryptScope, detectSourceDpiDetails, runWithOwnedDecryptScope} from '@electron/pdf/sourceDpiDetection';
import {getAppTempDir} from '@electron/utils/appTempDir';
import {isReservedTempPath} from '@electron/utils/pathValidator';
import {runNativeToolCommand} from '@electron/native-tools/runNativeToolCommand';
import {tryGetHostResourceProfileSnapshot} from '@electron/resources/hostResourceProfile';
import {chainJobBrokerRunContext, mainJobBroker, type IJobBrokerRunContext} from '@electron/resources/jobBroker';
import {
    resolvePdfImageCombineResidentBytes,
    resolvePdfImageCombineThreads,
    runWithAdmittedExecutionTimeout,
} from '@electron/native-tools/pdfImageCombineBudget';
import {createLogger} from '@electron/utils/createLogger';
import {measureElectronPerfAsync} from '@electron/utils/measureElectronPerfAsync';
import {
    combinePagesIntoMultiPageTiffLocal,
    readTiffPageDescriptors,
} from '@electron/features/image-export/main/combinePagesIntoMultiPageTiffLocal';
import {assertReadableRenderedPpmFile, convertRenderedPpmToPngJs} from '@electron/features/image-export/main/convertPpmToPngJs';
import {resolveUnpackedWorkerPath, runResultWorkerTask} from '@electron/utils/workerTask';
import {WORKER_BUNDLES_BY_ID} from '@electron-worker-bundles/electronWorkerBundles.js';
import {atomicReplace, makeSiblingTempPath, moveFileToMissingPath} from '@electron/utils/atomicReplace';
import {copyFileAtomic} from '@electron/file-access/documentFileWriteAtomic';
import {
    runPdfImageCombineHostConvertImageInWorker,
    tryResolvePdfImageCombineHostWasmPath,
    type THostConvertImageFormat,
} from '@node-runtime/pdfImageCombineHostWasmRunner';
import {getErrorMessage} from '@electron/utils/error';
import {isAbortError} from '@electron/utils/abort';
import {getUnprovenNativeTerminationDetail} from '@electron/utils/nativeTerminationProof';
import {
    captureManagedScratchTerminationProofSink,
    recordManagedScratchBackup,
    recordManagedScratchComplete,
    recordManagedScratchPaths,
    recordManagedScratchPublish,
    settlePublishedTarget,
    type TManagedScratchPrefix,
    usingManagedScratchScope,
} from '@electron/utils/managedScratchTemp';
import {readFileIdentity, type IFileIdentity} from '@electron/utils/fileIdentity';
import {
    IMAGE_EXPORT_MAX_PAGE_FILE_BYTES,
    IMAGE_EXPORT_MAX_STAGED_BYTES,
    addStagedImageFileBytes,
    assertImageExportOutputPathBudget,
    assertImageExportVolumeFreeSpace,
    type IExportPageSize,
    estimateImageExportVolumeBudgets,
    resolveImageExportConcurrency,
    splitPlannedPagesForRenderWindow,
    validateRenderedImagePageFiles,
} from '@electron/features/image-export/main/imageExportResourceLimits';
import {resolveOutputPathConflict, type IStagedImageFile} from '@electron/features/image-export/main/imageExportPathPlanning';
import {assertExportRenderDimensionsWithinLimit, resolveExportRenderDpi, selectDpiProbePages} from '@pdf-core/imageExportResolution';
import {
    normalizePdfPageRotation,
    normalizePdfUserUnit,
    resolvePdfPhysicalPageSize,
    resolvePdfRasterDimensions,
    scalePdfSourceDpiForUserUnit,
} from '@pdf-core/popplerPageGeometry';
import {splitTiffPageDescriptorsForClassicLimit} from '@pdf-core/tiffEncoding';
import UTIF from 'utif';
import {canUseLocalTiffCombineFallback} from '@electron/features/image-export/main/canUseLocalTiffCombineFallback';
import {TiffCombineWorkerStartupError} from '@electron/features/image-export/main/tiffCombineWorkerStartupError';
import {
    IMAGE_EXPORT_FORMATS,
    buildMultiPageTiffOutputSuffixes,
    resolveImageExportFormat,
    type TImageExportFormat,
} from '@pdf-core/imageExportFileName';
export {getPdfPageCount} from '@electron/pdf/pdfPageCount';
export type {TImageExportFormat} from '@pdf-core/imageExportFileName';
interface IRenderedPageFile {
    page: number;
    path: string;
}
interface IExportPdfOptions {
    cancelGroup?: string;
    pageNumbers?: number[];
    signal?: AbortSignal;
    beforePublish?: () => Promise<void> | void;
    onProgress?: (progress: IImageExportProgressUpdate) => void;
    scratch?: {using<T>(prefix: TManagedScratchPrefix, run: (scratchPath: string) => Promise<T>): Promise<T>};
}
interface IImageExportProgressUpdate {
    phase: TImageExportProgressPhase;
    processed: number;
    total: number;
    percent?: number;
}
interface IExportPageRange {
    firstPage: number;
    lastPage: number;
}
const logger = createLogger('image-export');
function logImageExportMessage(level: 'debug' | 'error' | 'info' | 'warn', message: string) {
    if (level === 'error') {
        logger.error(message, {code: 'MAIN_IMAGE_EXPORT_FAILED'});
        return;
    }
    logger[level](message);
}
const __dirname = dirname(fileURLToPath(import.meta.url));
const IMAGE_EXPORT_RENDER_TIMEOUT_MS = 3 * 60 * 1000;
const QPDF_TIMEOUT_MS = 2 * 60 * 1000;
const DEFAULT_RENDER_DPI = 300;
const PDF_EXPORT_JPEG_QUALITY = 75;
const BOX_EQUALITY_EPSILON = 1e-4;
const PDF_DERIVED_VIEW_REMOVE_CROP_MIN_MEMORY_BYTES = 128 * 1024 * 1024;
const PDF_EXPORT_PPM_CONVERT_MAX_CONCURRENCY = 12;
const PDF_EXPORT_RENDER_CHUNK_PAGES = 25;
const PDF_EXPORT_PNG_RENDER_CHUNK_PAGES = 5;
const TIFF_COMBINE_WORKER_TIMEOUT_MS = 10 * 60 * 1000;
const TIFF_COMBINE_WORKER_FILENAME = WORKER_BUNDLES_BY_ID['image-export-tiff'].fileName;
const TIFF_COMBINE_WORKER_RESOURCE_LIMITS: ResourceLimits = {
    maxOldGenerationSizeMb: 384,
    maxYoungGenerationSizeMb: 64,
    stackSizeMb: 8,
};
const PPM_TO_PNG_WORKER_RESOURCE_LIMITS: ResourceLimits = {
    maxOldGenerationSizeMb: 512,
    maxYoungGenerationSizeMb: 64,
    stackSizeMb: 8,
};
const TIFF_COMBINE_LOCAL_FALLBACK_MAX_PAGES = 2;
const TIFF_COMBINE_LOCAL_FALLBACK_MAX_TOTAL_BYTES = 16 * 1024 * 1024;

interface IConvertPpmOptions {
    outputPath?: string;
    jpegQuality?: number;
    pageNumber?: number;
}

export function resolvePdfExportPpmConvertConcurrency() {
    const capacity = mainJobBroker.getSnapshot().capacity;
    return resolveImageExportConcurrency({
        capacity,
        hostProfile: tryGetHostResourceProfileSnapshot(),
        perTaskResidentBytes: resolvePdfImageCombineResidentBytes(capacity),
        perTaskIoWeight: 1,
        maxConcurrency: PDF_EXPORT_PPM_CONVERT_MAX_CONCURRENCY,
    });
}
export function validateImageExportPath(filePath: string, format = resolveImageExportFormat(filePath)) {
    if (isReservedTempPath(filePath)) {
        throw new Error('Invalid file path: cannot save into reserved application directory');
    }
    const extensions = IMAGE_EXPORT_FORMATS[format].extensions;
    if (!extensions.some((extension) => filePath.toLowerCase().endsWith(extension))) {
        throw new Error(te('errors.browser.imageExtensionMismatch', {extensions: extensions.join(', ')}));
    }
    return filePath;
}

function resolveImageExportHostCombineWasmPath() {
    return tryResolvePdfImageCombineHostWasmPath({
        currentDir: __dirname,
        isPackaged: __dirname.includes('app.asar'),
    });
}

const PNG_SIGNATURE_BYTES = new Uint8Array([0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a]);
const PNG_IEND_CHUNK_BYTES = new Uint8Array([0x00, 0x00, 0x00, 0x00, 0x49, 0x45, 0x4e, 0x44, 0xae, 0x42, 0x60, 0x82]);

function hasExactBytes(actual: Uint8Array, expected: Uint8Array, offset = 0): boolean {
    if (offset < 0 || offset + expected.length > actual.length) {
        return false;
    }
    for (let index = 0; index < expected.length; index += 1) {
        if (actual[offset + index] !== expected[index]) {
            return false;
        }
    }
    return true;
}

async function verifyConvertedImageOutputFile(
    outputPath: string,
    format: TImageExportFormat,
    pageNumber?: number,
    expectedBytesWritten?: number,
) {
    const fileStat = await stat(outputPath);
    if (!fileStat.isFile() || fileStat.size <= 0) {
        throw new Error(`Image export encoder produced an invalid output file: ${outputPath}`);
    }
    if (fileStat.size > IMAGE_EXPORT_MAX_PAGE_FILE_BYTES) {
        throw new RangeError(
            pageNumber === undefined
                ? 'Rendered page exceeds the 512 MiB file limit'
                : `Rendered page ${pageNumber} exceeds the 512 MiB file limit`,
        );
    }
    const handle = await open(outputPath, 'r');
    try {
        const handleStat = await handle.stat();
        const actualSize = handleStat.size;
        if (actualSize <= 0) {
            throw new Error(`Image export encoder produced an empty output file: ${outputPath}`);
        }
        if (
            typeof expectedBytesWritten === 'number' &&
            Number.isSafeInteger(expectedBytesWritten) &&
            expectedBytesWritten > 0 &&
            actualSize !== expectedBytesWritten
        ) {
            throw new Error(
                `Image export encoder short write on ${outputPath}: expected ${expectedBytesWritten} bytes, found ${actualSize} bytes`,
            );
        }
        if (format === 'png') {
            if (actualSize < 33) {
                throw new Error(`Image export encoder produced a truncated PNG file: ${outputPath}`);
            }
            const head = new Uint8Array(8);
            const tail = new Uint8Array(12);
            const headRead = await handle.read(head, 0, 8, 0);
            const tailRead = await handle.read(tail, 0, 12, actualSize - 12);
            if (
                headRead.bytesRead !== 8 ||
                tailRead.bytesRead !== 12 ||
                !hasExactBytes(head, PNG_SIGNATURE_BYTES) ||
                !hasExactBytes(tail, PNG_IEND_CHUNK_BYTES)
            ) {
                throw new Error(`Image export encoder produced a malformed PNG file: ${outputPath}`);
            }
        } else if (format === 'jpeg') {
            if (actualSize < 4) {
                throw new Error(`Image export encoder produced a truncated JPEG file: ${outputPath}`);
            }
            const head = new Uint8Array(2);
            const tail = new Uint8Array(2);
            const headRead = await handle.read(head, 0, 2, 0);
            const tailRead = await handle.read(tail, 0, 2, actualSize - 2);
            if (
                headRead.bytesRead !== 2 ||
                tailRead.bytesRead !== 2 ||
                head[0] !== 0xff ||
                head[1] !== 0xd8 ||
                tail[0] !== 0xff ||
                tail[1] !== 0xd9
            ) {
                throw new Error(`Image export encoder produced a malformed JPEG file: ${outputPath}`);
            }
        } else {
            if (actualSize < 16) {
                throw new Error(`Image export encoder produced a truncated TIFF file: ${outputPath}`);
            }
            const head = new Uint8Array(8);
            const headRead = await handle.read(head, 0, 8, 0);
            if (headRead.bytesRead !== 8) {
                throw new Error(`Image export encoder produced a malformed TIFF file: ${outputPath}`);
            }
            const littleEndian = head[0] === 0x49 && head[1] === 0x49 && head[2] === 0x2a && head[3] === 0x00;
            const bigEndian = head[0] === 0x4d && head[1] === 0x4d && head[2] === 0x00 && head[3] === 0x2a;
            if (!littleEndian && !bigEndian) {
                throw new Error(`Image export encoder produced a malformed TIFF header: ${outputPath}`);
            }
            const view = new DataView(head.buffer, head.byteOffset, head.byteLength);
            const ifdOffset = view.getUint32(4, littleEndian);
            if (ifdOffset < 8 || ifdOffset + 6 > actualSize) {
                throw new Error(`Image export encoder produced a truncated TIFF IFD: ${outputPath}`);
            }
        }
    } finally {
        await handle.close();
    }
}

async function runHostWasmConvertImage(
    wasmPath: string,
    format: THostConvertImageFormat,
    sourcePath: string,
    outputPath: string,
    dpi: number,
    signal?: AbortSignal,
    cancelGroup?: string,
    brokerRun?: IJobBrokerRunContext,
    jpegQuality?: number,
): Promise<number | undefined> {
    throwIfAborted(signal);
    const executeConvert = (activeBrokerRun: IJobBrokerRunContext) =>
        runWithAdmittedExecutionTimeout(
            {
                timeoutMs: IMAGE_EXPORT_RENDER_TIMEOUT_MS,
                label: `evb-pdf-image-combine-host(ppm-to-${format})`,
                signal,
            },
            async (executionSignal) => {
                const result = await runPdfImageCombineHostConvertImageInWorker({
                    wasmPath,
                    format,
                    inputPath: sourcePath,
                    outputPath,
                    dpi: Math.max(1, Math.round(dpi)),
                    ...(jpegQuality === undefined ? {} : {jpegQuality}),
                    signal: executionSignal,
                    onTerminationProof: activeBrokerRun.onTerminationProof,
                });
                return result?.bytesWritten;
            },
        );
    const scratchProofSink = captureManagedScratchTerminationProofSink();
    const runTrackedConvert = async (targetBrokerRun: IJobBrokerRunContext) => {
        const convertProofs: Promise<boolean>[] = [];
        const trackedRun = chainJobBrokerRunContext(targetBrokerRun, (proof) => {
            convertProofs.push(proof);
        });
        try {
            return await executeConvert(trackedRun);
        } catch (error) {
            if (getUnprovenNativeTerminationDetail(error) !== undefined) {
                for (const proof of convertProofs) {
                    scratchProofSink?.(proof);
                }
            }
            throw error;
        }
    };
    const activeBrokerRun = brokerRun && brokerRun.broker.isActive(brokerRun.lease) ? brokerRun : undefined;
    if (activeBrokerRun) {
        return runTrackedConvert(activeBrokerRun);
    }
    return mainJobBroker.run(
        {
            ownerId: cancelGroup ?? `pdf-ppm-to-${format}`,
            kind: 'pdf-image-combine-convert',
            priority: 'user',
            resources: {
                cpuTokens: 1,
                estimatedResidentBytes: resolvePdfImageCombineResidentBytes(mainJobBroker.getSnapshot().capacity),
                nativeProcesses: 0,
                ioWeight: 1,
            },
            ...(signal ? {signal} : {}),
        },
        (leafBrokerRun) => runTrackedConvert(leafBrokerRun),
    );
}

async function tryConvertRenderedPpmToPngHostWasm(
    sourcePath: string,
    pngPath: string,
    signal?: AbortSignal,
    cancelGroup?: string,
    dpi = DEFAULT_RENDER_DPI,
    brokerRun?: IJobBrokerRunContext,
    pageNumber?: number,
) {
    const wasmPath = resolveImageExportHostCombineWasmPath();
    if (!wasmPath) {
        return false;
    }

    try {
        const bytesWritten = await runHostWasmConvertImage(wasmPath, 'png', sourcePath, pngPath, dpi, signal, cancelGroup, brokerRun);
        await verifyConvertedImageOutputFile(pngPath, 'png', pageNumber, bytesWritten);
        await unlink(sourcePath).catch(() => undefined);
        return true;
    } catch (error) {
        // A worker not proven dead may still write pngPath or read sourcePath, so
        // the fallback must not start beside it. The scratch owner keeps both.
        rethrowIfAbortedOrUnproven(error, signal);
        if (error instanceof RangeError) {
            await rm(pngPath, {force: true}).catch(() => undefined);
            throw error;
        }
        if (error instanceof Error && error.name === 'NativeToolBuildMismatchError') {
            throw error;
        }
        logger.debug('Host WASM PPM-to-PNG conversion failed, falling back to JS encoder', {error: getErrorMessage(error)});
        await rm(pngPath, {force: true}).catch(() => undefined);
        return false;
    }
}

const PPM_TO_PNG_FALLBACK_MIN_RESIDENT_BYTES = 128 * 1024 * 1024;
// JS fast-png encoding + grayscale scan + pHYs rewrite + worker V8 overhead peaks around 5-6x raw PPM size.
const PPM_TO_PNG_FALLBACK_BUFFER_MULTIPLIER = 6;

function resolvePpmToPngFallbackResidentBytes(sourceBytes: number) {
    const capacityBytes = mainJobBroker.getSnapshot().capacity.estimatedResidentBytes;
    const peakBytes = Math.max(PPM_TO_PNG_FALLBACK_MIN_RESIDENT_BYTES, sourceBytes * PPM_TO_PNG_FALLBACK_BUFFER_MULTIPLIER);
    return Math.min(peakBytes, capacityBytes);
}

async function runPpmToPngFallbackInWorker(workerPath: string, sourcePath: string, pngPath: string, dpi: number, signal?: AbortSignal) {
    // JS-only worker spawns no native children; omitting createCancelMessage lets
    // runResultWorkerTask await worker.terminate() directly without marking the
    // abort as an unproven native termination.
    await runResultWorkerTask<undefined>({
        workerPath,
        workerData: {
            task: 'ppm-to-png',
            sourcePath,
            pngPath,
            dpi,
        },
        invalidPayloadMessage: 'PPM-to-PNG fallback worker returned an invalid payload',
        createStartError: (message) => new TiffCombineWorkerStartupError(`PPM-to-PNG fallback worker failed to start: ${message}`),
        createStartupError: (message) =>
            new TiffCombineWorkerStartupError(`PPM-to-PNG fallback worker failed before becoming ready: ${message}`),
        createStartupExitError: (code) =>
            new TiffCombineWorkerStartupError(`PPM-to-PNG fallback worker exited during startup with code ${code}`),
        createWorkerExitError: (code) => new Error(`PPM-to-PNG fallback worker exited with code ${code}`),
        decodeResult: (data: unknown) => (data === undefined ? undefined : null),
        invalidResultMessage: 'PPM-to-PNG fallback worker returned an invalid result',
        resourceLimits: PPM_TO_PNG_WORKER_RESOURCE_LIMITS,
        ...(signal ? {signal} : {}),
        timeoutMs: IMAGE_EXPORT_RENDER_TIMEOUT_MS,
    });
}

async function convertRenderedPpmToPng(
    sourcePath: string,
    signal?: AbortSignal,
    cancelGroup?: string,
    dpi = DEFAULT_RENDER_DPI,
    brokerRun?: IJobBrokerRunContext,
    convertOptions?: IConvertPpmOptions,
) {
    const pngPath = convertOptions?.outputPath ?? sourcePath.replace(/\.ppm$/i, '.png');
    if (await tryConvertRenderedPpmToPngHostWasm(sourcePath, pngPath, signal, cancelGroup, dpi, brokerRun, convertOptions?.pageNumber)) {
        return pngPath;
    }

    throwIfAborted(signal);
    const sourceSizeBytes = await assertReadableRenderedPpmFile(sourcePath);
    throwIfAborted(signal);

    const runFallback = async () => {
        const workerPath = resolveTiffCombineWorkerPath();
        if (existsSync(workerPath)) {
            try {
                await runPpmToPngFallbackInWorker(workerPath, sourcePath, pngPath, dpi, signal);
                throwIfAborted(signal);
                await verifyConvertedImageOutputFile(pngPath, 'png', convertOptions?.pageNumber);
                return pngPath;
            } catch (error) {
                await rm(pngPath, {force: true}).catch(() => undefined);
                if (!(error instanceof TiffCombineWorkerStartupError) || signal?.aborted || isAbortError(error)) {
                    throw error;
                }
                logger.warn('PPM-to-PNG fallback worker unavailable, encoding on current thread', {error: error.message});
            }
        }

        try {
            const writtenPath = await convertRenderedPpmToPngJs(sourcePath, pngPath, dpi, signal);
            await verifyConvertedImageOutputFile(writtenPath, 'png', convertOptions?.pageNumber);
            return writtenPath;
        } catch (error) {
            await rm(pngPath, {force: true}).catch(() => undefined);
            throw error;
        }
    };

    if (brokerRun) {
        return runFallback();
    }

    return mainJobBroker.run(
        {
            ownerId: cancelGroup ?? 'pdf-ppm-to-png-fallback',
            kind: 'pdf-ppm-to-png-fallback',
            priority: 'user',
            resources: {
                cpuTokens: 1,
                estimatedResidentBytes: resolvePpmToPngFallbackResidentBytes(sourceSizeBytes),
                nativeProcesses: 0,
                ioWeight: 1,
            },
            ...(signal ? {signal} : {}),
        },
        runFallback,
    );
}

async function convertRenderedPpmToImageHostWasm(
    sourcePath: string,
    format: TImageExportFormat,
    signal?: AbortSignal,
    cancelGroup?: string,
    dpi = DEFAULT_RENDER_DPI,
    brokerRun?: IJobBrokerRunContext,
    convertOptions?: IConvertPpmOptions,
) {
    const outputPath =
        convertOptions?.outputPath ?? sourcePath.replace(/\.ppm$/i, format === 'png' ? '.png' : format === 'jpeg' ? '.jpg' : '.tif');
    const wasmPath = resolveImageExportHostCombineWasmPath();
    if (!wasmPath) {
        throw new Error(`Native ${format.toUpperCase()} output service is unavailable for image export`);
    }
    try {
        const hostFormat: THostConvertImageFormat = format === 'tiff' ? 'tiff-single' : format === 'jpeg' ? 'jpeg' : 'png';
        const bytesWritten = await runHostWasmConvertImage(
            wasmPath,
            hostFormat,
            sourcePath,
            outputPath,
            dpi,
            signal,
            cancelGroup,
            brokerRun,
            format === 'jpeg' ? convertOptions?.jpegQuality : undefined,
        );
        await verifyConvertedImageOutputFile(outputPath, format, convertOptions?.pageNumber, bytesWritten);
        await unlink(sourcePath).catch(() => undefined);
        return outputPath;
    } catch (error) {
        if (getUnprovenNativeTerminationDetail(error) === undefined) {
            await rm(outputPath, {force: true}).catch(() => undefined);
        }
        throw error;
    }
}

export async function convertRenderedPpmToImage(
    sourcePath: string,
    format: TImageExportFormat,
    signal?: AbortSignal,
    cancelGroup?: string,
    dpi = DEFAULT_RENDER_DPI,
    brokerRun?: IJobBrokerRunContext,
    convertOptions?: IConvertPpmOptions,
) {
    if (format === 'png') {
        return convertRenderedPpmToPng(sourcePath, signal, cancelGroup, dpi, brokerRun, convertOptions);
    }
    return convertRenderedPpmToImageHostWasm(sourcePath, format, signal, cancelGroup, dpi, brokerRun, convertOptions);
}

// The target is a recorded stage, which promotion flushes before it replaces anything.
async function moveFile(sourcePath: string, targetPath: string) {
    try {
        await rename(sourcePath, targetPath);
    } catch (error) {
        if (!isErrnoException(error) || error.code !== 'EXDEV') {
            throw error;
        }
        await copyFile(sourcePath, targetPath);
        await unlink(sourcePath);
    }
}

// One publication, as the scratch record names it, so the rollback and the
// startup recovery settle it the same way.
interface IStagedFilePublication {
    targetPath: string;
    reservedKey: string;
    backupPath: string | null;
    original: IFileIdentity | null;
    published: IFileIdentity | null;
}

export interface IStagedFilePublicationLedger {
    promotedFiles: IStagedFilePublication[];
    // Normalized target paths currently reserved by promotedFiles in this ledger.
    reservedTargetPaths: Set<string>;
    // Where backups and publications are recorded, so a crash can roll them back.
    scratchPath: string | null;
}

export function createStagedFilePublicationLedger(scratchPath: string | null = null): IStagedFilePublicationLedger {
    return {
        promotedFiles: [],
        reservedTargetPaths: new Set<string>(),
        scratchPath,
    };
}

function resolveAndTrackOutputPathConflict(file: IStagedImageFile, targetPaths: Set<string>) {
    for (let attempt = 0; attempt < 16; attempt += 1) {
        let addedKey: string | null = null;
        const trackedPaths = new Proxy(targetPaths, {
            get(target, property) {
                if (property === 'add') {
                    return (value: string) => {
                        if (!target.has(value)) {
                            addedKey = value;
                            target.add(value);
                        }
                        return target;
                    };
                }
                const member: unknown = Reflect.get(target, property, target);
                return typeof member === 'function' ? member.bind(target) : member;
            },
        });
        const targetPath = resolveOutputPathConflict(file, trackedPaths);
        if (addedKey !== null) {
            return {
                targetPath,
                reservedKey: addedKey,
            };
        }
        if (file.allowOverwrite) {
            throw new Error(`Duplicate image export target: ${targetPath}`);
        }
    }
    throw new Error(`Duplicate image export target: ${file.targetPath}`);
}

// A settled publication leaves the ledger; one that fails stays in it and in
// the scratch record, which the managed scratch owner then keeps for the next start.
// An incomplete rollback's error: its message tells a person what became of the replaced files.
export const IMAGE_EXPORT_ROLLBACK_ERROR_NAME = 'ImageExportRollbackError';

export async function rollbackStagedFilePublications(ledger: IStagedFilePublicationLedger) {
    const rollbackFailures: Error[] = [];
    const outcomes = new Set<string>();
    const unresolvedReversed: IStagedFilePublication[] = [];
    for (let index = ledger.promotedFiles.length - 1; index >= 0; index -= 1) {
        const promotedFile = ledger.promotedFiles[index]!;
        const {targetPath, backupPath} = promotedFile;
        try {
            const keptPath = await settlePublishedTarget(targetPath, backupPath, promotedFile.original, promotedFile.published);
            if (keptPath) {
                rollbackFailures.push(new Error(`${targetPath} changed during the export`));
                outcomes.add(
                    te('errors.export.originalKept', {
                        file: basename(targetPath),
                        kept: basename(keptPath),
                    }),
                );
            }
        } catch (error) {
            unresolvedReversed.push(promotedFile);
            rollbackFailures.push(
                new Error(
                    backupPath ? `Failed to restore ${targetPath} from ${backupPath}` : `Failed to remove partially promoted ${targetPath}`,
                    {cause: error},
                ),
            );
            outcomes.add(te('errors.export.restoredOnNextStart'));
        }
    }
    ledger.promotedFiles.length = 0;
    ledger.reservedTargetPaths.clear();
    for (let index = unresolvedReversed.length - 1; index >= 0; index -= 1) {
        const unresolved = unresolvedReversed[index]!;
        ledger.promotedFiles.push(unresolved);
        ledger.reservedTargetPaths.add(unresolved.reservedKey);
    }
    if (rollbackFailures.length > 0) {
        throw Object.assign(new AggregateError(rollbackFailures, [...outcomes].join(' ')), {name: IMAGE_EXPORT_ROLLBACK_ERROR_NAME});
    }
}

export async function commitStagedFilePublications(ledger: IStagedFilePublicationLedger) {
    // Written after the last publication and before any backup is removed.
    await recordManagedScratchComplete(ledger.scratchPath);
    await Promise.all(
        ledger.promotedFiles
            .flatMap((file) => file.backupPath ?? [])
            .map((backupPath) => rm(backupPath, {force: true}).catch(() => undefined)),
    );
    ledger.promotedFiles.length = 0;
    ledger.reservedTargetPaths.clear();
}

// A shared ledger collects this batch for its owner to commit or roll back. A
// scratch path, or none, commits the batch here, inside its rollback boundary.
export async function promoteStagedFiles(
    stagedFiles: IStagedImageFile[],
    signal?: AbortSignal,
    publication: IStagedFilePublicationLedger | string | null = null,
) {
    const sharedLedger = typeof publication === 'string' ? null : publication;
    const batchLedger = createStagedFilePublicationLedger(typeof publication === 'string' ? publication : publication?.scratchPath);
    const {scratchPath} = batchLedger;
    const targetPaths = sharedLedger ? sharedLedger.reservedTargetPaths : batchLedger.reservedTargetPaths;
    const batchAddedReservedKeys: string[] = [];
    const staleReservedKeys: string[] = [];
    try {
        const backupTemporaryPaths: string[] = [];
        for (const file of stagedFiles) {
            const {targetPath, reservedKey} = resolveAndTrackOutputPathConflict(file, targetPaths);
            if (sharedLedger) {
                batchAddedReservedKeys.push(reservedKey);
            }
            const original = file.allowOverwrite ? await readFileIdentity(targetPath) : null;
            const published = await readFileIdentity(file.stagedPath);
            if (!published) {
                throw new Error(`Image export staged output is missing for ${file.targetPath}`);
            }
            const backupPath = original ? makeSiblingTempPath(targetPath) : null;
            batchLedger.promotedFiles.push({
                targetPath,
                reservedKey,
                backupPath,
                original,
                published,
            });
            if (backupPath && original) {
                backupTemporaryPaths.push(makeSiblingTempPath(backupPath));
                await recordManagedScratchBackup(scratchPath, backupPath, targetPath, original);
            }
            await recordManagedScratchPublish(scratchPath, targetPath, published);
        }
        // One fsync makes the whole batch's record durable before any file of it
        // is copied or replaced; recovery settles a recorded file that was not replaced yet.
        await recordManagedScratchPaths(scratchPath, backupTemporaryPaths);
        let backupTemporaryIndex = 0;
        for (const [index, promotedFile] of batchLedger.promotedFiles.entries()) {
            throwIfAborted(signal);
            if (promotedFile.backupPath) {
                await copyFileAtomic(promotedFile.targetPath, promotedFile.backupPath, {
                    durable: true,
                    temporaryPath: backupTemporaryPaths[backupTemporaryIndex++]!,
                });
            }
            const file = stagedFiles[index]!;
            if (!file.allowOverwrite) {
                await fsyncFile(file.stagedPath);
            }
            for (;;) {
                throwIfAborted(signal);
                try {
                    await (file.allowOverwrite ? atomicReplace : moveFileToMissingPath)(file.stagedPath, promotedFile.targetPath);
                    if (!file.allowOverwrite) {
                        await fsyncDirectory(dirname(promotedFile.targetPath));
                    }
                    break;
                } catch (error) {
                    if (file.allowOverwrite || !isErrnoException(error) || error.code !== 'EEXIST') {
                        throw error;
                    }
                    if (sharedLedger) {
                        staleReservedKeys.push(promotedFile.reservedKey);
                    }
                    const replacement = resolveAndTrackOutputPathConflict(file, targetPaths);
                    promotedFile.targetPath = replacement.targetPath;
                    promotedFile.reservedKey = replacement.reservedKey;
                    if (sharedLedger) {
                        batchAddedReservedKeys.push(replacement.reservedKey);
                    }
                    // Record and flush the replacement candidate before installing it.
                    await recordManagedScratchPublish(scratchPath, promotedFile.targetPath, promotedFile.published!);
                    await recordManagedScratchPaths(scratchPath, []);
                }
            }
        }
        throwIfAborted(signal);
        const publishedPaths = batchLedger.promotedFiles.map((file) => file.targetPath);
        if (sharedLedger) {
            for (const staleKey of staleReservedKeys) {
                sharedLedger.reservedTargetPaths.delete(staleKey);
            }
            for (const promotedFile of batchLedger.promotedFiles) {
                sharedLedger.promotedFiles.push(promotedFile);
            }
        } else {
            await commitStagedFilePublications(batchLedger);
        }
        return publishedPaths;
    } catch (error) {
        if (sharedLedger) {
            for (const reservedKey of batchAddedReservedKeys) {
                sharedLedger.reservedTargetPaths.delete(reservedKey);
            }
        }
        await Promise.all(stagedFiles.map((stagedFile) => rm(stagedFile.stagedPath, {force: true}).catch(() => undefined)));
        await rollbackStagedFilePublications(batchLedger).catch((rollbackError: unknown) => {
            throw new AggregateError([error, rollbackError], getErrorMessage(error));
        });
        throw error;
    }
}

function throwIfAborted(signal?: AbortSignal) {
    if (signal?.aborted) {
        throw createAbortError();
    }
}

function createExportPageSizeStore(pdfPath: string, tempDir: string, signal?: AbortSignal, cancelGroup?: string): IPdfPageSizeStore {
    const pdfPageOpsBinary = resolveNativePageOpsPath();
    if (!pdfPageOpsBinary) {
        throw new Error('evb-pdf-page-ops is unavailable for PDF image export');
    }
    return createPdfPageSizeStore(pdfPath, {
        pdfPageOpsBinary,
        tempDir,
        nativeMetadataOnly: true,
        ...(signal ? {signal} : {}),
        ...(cancelGroup ? {cancelGroup} : {}),
        log: logImageExportMessage,
        runCommand: runNativeToolCommand,
    });
}

async function readExportPhysicalPageGeometrySummary(
    pageSizeStore: IPdfPageSizeStore,
    probePages: readonly number[],
    signal?: AbortSignal,
) {
    const probePageSet = new Set(probePages);
    const probeUserUnitByPage = new Map<number, number>();
    const pageSizes: IExportPageSize[] = [];

    await pageSizeStore.forEachChunk((chunk) => {
        throwIfAborted(signal);
        for (const page of chunk.pages) {
            const box = hasFinitePositiveBox(page.xPoints, page.yPoints, page.widthPoints, page.heightPoints)
                ? resolvePlannedExportRasterBox(page)
                : {widthPoints: page.widthPoints, heightPoints: page.heightPoints};
            const physical = resolvePdfPhysicalPageSize({
                widthPoints: box.widthPoints,
                heightPoints: box.heightPoints,
                rotation: page.rotation,
                userUnit: page.userUnit,
            });
            if (
                Number.isFinite(physical.widthPts) &&
                physical.widthPts > 0 &&
                Number.isFinite(physical.heightPts) &&
                physical.heightPts > 0
            ) {
                pageSizes.push({
                    widthPts: physical.widthPts,
                    heightPts: physical.heightPts,
                });
            }
            if (probePageSet.has(page.pageNumber)) {
                probeUserUnitByPage.set(page.pageNumber, physical.userUnit);
            }
        }
    });

    return {
        pageSizes,
        probeUserUnitByPage,
    };
}

interface IProbedPageComplexity {
    largestImagesDecodedBytes: readonly [number, number];
    hasTransparencyGroup: boolean;
    inventoryComplete: boolean;
}

function insertTopTwoDecodedBytes(current: readonly [number, number], candidate: number): [number, number] {
    if (!Number.isFinite(candidate) || candidate <= 0) {
        return [current[0], current[1]];
    }
    if (candidate >= current[0]) {
        return [candidate, current[0]];
    }
    if (candidate > current[1]) {
        return [current[0], candidate];
    }
    return [current[0], current[1]];
}

function collectInspectScanCleanupPageComplexity(stdout: string, target: Map<number, IProbedPageComplexity>) {
    let parsed: unknown;
    try {
        parsed = JSON.parse(stdout);
    } catch {
        return;
    }
    if (!isRecord(parsed) || !Array.isArray(parsed.pages)) {
        return;
    }
    for (const page of parsed.pages) {
        if (
            !isRecord(page) ||
            typeof page.pageNumber !== 'number' ||
            !Number.isSafeInteger(page.pageNumber) ||
            page.pageNumber < 1 ||
            !Array.isArray(page.rasterUses) ||
            typeof page.rasterInventoryComplete !== 'boolean'
        ) {
            continue;
        }
        let topTwo: [number, number] = [0, 0];
        let hasSmaskUse = false;
        for (const use of page.rasterUses) {
            if (!isRecord(use)) {
                continue;
            }
            if (use.kind === 'smask') {
                hasSmaskUse = true;
            }
            const widthPx = use.widthPx;
            const heightPx = use.heightPx;
            if (
                typeof widthPx === 'number' &&
                Number.isSafeInteger(widthPx) &&
                widthPx > 0 &&
                typeof heightPx === 'number' &&
                Number.isSafeInteger(heightPx) &&
                heightPx > 0
            ) {
                topTwo = insertTopTwoDecodedBytes(topTwo, widthPx * heightPx * 4);
            }
        }
        const incompleteReason = typeof page.rasterInventoryIncompleteReason === 'string' ? page.rasterInventoryIncompleteReason : '';
        const explicitTransparencyGroup = typeof page.hasTransparencyGroup === 'boolean' ? page.hasTransparencyGroup : undefined;
        // When I1 explicitly reports page transparency-group presence, honor it
        // (alongside any observed soft-mask use or smask/transparency reason);
        // otherwise remain conservative (true) while still propagating the actual
        // inventoryComplete flag and both largest decoded image sizes.
        const hasTransparencyGroup =
            explicitTransparencyGroup === undefined
                ? true
                : explicitTransparencyGroup || hasSmaskUse || /smask|transparen/iu.test(incompleteReason);
        target.set(page.pageNumber, {
            largestImagesDecodedBytes: topTwo,
            hasTransparencyGroup,
            inventoryComplete: page.rasterInventoryComplete,
        });
    }
}

async function detectExportRenderDpi(
    pdfPath: string,
    pageSizeStore: IPdfPageSizeStore,
    pageCount: number,
    stageDir: string,
    sourceWitness: IFileIdentity | null,
    signal?: AbortSignal,
    cancelGroup?: string,
) {
    // A cancelled probe also falls back once its reader stops: the source outlives both readers.
    const fallBack =
        <T>(value: T) =>
        (error: unknown) => {
            if (
                signal?.aborted ||
                isAbortError(error) ||
                getUnprovenNativeTerminationDetail(error) !== undefined ||
                (error instanceof PdfDerivedViewError && error.code === 'SOURCE_REPLACED')
            ) {
                throw error;
            }
            logger.debug('Export probe failed', {error: getErrorMessage(error)});
            return value;
        };
    const probePages = selectDpiProbePages(pageCount);
    const probedComplexityByPage = new Map<number, IProbedPageComplexity>();
    const observingRunCommand: typeof runNativeToolCommand = async (command, args, commandOptions) => {
        const result = await runNativeToolCommand(command, args, commandOptions);
        if (args[0] === 'inspect-scan-cleanup-pdf' && !args.includes('--close-session')) {
            collectInspectScanCleanupPageComplexity(result.stdout, probedComplexityByPage);
        }
        return result;
    };
    const decryptScope = createPdfJobDecryptScope({
        sourcePath: pdfPath,
        ...(sourceWitness === null ? {} : {sourceWitness}),
        scratchRoot: stageDir,
        ownerId: cancelGroup ?? 'pdf-image-export-dpi',
        log: logImageExportMessage,
    });
    const [geometrySummary, sourceDpiDetails] = await runWithOwnedDecryptScope(
        decryptScope,
        async () => {
            const [geometryResult, dpiResult] = await Promise.allSettled([
                readExportPhysicalPageGeometrySummary(pageSizeStore, probePages, signal).catch(
                    fallBack({
                        pageSizes: [] as IExportPageSize[],
                        probeUserUnitByPage: new Map<number, number>(),
                    }),
                ),
                detectSourceDpiDetails(pdfPath, logImageExportMessage, signal, probePages, undefined, observingRunCommand, undefined, {
                    decryptScope,
                }).catch(fallBack(null)),
            ]);
            const rejectedReasons = [
                ...(geometryResult.status === 'rejected' ? [geometryResult.reason] : []),
                ...(dpiResult.status === 'rejected' ? [dpiResult.reason] : []),
            ];
            if (rejectedReasons.length > 0) {
                const unproven = rejectedReasons.find((reason) => getUnprovenNativeTerminationDetail(reason) !== undefined);
                if (unproven !== undefined) {
                    throw unproven;
                }
                const replaced = rejectedReasons.find(
                    (reason) => reason instanceof PdfDerivedViewError && reason.code === 'SOURCE_REPLACED',
                );
                if (replaced !== undefined) {
                    throw replaced;
                }
                throw rejectedReasons[0];
            }
            return [
                (geometryResult as PromiseFulfilledResult<{pageSizes: IExportPageSize[]; probeUserUnitByPage: Map<number, number>}>).value,
                (dpiResult as PromiseFulfilledResult<Awaited<ReturnType<typeof detectSourceDpiDetails>> | null>).value,
            ] as const;
        },
        'Export decrypt derived view disposal reported unproven termination',
    );
    throwIfAborted(signal);

    let physicalSourceDpi: number | null = null;
    if (sourceDpiDetails !== null) {
        let maxPageDpi = 0;
        for (const pageNumber of probePages) {
            const raster = await sourceDpiDetails.getPageRaster(pageNumber);
            if (raster !== undefined) {
                if (Number.isFinite(raster.dpi) && raster.dpi > 0) {
                    maxPageDpi = Math.max(
                        maxPageDpi,
                        scalePdfSourceDpiForUserUnit(raster.dpi, geometrySummary.probeUserUnitByPage.get(pageNumber)),
                    );
                }
                const decodedBytes = raster.width * raster.height * 4;
                if (
                    !probedComplexityByPage.has(pageNumber) &&
                    Number.isSafeInteger(raster.width) &&
                    raster.width > 0 &&
                    Number.isSafeInteger(raster.height) &&
                    raster.height > 0 &&
                    Number.isFinite(decodedBytes) &&
                    decodedBytes > 0
                ) {
                    probedComplexityByPage.set(pageNumber, {
                        largestImagesDecodedBytes: [decodedBytes, 0],
                        hasTransparencyGroup: true,
                        inventoryComplete: false,
                    });
                }
            }
        }
        physicalSourceDpi = maxPageDpi > 0 ? maxPageDpi : sourceDpiDetails.documentDpi;
    }

    return {
        renderDpi: resolveExportRenderDpi(physicalSourceDpi, geometrySummary.pageSizes),
        pageSizes: geometrySummary.pageSizes,
        probedComplexityByPage,
    };
}

function rethrowIfAbortedOrUnproven(error: unknown, signal?: AbortSignal) {
    if (signal?.aborted || isAbortError(error) || getUnprovenNativeTerminationDetail(error) !== undefined) {
        throw error;
    }
}

function nativeCancelOptions(signal?: AbortSignal, cancelGroup?: string) {
    return {
        ...(signal ? {signal} : {}),
        ...(cancelGroup ? {cancelGroup} : {}),
    };
}

function hasFinitePositiveBox(
    x: number | undefined,
    y: number | undefined,
    width: number | undefined,
    height: number | undefined,
): boolean {
    return (
        typeof x === 'number' &&
        typeof y === 'number' &&
        typeof width === 'number' &&
        typeof height === 'number' &&
        Number.isFinite(x) &&
        Number.isFinite(y) &&
        Number.isFinite(width) &&
        Number.isFinite(height) &&
        width > 0 &&
        height > 0
    );
}

interface IPlannedExportRasterPage {
    pageNumber: number;
    box: IPdfRasterBox;
    rotation: TPdfRasterQuarterRotation;
    userUnit: number;
    widthPx: number;
    heightPx: number;
    pnmBytes: number;
    needsRemoveCrop: boolean;
    complexity?: IPdfRasterPageComplexity;
}

function resolvePlannedExportRasterBox(pageSize: IPdfPageSize): IPdfRasterBox {
    const hasMediaBox = hasFinitePositiveBox(
        pageSize.mediaXPoints,
        pageSize.mediaYPoints,
        pageSize.mediaWidthPoints,
        pageSize.mediaHeightPoints,
    );
    if (pageSize.renderBox === 'mediabox' && hasMediaBox) {
        return {
            xPoints: pageSize.mediaXPoints!,
            yPoints: pageSize.mediaYPoints!,
            widthPoints: pageSize.mediaWidthPoints!,
            heightPoints: pageSize.mediaHeightPoints!,
        };
    }
    if (hasMediaBox) {
        const mx0 = pageSize.mediaXPoints!;
        const my0 = pageSize.mediaYPoints!;
        const mx1 = mx0 + pageSize.mediaWidthPoints!;
        const my1 = my0 + pageSize.mediaHeightPoints!;
        const cx0 = Math.max(mx0, pageSize.xPoints);
        const cy0 = Math.max(my0, pageSize.yPoints);
        const cx1 = Math.min(mx1, pageSize.xPoints + pageSize.widthPoints);
        const cy1 = Math.min(my1, pageSize.yPoints + pageSize.heightPoints);
        if (cx1 <= cx0 + BOX_EQUALITY_EPSILON || cy1 <= cy0 + BOX_EQUALITY_EPSILON) {
            return {
                xPoints: mx0,
                yPoints: my0,
                widthPoints: pageSize.mediaWidthPoints!,
                heightPoints: pageSize.mediaHeightPoints!,
            };
        }
        return {
            xPoints: cx0,
            yPoints: cy0,
            widthPoints: cx1 - cx0,
            heightPoints: cy1 - cy0,
        };
    }
    return {
        xPoints: pageSize.xPoints,
        yPoints: pageSize.yPoints,
        widthPoints: pageSize.widthPoints,
        heightPoints: pageSize.heightPoints,
    };
}

function planExportRasterPage(
    pageSize: IPdfPageSize,
    renderDpi: number,
    probedComplexityByPage?: ReadonlyMap<number, IProbedPageComplexity>,
): IPlannedExportRasterPage {
    if (!hasFinitePositiveBox(pageSize.xPoints, pageSize.yPoints, pageSize.widthPoints, pageSize.heightPoints)) {
        throw new Error(`PDF image export is missing valid page dimensions for page ${pageSize.pageNumber}`);
    }
    const rotation = normalizePdfPageRotation(pageSize.rotation);
    const userUnit = normalizePdfUserUnit(pageSize.userUnit);
    const hasMediaBox = hasFinitePositiveBox(
        pageSize.mediaXPoints,
        pageSize.mediaYPoints,
        pageSize.mediaWidthPoints,
        pageSize.mediaHeightPoints,
    );
    const hasCropBox = hasFinitePositiveBox(
        pageSize.cropXPoints,
        pageSize.cropYPoints,
        pageSize.cropWidthPoints,
        pageSize.cropHeightPoints,
    );

    const box = resolvePlannedExportRasterBox(pageSize);

    let needsRemoveCrop = false;
    if (hasCropBox) {
        let cropX0 = pageSize.cropXPoints!;
        let cropY0 = pageSize.cropYPoints!;
        let cropX1 = cropX0 + pageSize.cropWidthPoints!;
        let cropY1 = cropY0 + pageSize.cropHeightPoints!;
        let cropIntersectsMedia = true;
        if (hasMediaBox) {
            cropX0 = Math.max(cropX0, pageSize.mediaXPoints!);
            cropY0 = Math.max(cropY0, pageSize.mediaYPoints!);
            cropX1 = Math.min(cropX1, pageSize.mediaXPoints! + pageSize.mediaWidthPoints!);
            cropY1 = Math.min(cropY1, pageSize.mediaYPoints! + pageSize.mediaHeightPoints!);
            cropIntersectsMedia = cropX1 > cropX0 + BOX_EQUALITY_EPSILON && cropY1 > cropY0 + BOX_EQUALITY_EPSILON;
        }
        if (cropIntersectsMedia) {
            const reqX0 = box.xPoints;
            const reqY0 = box.yPoints;
            const reqX1 = reqX0 + box.widthPoints;
            const reqY1 = reqY0 + box.heightPoints;
            if (
                reqX0 < cropX0 - BOX_EQUALITY_EPSILON ||
                reqY0 < cropY0 - BOX_EQUALITY_EPSILON ||
                reqX1 > cropX1 + BOX_EQUALITY_EPSILON ||
                reqY1 > cropY1 + BOX_EQUALITY_EPSILON
            ) {
                needsRemoveCrop = true;
            }
        }
    }

    const dimensions = resolvePdfRasterDimensions(
        {
            widthPoints: box.widthPoints,
            heightPoints: box.heightPoints,
            rotation,
            userUnit,
        },
        renderDpi,
    );
    const preset = PDF_RASTER_LIMIT_PRESETS.imageExport;
    assertExportRenderDimensionsWithinLimit(
        dimensions.widthPx,
        dimensions.heightPx,
        pageSize.pageNumber,
        preset.maxDimensionPx,
        preset.maxPixels,
    );
    const pnmBytes = computePnmByteLength(dimensions.widthPx, dimensions.heightPx, 3).totalBytes;
    const probedComplexity = probedComplexityByPage?.get(pageSize.pageNumber);
    const complexity: IPdfRasterPageComplexity | undefined =
        probedComplexity === undefined
            ? undefined
            : {
                  pagePixels: dimensions.widthPx * dimensions.heightPx,
                  hasTransparencyGroup: probedComplexity.hasTransparencyGroup,
                  inventoryComplete: probedComplexity.inventoryComplete,
                  largestImagesDecodedBytes: probedComplexity.largestImagesDecodedBytes,
              };

    return {
        pageNumber: pageSize.pageNumber,
        box,
        rotation,
        userUnit,
        widthPx: dimensions.widthPx,
        heightPx: dimensions.heightPx,
        pnmBytes,
        needsRemoveCrop,
        ...(complexity === undefined ? {} : {complexity}),
    };
}

async function readAndPlanExportWindowPages(
    pageSizeStore: IPdfPageSizeStore,
    pageRange: IExportPageRange,
    renderDpi: number,
    probedComplexityByPage: ReadonlyMap<number, IProbedPageComplexity> | undefined,
    signal?: AbortSignal,
): Promise<IPlannedExportRasterPage[]> {
    const expectedCount = pageRange.lastPage - pageRange.firstPage + 1;
    let windowPageSizes: IPdfPageSize[];
    try {
        windowPageSizes = await pageSizeStore.readRange(pageRange.firstPage, pageRange.lastPage + 1);
    } catch (error) {
        rethrowIfAbortedOrUnproven(error, signal);
        throw new Error('PDF image export is missing page dimensions', {cause: error});
    }
    if (windowPageSizes.length !== expectedCount) {
        throw new Error('PDF image export is missing page dimensions');
    }
    return windowPageSizes.map((pageSize) => planExportRasterPage(pageSize, renderDpi, probedComplexityByPage));
}

async function readExistingTargetBytes(targetPath: string): Promise<number> {
    try {
        const existing = await stat(targetPath);
        return existing.isFile() && existing.size > 0 ? existing.size : 0;
    } catch {
        return 0;
    }
}

function emitExportProgress(options: IExportPdfOptions, progress: IImageExportProgressUpdate) {
    const total = Math.max(1, Math.trunc(progress.total));
    const processed = clamp(Math.trunc(progress.processed), 0, total);
    options.onProgress?.({
        phase: progress.phase,
        processed,
        total,
        percent: clamp(progress.percent ?? (processed / total) * 100, 0, 100),
    });
}

function usingExportScratch<T>(options: IExportPdfOptions, prefix: TManagedScratchPrefix, run: (scratchPath: string) => Promise<T>) {
    return options.scratch?.using ? options.scratch.using(prefix, run) : usingManagedScratchScope(prefix, getAppTempDir(), run);
}

async function renderPdfToTempPages(
    pdfPath: string,
    sourceWitness: IFileIdentity | null,
    plannedPages: readonly IPlannedExportRasterPage[],
    format: TImageExportFormat,
    tempDir: string,
    renderDpi: number,
    signal?: AbortSignal,
    cancelGroup?: string,
): Promise<IRenderedPageFile[]> {
    throwIfAborted(signal);
    if (plannedPages.length === 0) {
        throw new Error('No page images were generated from the PDF');
    }

    const imageExportLimits = resolvePdfRasterOpenLimits(PDF_RASTER_LIMIT_PRESETS.imageExport);
    let maxRasterResidentBytes = 0;
    let maxPageComplexity: IPdfRasterPageComplexity | undefined;
    for (const entry of plannedPages) {
        const pageComplexity: IPdfRasterPageComplexity = entry.complexity ?? {
            pagePixels: entry.widthPx * entry.heightPx,
            hasTransparencyGroup: true,
            inventoryComplete: false,
            largestImagesDecodedBytes: [0, 0],
        };
        const pageResources = estimatePdfRasterPageResources(imageExportLimits, pageComplexity);
        if (pageResources.estimatedResidentBytes > maxRasterResidentBytes) {
            maxRasterResidentBytes = pageResources.estimatedResidentBytes;
            maxPageComplexity = pageComplexity;
        }
    }

    const offCropPages = plannedPages.filter((entry) => entry.needsRemoveCrop).map((entry) => entry.pageNumber);
    const requiredResidentBytes =
        offCropPages.length > 0 ? Math.max(maxRasterResidentBytes, PDF_DERIVED_VIEW_REMOVE_CROP_MIN_MEMORY_BYTES) : maxRasterResidentBytes;
    const brokerCapacity = mainJobBroker.getSnapshot().capacity;
    if (requiredResidentBytes > brokerCapacity.estimatedResidentBytes) {
        throw new PdfRasterHostError(
            'open',
            'COMPLEXITY_BUDGET_EXCEEDED',
            `Estimated image export raster memory (${requiredResidentBytes} B) exceeds broker capacity (${brokerCapacity.estimatedResidentBytes} B)`,
        );
    }

    const renderedP6Pages: Array<{page: number; path: string}> = [];
    let cleanupHostOutputs: (() => Promise<void>) | undefined;
    const scratchProofSink = captureManagedScratchTerminationProofSink();

    await mainJobBroker.run(
        {
            ownerId: cancelGroup ?? `pdf-image-export:${format}`,
            kind: 'pdf-image-export-raster',
            priority: 'user',
            resources: {
                cpuTokens: 1,
                estimatedResidentBytes: requiredResidentBytes,
                nativeProcesses: 1,
                ioWeight: Math.min(2, Math.max(1, brokerCapacity.ioWeight)),
            },
            ...(signal ? {signal} : {}),
        },
        async (brokerRun) => {
            const rasterProofs: Promise<boolean>[] = [];
            const trackedBrokerRun = chainJobBrokerRunContext(brokerRun, (proof) => {
                rasterProofs.push(proof);
            });
            let derivedView: IPdfDerivedView | null = null;
            let hostJob: IPdfRasterJob | null = null;
            try {
                throwIfAborted(signal);
                if (offCropPages.length > 0) {
                    derivedView = await createPdfDerivedView({
                        kind: 'remove-crop',
                        sourcePath: pdfPath,
                        ...(sourceWitness === null ? {} : {sourceWitness}),
                        pages: offCropPages,
                        scratchRoot: tempDir,
                        ...(signal ? {signal} : {}),
                        brokerRun: trackedBrokerRun,
                    });
                }

                const effectiveSourcePath = derivedView?.path ?? pdfPath;
                hostJob = await openPdfRasterJob({
                    sourcePath: effectiveSourcePath,
                    ...(derivedView ? {derivedView} : sourceWitness === null ? {} : {expectedSourceWitness: sourceWitness}),
                    limitPreset: 'imageExport',
                    scratchRoot: tempDir,
                    brokerRun: trackedBrokerRun,
                    ownerId: cancelGroup ?? `pdf-image-export:${format}`,
                    priority: 'user',
                    ...(maxPageComplexity === undefined ? {} : {complexity: maxPageComplexity}),
                    ...(signal ? {signal} : {}),
                });

                let retainedCallerPagesBytes = 0;
                for (const entry of plannedPages) {
                    throwIfAborted(signal);
                    const rendered = await hostJob.renderPage({
                        page: entry.pageNumber,
                        box: entry.box,
                        rotation: entry.rotation,
                        userUnit: entry.userUnit,
                        dpi: renderDpi,
                        intent: 'display',
                        layerPolicy: 'pdf-default',
                        annotations: 'enable',
                        channels: 3,
                        ...(entry.complexity === undefined ? {} : {complexity: entry.complexity}),
                        timeoutMs: IMAGE_EXPORT_RENDER_TIMEOUT_MS,
                        retainedCallerPagesBytes,
                        ...(signal ? {signal} : {}),
                    });
                    retainedCallerPagesBytes += rendered.bytes;
                    renderedP6Pages.push({
                        page: entry.pageNumber,
                        path: rendered.outputPath,
                    });
                }

                await hostJob.close({
                    keepStagedOutputs: true,
                    reason: 'Image export window rendered',
                });
                cleanupHostOutputs = hostJob.cleanupStagedOutputs;
                hostJob = null;

                if (derivedView !== null) {
                    const viewToDispose = derivedView;
                    derivedView = null;
                    await viewToDispose.dispose();
                }
            } catch (error) {
                let teardownError: unknown;
                if (hostJob !== null) {
                    try {
                        await hostJob.close({
                            keepStagedOutputs: false,
                            reason: getErrorMessage(error),
                        });
                    } catch (closeErr) {
                        teardownError = closeErr;
                    }
                    hostJob = null;
                }
                if (derivedView !== null) {
                    const viewToDispose = derivedView;
                    derivedView = null;
                    try {
                        await viewToDispose.dispose();
                    } catch (disposeErr) {
                        teardownError ??= disposeErr;
                    }
                }
                const finalError =
                    getUnprovenNativeTerminationDetail(teardownError) !== undefined
                        ? teardownError
                        : getUnprovenNativeTerminationDetail(error) !== undefined
                          ? error
                          : error;
                if (getUnprovenNativeTerminationDetail(finalError) !== undefined) {
                    for (const proof of rasterProofs) {
                        scratchProofSink?.(proof);
                    }
                }
                throw finalError;
            }
        },
    );

    const extension = format === 'jpeg' ? 'jpg' : format === 'tiff' ? 'tif' : 'png';
    const pageFiles = sortBy(renderedP6Pages, ['page']).map(({page, path}) => ({
        page,
        path,
        outputPath: join(tempDir, `page-${page}.${extension}`),
    }));

    if (pageFiles.length === 0) {
        await cleanupHostOutputs?.().catch(() => undefined);
        throw new Error('No page images were generated from the PDF');
    }

    const concurrency = clamp(resolvePdfExportPpmConvertConcurrency(), 1, pageFiles.length);
    const batchAbortController = new AbortController();
    const forwardAbort = () => batchAbortController.abort(signal?.reason ?? createAbortError());
    if (signal?.aborted) {
        forwardAbort();
    } else {
        signal?.addEventListener('abort', forwardAbort, {once: true});
    }
    let nextIndex = 0;
    let hasFailure = false;
    let firstError: unknown;
    const workerErrors: unknown[] = [];

    const runWorker = async () => {
        while (!hasFailure && !batchAbortController.signal.aborted) {
            const index = nextIndex;
            if (index >= pageFiles.length) {
                return;
            }
            nextIndex += 1;
            const pageFile = pageFiles[index]!;
            try {
                throwIfAborted(batchAbortController.signal);
                pageFile.path = await convertRenderedPpmToImageHostWasm(
                    pageFile.path,
                    format,
                    batchAbortController.signal,
                    cancelGroup,
                    renderDpi,
                    undefined,
                    {
                        outputPath: pageFile.outputPath,
                        ...(format === 'jpeg' ? {jpegQuality: PDF_EXPORT_JPEG_QUALITY} : {}),
                        pageNumber: pageFile.page,
                    },
                );
            } catch (error) {
                workerErrors.push(error);
                if (!hasFailure) {
                    hasFailure = true;
                    firstError = error;
                    batchAbortController.abort(error);
                }
                return;
            }
        }
    };

    let encodeUnproven = false;
    try {
        // Always drain all active sibling conversions before leaving the scratch scope so
        // tempDir is never removed while a sibling converter or worker is still live.
        await Promise.allSettled(Array.from({length: concurrency}, () => runWorker()));
        if (workerErrors.length > 0) {
            const unprovenError = workerErrors.find((error) => getUnprovenNativeTerminationDetail(error) !== undefined);
            if (unprovenError !== undefined) {
                encodeUnproven = true;
                throw unprovenError;
            }
            throw firstError ?? workerErrors[0];
        }
        await validateRenderedImagePageFiles(pageFiles);
    } finally {
        signal?.removeEventListener('abort', forwardAbort);
        if (!encodeUnproven) {
            await cleanupHostOutputs?.().catch(() => undefined);
        }
    }

    return pageFiles.map(({page, path}) => ({page, path}));
}

function normalizePageNumbers(pageNumbers: number[] | undefined): number[] | null {
    if (!pageNumbers) {
        return null;
    }

    if (pageNumbers.some((page) => !Number.isSafeInteger(page) || page < 1)) {
        throw new Error('pageNumbers must contain positive safe integers');
    }
    const unique = uniq(pageNumbers).sort((left, right) => left - right);

    if (unique.length === 0) {
        throw new Error('At least one page number must be provided for scoped export');
    }

    return unique;
}

function getRequestedPageCount(options: IExportPdfOptions) {
    const normalizedPages = normalizePageNumbers(options.pageNumbers);
    return normalizedPages?.length ?? null;
}

function formatPageList(pageNumbers: number[]) {
    const ranges: string[] = [];
    let rangeStart: number | null = null;
    let previous: number | null = null;

    for (const pageNumber of pageNumbers) {
        if (rangeStart === null || previous === null) {
            rangeStart = pageNumber;
            previous = pageNumber;
            continue;
        }

        if (pageNumber === previous + 1) {
            previous = pageNumber;
            continue;
        }

        ranges.push(rangeStart === previous ? String(rangeStart) : `${rangeStart}-${previous}`);
        rangeStart = pageNumber;
        previous = pageNumber;
    }

    if (rangeStart !== null && previous !== null) {
        ranges.push(rangeStart === previous ? String(rangeStart) : `${rangeStart}-${previous}`);
    }

    return ranges.join(',');
}

async function usingPreparedSourcePdf<T>(pdfPath: string, options: IExportPdfOptions, run: (preparedPath: string) => Promise<T>) {
    const normalizedPages = normalizePageNumbers(options.pageNumbers);

    if (!normalizedPages) {
        return run(pdfPath);
    }

    return usingExportScratch(options, 'pdfExport-scope-', async (tempDir) => {
        const subsetPdfPath = join(tempDir, 'subset.pdf');
        throwIfAborted(options.signal);
        const qpdfArgs = [pdfPath, '--pages', pdfPath, formatPageList(normalizedPages), '--', subsetPdfPath];
        await runQpdfCommand(qpdfArgs, {
            scratchDirectory: tempDir,
            timeoutMs: QPDF_TIMEOUT_MS,
            commandLabel: 'qpdf(export-subset)',
            ...(options.signal ? {signal: options.signal} : {}),
            ...(options.cancelGroup ? {cancelGroup: options.cancelGroup} : {}),
        });
        return run(subsetPdfPath);
    });
}

async function planExportRender(
    preparedSourcePdf: string,
    pageSizeStore: IPdfPageSizeStore,
    stageDir: string,
    sourceWitness: IFileIdentity | null,
    options: IExportPdfOptions,
) {
    const requestedPageCount = getRequestedPageCount(options);
    const pageCount =
        requestedPageCount ?? (await getPdfPageCount(preparedSourcePdf, nativeCancelOptions(options.signal, options.cancelGroup)));

    return {
        pageCount,
        ...(await detectExportRenderDpi(
            preparedSourcePdf,
            pageSizeStore,
            pageCount,
            stageDir,
            sourceWitness,
            options.signal,
            options.cancelGroup,
        )),
    };
}

export function* createPageRanges(pageCount: number, chunkPages = PDF_EXPORT_RENDER_CHUNK_PAGES): Generator<IExportPageRange> {
    if (!Number.isSafeInteger(pageCount) || pageCount < 1) {
        throw new Error('pageCount must be a positive safe integer');
    }
    if (!Number.isSafeInteger(chunkPages) || chunkPages < 1) {
        throw new Error('chunkPages must be a positive safe integer');
    }

    let firstPage = 1;
    while (firstPage <= pageCount) {
        const pageSpan = Math.min(chunkPages, pageCount - firstPage + 1);
        const lastPage = firstPage + pageSpan - 1;
        yield {
            firstPage,
            lastPage,
        };
        if (lastPage === pageCount) {
            return;
        }
        firstPage = lastPage + 1;
    }
}

export async function exportPdfPagesAsImages(
    pdfPath: string,
    outputTemplatePath: string,
    options: IExportPdfOptions = {},
): Promise<string[]> {
    const format = resolveImageExportFormat(outputTemplatePath);
    const normalizedPath = validateImageExportPath(outputTemplatePath, format);

    const outputDirectory = dirname(normalizedPath);

    await mkdir(outputDirectory, {recursive: true});

    return usingPreparedSourcePdf(pdfPath, options, async (preparedSourcePdf) =>
        usingExportScratch(options, 'pdfExport-', async (stageDir) => {
            const pageSizeStore = createExportPageSizeStore(preparedSourcePdf, stageDir, options.signal, options.cancelGroup);
            const stagedFiles: IStagedImageFile[] = [];
            try {
                const sourceWitness = await readFileIdentity(preparedSourcePdf);
                const {pageCount, renderDpi, pageSizes, probedComplexityByPage} = await planExportRender(
                    preparedSourcePdf,
                    pageSizeStore,
                    stageDir,
                    sourceWitness,
                    options,
                );
                assertImageExportOutputPathBudget(pageCount);
                const windowMaxPages = format === 'png' ? PDF_EXPORT_PNG_RENDER_CHUNK_PAGES : PDF_EXPORT_RENDER_CHUNK_PAGES;
                const backupSiblingBytes = pageCount === 1 ? await readExistingTargetBytes(normalizedPath) : 0;
                await assertImageExportVolumeFreeSpace(
                    stageDir,
                    outputDirectory,
                    estimateImageExportVolumeBudgets({
                        pageCount,
                        renderDpi,
                        pageSizes,
                        windowMaxPages,
                        backupSiblingBytes,
                        maxRasterScratchBytes: PDF_RASTER_DEFAULT_MAX_SCRATCH_BYTES,
                    }),
                );
                const stagedPaths = Array.from({length: pageCount}, () => makeSiblingTempPath(normalizedPath));
                await recordManagedScratchPaths(stageDir, stagedPaths);
                let processedPages = 0;
                emitExportProgress(options, {
                    phase: 'rendering',
                    processed: 0,
                    total: pageCount,
                });

                for (const pageRange of createPageRanges(pageCount, windowMaxPages)) {
                    throwIfAborted(options.signal);
                    const chunkPlannedPages = await readAndPlanExportWindowPages(
                        pageSizeStore,
                        pageRange,
                        renderDpi,
                        probedComplexityByPage,
                        options.signal,
                    );
                    const subWindows = splitPlannedPagesForRenderWindow(chunkPlannedPages, {
                        maxWindowPages: windowMaxPages,
                        maxRasterScratchBytes: PDF_RASTER_DEFAULT_MAX_SCRATCH_BYTES,
                        maxWindowStagedBytes: IMAGE_EXPORT_MAX_STAGED_BYTES,
                    });
                    for (const windowPages of subWindows) {
                        throwIfAborted(options.signal);
                        await usingExportScratch(options, 'pdfExport-', async (tempDir) => {
                            let stagedBytes = 0;
                            const pageFiles = await renderPdfToTempPages(
                                preparedSourcePdf,
                                sourceWitness,
                                windowPages,
                                format,
                                tempDir,
                                renderDpi,
                                options.signal,
                                options.cancelGroup,
                            );
                            for (const source of pageFiles) {
                                const stagedPath = stagedPaths[processedPages];
                                if (!stagedPath) {
                                    throw new Error('Image export target path is missing');
                                }

                                throwIfAborted(options.signal);
                                await moveFile(source.path, stagedPath);
                                stagedBytes = await addStagedImageFileBytes(
                                    stagedBytes,
                                    stagedPath,
                                    'Image export exceeds the 2 GiB staged-output limit for one render window',
                                );
                                stagedFiles.push({
                                    stagedPath,
                                    targetPath: normalizedPath,
                                    suffix: pageCount === 1 ? '' : `-${String(processedPages + 1).padStart(3, '0')}`,
                                    allowOverwrite: pageCount === 1,
                                });
                                processedPages += 1;
                                emitExportProgress(options, {
                                    phase: 'rendering',
                                    processed: processedPages,
                                    total: pageCount,
                                });
                            }
                        });
                    }
                }
                throwIfAborted(options.signal);
                if (processedPages !== pageCount) {
                    throw new Error('PDF image export did not render every planned page');
                }
                await options.beforePublish?.();
                return await promoteStagedFiles(stagedFiles, options.signal, stageDir);
            } catch (error) {
                await Promise.all(stagedFiles.map((stagedFile) => rm(stagedFile.stagedPath, {force: true}).catch(() => undefined)));
                throw error;
            } finally {
                await pageSizeStore.close().catch(() => undefined);
            }
        }),
    );
}

function resolveTiffCombineWorkerPath() {
    return resolveUnpackedWorkerPath(__dirname, TIFF_COMBINE_WORKER_FILENAME);
}

function getTiffCombineFallbackDisabledError() {
    const maxMb = Math.floor(TIFF_COMBINE_LOCAL_FALLBACK_MAX_TOTAL_BYTES / (1024 * 1024));
    return new Error(
        `TIFF combine worker unavailable and local fallback is disabled for exports larger than ${TIFF_COMBINE_LOCAL_FALLBACK_MAX_PAGES} pages or ${maxMb}MB`,
    );
}

async function runLocalTiffCombine(
    pagePaths: string[],
    outputPath: string,
    tempPath: string,
    signal?: AbortSignal,
    deleteSourcePages = false,
    defaultDpi = DEFAULT_RENDER_DPI,
    cancelGroup?: string,
) {
    throwIfAborted(signal);
    await measureElectronPerfAsync(
        'image-export:tiffCombineLocal',
        () =>
            combinePagesIntoMultiPageTiffLocal(pagePaths, outputPath, {
                deleteSourcePages,
                defaultDpi,
                tempPath,
                ...(cancelGroup ? {cancelGroup} : {}),
                ...(signal ? {signal} : {}),
            }),
        {
            thresholdMs: 25,
            details: {
                pageCount: pagePaths.length,
                outputPath,
            },
        },
    );
    throwIfAborted(signal);
}

async function combinePagesIntoMultiPageTiff(
    pagePaths: string[],
    outputPath: string,
    tempPath: string,
    signal?: AbortSignal,
    deleteSourcePages = false,
    defaultDpi = DEFAULT_RENDER_DPI,
    cancelGroup?: string,
) {
    const workerPath = resolveTiffCombineWorkerPath();

    if (!existsSync(workerPath)) {
        if (
            !(await canUseLocalTiffCombineFallback(
                pagePaths,
                TIFF_COMBINE_LOCAL_FALLBACK_MAX_PAGES,
                TIFF_COMBINE_LOCAL_FALLBACK_MAX_TOTAL_BYTES,
            ))
        ) {
            logger.warn('TIFF combine worker unavailable, refusing unsafe local fallback', {workerPath});
            throw getTiffCombineFallbackDisabledError();
        }

        logger.warn('TIFF combine worker missing, falling back to local combine', {workerPath});
        await runLocalTiffCombine(pagePaths, outputPath, tempPath, signal, deleteSourcePages, defaultDpi, cancelGroup);
        return;
    }

    try {
        await mainJobBroker.run(
            {
                ownerId: cancelGroup ?? `pdf-tiff-export:${outputPath}`,
                kind: 'pdf-tiff-combine',
                priority: 'user',
                resources: {
                    cpuTokens: 1,
                    estimatedResidentBytes: resolvePdfImageCombineResidentBytes(mainJobBroker.getSnapshot().capacity),
                    nativeProcesses: 1,
                    ioWeight: 3,
                },
                ...(signal ? {signal} : {}),
            },
            ({lease, onTerminationProof}) =>
                measureElectronPerfAsync(
                    'image-export:tiffCombineWorker',
                    () =>
                        runResultWorkerTask<undefined>({
                            workerPath,
                            workerData: {
                                deleteSourcePages,
                                defaultDpi,
                                pagePaths,
                                outputPath,
                                tempPath,
                                combineThreads: resolvePdfImageCombineThreads(lease.resources),
                            },
                            invalidPayloadMessage: 'TIFF combine worker returned an invalid payload',
                            createStartError: (message) =>
                                new TiffCombineWorkerStartupError(`TIFF combine worker failed to start: ${message}`),
                            createStartupError: (message) =>
                                new TiffCombineWorkerStartupError(`TIFF combine worker failed before becoming ready: ${message}`),
                            createStartupExitError: (code) =>
                                new TiffCombineWorkerStartupError(`TIFF combine worker exited during startup with code ${code}`),
                            createWorkerExitError: (code) => new Error(`TIFF combine worker exited with code ${code}`),
                            decodeResult: (data: unknown) => (data === undefined ? undefined : null),
                            invalidResultMessage: 'TIFF combine worker returned an invalid result',
                            resourceLimits: TIFF_COMBINE_WORKER_RESOURCE_LIMITS,
                            ...(signal ? {signal} : {}),
                            createCancelMessage: () => ({type: 'cancel'}),
                            cooperativeCancelDelayMs: 1_500,
                            timeoutMs: TIFF_COMBINE_WORKER_TIMEOUT_MS,
                            onTerminationProof,
                        }),
                    {
                        thresholdMs: 25,
                        details: {
                            pageCount: pagePaths.length,
                            outputPath,
                        },
                    },
                ),
        );
    } catch (error) {
        if (!(error instanceof TiffCombineWorkerStartupError)) {
            throw error;
        }

        if (
            !(await canUseLocalTiffCombineFallback(
                pagePaths,
                TIFF_COMBINE_LOCAL_FALLBACK_MAX_PAGES,
                TIFF_COMBINE_LOCAL_FALLBACK_MAX_TOTAL_BYTES,
            ))
        ) {
            logger.warn('TIFF combine worker unavailable, refusing unsafe local fallback', {error: error.message});
            throw getTiffCombineFallbackDisabledError();
        }

        logger.warn('TIFF combine worker unavailable, falling back to local combine', {error: error.message});
        await runLocalTiffCombine(pagePaths, outputPath, tempPath, signal, deleteSourcePages, defaultDpi, cancelGroup);
    }

    throwIfAborted(signal);
}

export async function exportPdfAsMultiPageTiff(pdfPath: string, outputPath: string, options: IExportPdfOptions = {}) {
    const targetPath = validateImageExportPath(outputPath, 'tiff');

    const outputDirectory = dirname(targetPath);
    await mkdir(outputDirectory, {recursive: true});

    return usingPreparedSourcePdf(pdfPath, options, async (preparedSourcePdf) =>
        usingExportScratch(options, 'pdfExport-', async (tempDir) => {
            const pageSizeStore = createExportPageSizeStore(preparedSourcePdf, tempDir, options.signal, options.cancelGroup);
            const stagedGroupPaths: string[] = [];
            try {
                const sourceWitness = await readFileIdentity(preparedSourcePdf);
                const {pageCount, renderDpi, pageSizes, probedComplexityByPage} = await planExportRender(
                    preparedSourcePdf,
                    pageSizeStore,
                    tempDir,
                    sourceWitness,
                    options,
                );
                const backupSiblingBytes = await readExistingTargetBytes(targetPath);
                await assertImageExportVolumeFreeSpace(
                    tempDir,
                    outputDirectory,
                    estimateImageExportVolumeBudgets({
                        pageCount,
                        renderDpi,
                        pageSizes,
                        windowMaxPages: PDF_EXPORT_RENDER_CHUNK_PAGES,
                        multiPageTiff: true,
                        backupSiblingBytes,
                        maxRasterScratchBytes: PDF_RASTER_DEFAULT_MAX_SCRATCH_BYTES,
                    }),
                );
                let renderedPageCount = 0;
                let combinedPageCount = 0;
                let lastEmittedPercent = 0;
                const emitMonotonicTiffProgress = (
                    phase: TImageExportProgressPhase,
                    processed: number,
                    total: number,
                    rawPercent: number,
                    finalComplete = false,
                ) => {
                    const percent = finalComplete ? 100 : Math.max(lastEmittedPercent, clamp(rawPercent, 0, 99));
                    lastEmittedPercent = percent;
                    emitExportProgress(options, {
                        phase,
                        processed,
                        total,
                        percent,
                    });
                };
                emitMonotonicTiffProgress('rendering', 0, pageCount, 0);
                let expectedRenderWindowCount = Math.max(1, Math.ceil(pageCount / PDF_EXPORT_RENDER_CHUNK_PAGES));
                for (const pageRange of createPageRanges(pageCount)) {
                    throwIfAborted(options.signal);
                    const chunkPlannedPages = await readAndPlanExportWindowPages(
                        pageSizeStore,
                        pageRange,
                        renderDpi,
                        probedComplexityByPage,
                        options.signal,
                    );
                    const subWindows = splitPlannedPagesForRenderWindow(chunkPlannedPages, {
                        maxWindowPages: PDF_EXPORT_RENDER_CHUNK_PAGES,
                        maxRasterScratchBytes: PDF_RASTER_DEFAULT_MAX_SCRATCH_BYTES,
                        maxWindowStagedBytes: IMAGE_EXPORT_MAX_STAGED_BYTES,
                    });
                    if (subWindows.length > 1) {
                        expectedRenderWindowCount += subWindows.length - 1;
                    }
                    for (const windowPages of subWindows) {
                        throwIfAborted(options.signal);
                        const renderDir = await mkdtemp(join(tempDir, 'render-pages-'));
                        const renderedPageFiles = await renderPdfToTempPages(
                            preparedSourcePdf,
                            sourceWitness,
                            windowPages,
                            'tiff',
                            renderDir,
                            renderDpi,
                            options.signal,
                            options.cancelGroup,
                        );
                        let stagedPageBytes = 0;
                        for (const renderedPageFile of renderedPageFiles) {
                            stagedPageBytes = await addStagedImageFileBytes(
                                stagedPageBytes,
                                renderedPageFile.path,
                                'Multi-page TIFF export exceeds the 2 GiB scratch limit for one render window',
                            );
                        }
                        renderedPageCount += renderedPageFiles.length;
                        emitMonotonicTiffProgress(
                            'rendering',
                            renderedPageCount,
                            pageCount,
                            (renderedPageCount / pageCount) * 90 + (combinedPageCount / pageCount) * 9,
                        );

                        for (const tiffPageGroup of splitTiffPageDescriptorsForClassicLimit(
                            await readTiffPageDescriptors(
                                renderedPageFiles.map((pageFile) => pageFile.path),
                                options.signal,
                                renderDpi,
                            ),
                            UTIF,
                        )) {
                            throwIfAborted(options.signal);
                            const stagedPath = makeSiblingTempPath(targetPath);
                            const writerPath = makeSiblingTempPath(stagedPath);
                            await recordManagedScratchPaths(tempDir, [stagedPath, writerPath]);
                            stagedGroupPaths.push(stagedPath);
                            await combinePagesIntoMultiPageTiff(
                                tiffPageGroup.map((page) => page.path),
                                stagedPath,
                                writerPath,
                                options.signal,
                                true,
                                renderDpi,
                                options.cancelGroup,
                            );
                            combinedPageCount += tiffPageGroup.length;
                            emitMonotonicTiffProgress(
                                'combining',
                                stagedGroupPaths.length,
                                Math.max(expectedRenderWindowCount, stagedGroupPaths.length),
                                (renderedPageCount / pageCount) * 90 + (combinedPageCount / pageCount) * 9,
                            );
                        }
                        await rm(renderDir, {
                            recursive: true,
                            force: true,
                        }).catch(() => undefined);
                    }
                }
                const suffixes = buildMultiPageTiffOutputSuffixes(stagedGroupPaths.length);
                const stagedFiles = stagedGroupPaths.map((stagedPath, index) => ({
                    stagedPath,
                    targetPath,
                    suffix: suffixes[index]!,
                    allowOverwrite: stagedGroupPaths.length === 1,
                }));
                throwIfAborted(options.signal);
                await options.beforePublish?.();
                const outputPaths = await promoteStagedFiles(stagedFiles, options.signal, tempDir);
                for (const outputPath of outputPaths) {
                    if (!existsSync(outputPath)) {
                        throw new Error('Multi-page TIFF export did not produce an output file');
                    }
                }
                emitMonotonicTiffProgress('combining', outputPaths.length, outputPaths.length, 100, true);

                return outputPaths;
            } catch (error) {
                await Promise.all(stagedGroupPaths.map((stagedPath) => rm(stagedPath, {force: true}).catch(() => undefined)));
                throw error;
            } finally {
                await pageSizeStore.close().catch(() => undefined);
            }
        }),
    );
}
