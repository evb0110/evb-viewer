import {existsSync} from 'fs';
import {te} from '@electron/te';
import {copyFile, mkdtemp, mkdir, readdir, readFile, rename, rm, unlink, writeFile} from 'fs/promises';
import {basename, dirname, join} from 'path';
import {fileURLToPath} from 'url';
import type {ResourceLimits} from 'worker_threads';
import {sortBy, uniq} from 'es-toolkit/array';
import {clamp} from 'es-toolkit/math';
import {createAbortError} from '@contracts/isAbortError';
import {isErrnoException} from '@contracts/runtimeGuards';
import type {TImageExportProgressPhase} from '@contracts/imageExportPlatformFeature';
import {getPdfNativeToolPaths} from '@electron/pdf/nativeToolPaths';
import {getPdfPageCount} from '@electron/pdf/pdfPageCount';
import {createPdfPageSizeStore, type IPdfPageSize, type IPdfPageSizeStore} from '@electron/pdf/pdfPageSizes';
import {fsyncFile, fsyncDirectory} from '@electron/utils/fsyncPath';
import {QPDF_OUTPUT_SUCCESS_EXIT_CODES, runQpdfCommand} from '@electron/features/page-ops/publicNative';
import {resolveNativePageOpsPath} from '@electron/features/page-ops/public/nativePageOpsPath';
import {buildPopplerEnv, type IPopplerRuntimePaths} from '@electron/native-tools/buildPopplerEnv';
import {detectSourceDpiDetails} from '@electron/pdf/sourceDpiDetection';
import {getAppTempDir} from '@electron/utils/appTempDir';
import {isReservedTempPath} from '@electron/utils/pathValidator';
import {runNativeToolCommand} from '@electron/native-tools/runNativeToolCommand';
import {tryGetHostResourceProfileSnapshot} from '@electron/resources/hostResourceProfile';
import {mainJobBroker, type IJobBrokerRunContext} from '@electron/resources/jobBroker';
import {resolvePdfImageCombineResidentBytes, resolvePdfImageCombineThreads} from '@electron/native-tools/pdfImageCombineBudget';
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
import {isNativePdfImageCombineDisabled, resolveNativePdfImageCombinePath} from '@electron/image/tryCreatePdfWithNativeImageCombiner';
import {getErrorMessage} from '@electron/utils/error';
import {isAbortError} from '@electron/utils/abort';
import {getUnprovenNativeTerminationDetail} from '@electron/utils/nativeTerminationProof';
import {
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
    addStagedImageFileBytes,
    assertImageExportFreeSpace,
    assertImageExportOutputPathBudget,
    type IExportPageSize,
    estimateImageExportStagedBytes,
    resolveImageExportConcurrency,
    validateRenderedImagePageFiles,
} from '@electron/features/image-export/main/imageExportResourceLimits';
import {resolveOutputPathConflict, type IStagedImageFile} from '@electron/features/image-export/main/imageExportPathPlanning';
import {resolveExportRenderDpi, selectDpiProbePages} from '@pdf-core/imageExportResolution';
import {addJpegJfifDensity, readJpegJfifDensity} from '@pdf-core/addJpegJfifDensity';
import {
    buildCanonicalCropSaveMutationsPayload,
    buildPopplerPageRenderArgs,
    groupConsecutivePopplerRenderPlans,
    resolvePdfPhysicalPageSize,
    resolvePopplerCanonicalRotationArgs,
    resolvePopplerPageRenderPlan,
    scalePdfSourceDpiForUserUnit,
    type IPopplerPageRenderPlan,
} from '@pdf-core/popplerPageGeometry';
import {readTiffResolutionDpi, rewriteTiffResolutionDpi, splitTiffPageDescriptorsForClassicLimit} from '@pdf-core/tiffEncoding';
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
const PDFTOPPM_TIMEOUT_MS = 3 * 60 * 1000;
const QPDF_TIMEOUT_MS = 2 * 60 * 1000;
const EXPORT_STAGED_CROP_MODIFIED_AT = 'D:20260101000000Z';
const DEFAULT_RENDER_DPI = 300;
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

async function tryConvertRenderedPpmToPngNative(
    sourcePath: string,
    pngPath: string,
    signal?: AbortSignal,
    cancelGroup?: string,
    dpi = DEFAULT_RENDER_DPI,
    brokerRun?: IJobBrokerRunContext,
) {
    const binaryPath = isNativePdfImageCombineDisabled() ? null : resolveNativePdfImageCombinePath();
    if (!binaryPath) {
        return false;
    }

    try {
        await runNativeToolCommand(binaryPath, ['--format', 'png', '--dpi', String(dpi), '--output', pngPath, '--', sourcePath], {
            timeoutMs: PDFTOPPM_TIMEOUT_MS,
            commandLabel: 'evb-pdf-image-combine(ppm-to-png)',
            ...(signal ? {signal} : {}),
            ...(cancelGroup ? {cancelGroup} : {}),
            ...(brokerRun ? {brokerRun} : {}),
        });
        await unlink(sourcePath).catch(() => undefined);
        return true;
    } catch (error) {
        // A child not proven dead may still write pngPath or read sourcePath, so
        // the fallback must not start beside it. The scratch owner keeps both.
        if (
            signal?.aborted ||
            isAbortError(error) ||
            (error instanceof Error && error.name === 'NativeToolBuildMismatchError') ||
            getUnprovenNativeTerminationDetail(error) !== undefined
        ) {
            throw error;
        }
        logger.debug(`Native PPM-to-PNG conversion failed, falling back to JS encoder: ${getErrorMessage(error)}`);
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
        timeoutMs: PDFTOPPM_TIMEOUT_MS,
    });
}

async function convertRenderedPpmToPng(
    sourcePath: string,
    signal?: AbortSignal,
    cancelGroup?: string,
    dpi = DEFAULT_RENDER_DPI,
    brokerRun?: IJobBrokerRunContext,
) {
    const pngPath = sourcePath.replace(/\.ppm$/i, '.png');
    if (await tryConvertRenderedPpmToPngNative(sourcePath, pngPath, signal, cancelGroup, dpi, brokerRun)) {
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
                return pngPath;
            } catch (error) {
                await rm(pngPath, {force: true}).catch(() => undefined);
                if (!(error instanceof TiffCombineWorkerStartupError) || signal?.aborted || isAbortError(error)) {
                    throw error;
                }
                logger.warn(`PPM-to-PNG fallback worker unavailable, encoding on current thread: ${error.message}`);
            }
        }

        try {
            return await convertRenderedPpmToPngJs(sourcePath, pngPath, dpi, signal);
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

export async function convertRenderedPpmToImage(
    sourcePath: string,
    format: TImageExportFormat,
    signal?: AbortSignal,
    cancelGroup?: string,
    dpi = DEFAULT_RENDER_DPI,
    brokerRun?: IJobBrokerRunContext,
) {
    if (format === 'png') {
        return convertRenderedPpmToPng(sourcePath, signal, cancelGroup, dpi, brokerRun);
    }
    const outputPath = sourcePath.replace(/\.ppm$/i, format === 'jpeg' ? '.jpg' : '.tif');
    if (isNativePdfImageCombineDisabled()) {
        throw new Error(`Native ${format.toUpperCase()} output service is unavailable for DjVu export`);
    }
    const binaryPath = resolveNativePdfImageCombinePath();
    if (!binaryPath) {
        throw new Error(`Native ${format.toUpperCase()} output service is unavailable for DjVu export`);
    }
    await runNativeToolCommand(
        binaryPath,
        [
            '--format',
            format === 'tiff' ? 'tiff-single' : format,
            '--dpi',
            String(Math.max(1, Math.round(dpi))),
            '--output',
            outputPath,
            '--',
            sourcePath,
        ],
        {
            timeoutMs: PDFTOPPM_TIMEOUT_MS,
            commandLabel: `evb-pdf-image-combine(ppm-to-${format})`,
            ...(signal ? {signal} : {}),
            ...(cancelGroup ? {cancelGroup} : {}),
            ...(brokerRun ? {brokerRun} : {}),
        },
    );
    await unlink(sourcePath).catch(() => undefined);
    return outputPath;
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
    let longestSidePts = 0;

    // DPI planning only needs the physical longest side and the sampled pages'
    // UserUnit, so complete per-page metadata is reduced while streaming.
    await pageSizeStore.forEachChunk((chunk) => {
        throwIfAborted(signal);
        for (const page of chunk.pages) {
            const physical = resolvePdfPhysicalPageSize(page);
            longestSidePts = Math.max(longestSidePts, physical.widthPts, physical.heightPts);
            if (probePageSet.has(page.pageNumber)) {
                probeUserUnitByPage.set(page.pageNumber, physical.userUnit);
            }
        }
    });

    const pageSizes: IExportPageSize[] =
        longestSidePts > 0
            ? [
                  {
                      widthPts: longestSidePts,
                      heightPts: longestSidePts,
                  },
              ]
            : [];
    return {
        pageSizes,
        probeUserUnitByPage,
    };
}

async function detectExportRenderDpi(
    pdfPath: string,
    pageSizeStore: IPdfPageSizeStore,
    popplerRuntimePaths: IPopplerRuntimePaths & {
        pdfinfo: string;
        pdfimages?: string;
    },
    pageCount: number,
    signal?: AbortSignal,
    cancelGroup?: string,
) {
    // A cancelled probe also falls back once its reader stops: the source outlives both readers.
    const fallBack =
        <T>(value: T) =>
        (error: unknown) => {
            if (getUnprovenNativeTerminationDetail(error) !== undefined) {
                throw error;
            }
            logger.debug(`Export probe failed: ${getErrorMessage(error)}`);
            return value;
        };
    const probePages = selectDpiProbePages(pageCount);
    const [geometrySummary, sourceDpiDetails] = await Promise.all([
        readExportPhysicalPageGeometrySummary(pageSizeStore, probePages, signal).catch(
            fallBack({
                pageSizes: [] as IExportPageSize[],
                probeUserUnitByPage: new Map<number, number>(),
            }),
        ),
        detectSourceDpiDetails(
            pdfPath,
            popplerRuntimePaths.pdfimages,
            logImageExportMessage,
            buildPopplerEnv(popplerRuntimePaths),
            signal,
            probePages,
        ).catch(fallBack(null)),
    ]);
    throwIfAborted(signal);

    let physicalSourceDpi: number | null = null;
    if (sourceDpiDetails !== null) {
        let maxPageDpi = 0;
        for (const pageNumber of probePages) {
            const raster = await sourceDpiDetails.getPageRaster(pageNumber);
            if (raster !== undefined && Number.isFinite(raster.dpi) && raster.dpi > 0) {
                maxPageDpi = Math.max(
                    maxPageDpi,
                    scalePdfSourceDpiForUserUnit(raster.dpi, geometrySummary.probeUserUnitByPage.get(pageNumber)),
                );
            }
        }
        physicalSourceDpi = maxPageDpi > 0 ? maxPageDpi : sourceDpiDetails.documentDpi;
    }

    return {
        renderDpi: resolveExportRenderDpi(physicalSourceDpi, geometrySummary.pageSizes),
        pageSizes: geometrySummary.pageSizes,
    };
}

async function tryStageExportCanonicalRotationPdf(
    pdfPath: string,
    tempDir: string,
    plannedPages: ReadonlyArray<{pageNumber: number; plan: IPopplerPageRenderPlan}>,
    pdfinfoBinary: string,
    popplerEnv: NodeJS.ProcessEnv | undefined,
    signal?: AbortSignal,
    cancelGroup?: string,
): Promise<string | null> {
    const stagedPdfPath = join(tempDir, 'canonical-rotation-input.pdf');
    try {
        const rotationArgs = await resolvePopplerCanonicalRotationArgs(
            plannedPages.map(({pageNumber, plan}) => ({
                pageNumber,
                rotation: plan.rotation,
            })),
            async (firstPage, lastPage) => {
                const {stdout} = await runNativeToolCommand(pdfinfoBinary, ['-f', String(firstPage), '-l', String(lastPage), pdfPath], {
                    timeoutMs: PDFTOPPM_TIMEOUT_MS,
                    commandLabel: 'pdfinfo(export-rotation-probe)',
                    ...(popplerEnv === undefined ? {} : {env: popplerEnv}),
                    ...(signal ? {signal} : {}),
                    ...(cancelGroup ? {cancelGroup} : {}),
                });
                return stdout;
            },
        );
        if (rotationArgs.length === 0) {
            return null;
        }
        await runQpdfCommand([pdfPath, ...rotationArgs, stagedPdfPath], {
            scratchDirectory: tempDir,
            timeoutMs: QPDF_TIMEOUT_MS,
            allowedExitCodes: QPDF_OUTPUT_SUCCESS_EXIT_CODES,
            commandLabel: 'qpdf(export-canonical-rotation)',
            ...(signal ? {signal} : {}),
            ...(cancelGroup ? {cancelGroup} : {}),
        });
        return stagedPdfPath;
    } catch (error) {
        if (signal?.aborted || isAbortError(error) || getUnprovenNativeTerminationDetail(error) !== undefined) {
            throw error;
        }
        logger.debug(`Could not stage canonical rotation PDF for image export: ${getErrorMessage(error)}`);
        await rm(stagedPdfPath, {force: true}).catch(() => undefined);
        return null;
    }
}

async function tryStageExportCanonicalCropPdf(
    pdfPath: string,
    tempDir: string,
    fractionalPages: ReadonlyArray<{pageNumber: number; plan: IPopplerPageRenderPlan}>,
    signal?: AbortSignal,
    cancelGroup?: string,
): Promise<string | null> {
    if (fractionalPages.length === 0) {
        return null;
    }
    const pdfPageOpsBinary = resolveNativePageOpsPath();
    if (!pdfPageOpsBinary) {
        return null;
    }
    const mutationsPath = join(tempDir, 'canonical-crop-mutations.json');
    const stagedPdfPath = join(tempDir, 'canonical-crop-input.pdf');
    await writeFile(
        mutationsPath,
        JSON.stringify(
            buildCanonicalCropSaveMutationsPayload(
                fractionalPages.map(({pageNumber, plan}) => ({
                    pageNumber,
                    cropMargins: plan.cropMargins!,
                })),
            ),
        ),
        'utf8',
    );
    try {
        await runNativeToolCommand(
            pdfPageOpsBinary,
            [
                'save-mutations',
                '--input',
                pdfPath,
                '--output',
                stagedPdfPath,
                '--mutations-file',
                mutationsPath,
                '--modified-at',
                EXPORT_STAGED_CROP_MODIFIED_AT,
                '--append',
            ],
            {
                timeoutMs: PDFTOPPM_TIMEOUT_MS,
                commandLabel: 'evb-pdf-page-ops(export-canonical-crop)',
                ...(signal ? {signal} : {}),
                ...(cancelGroup ? {cancelGroup} : {}),
            },
        );
        return stagedPdfPath;
    } catch (error) {
        if (signal?.aborted || isAbortError(error) || getUnprovenNativeTerminationDetail(error) !== undefined) {
            throw error;
        }
        logger.debug(`Could not stage contained CropBox PDF for image export; using media slice fallback: ${getErrorMessage(error)}`);
        await rm(stagedPdfPath, {force: true}).catch(() => undefined);
        return null;
    } finally {
        await rm(mutationsPath, {force: true}).catch(() => undefined);
    }
}

async function ensurePhysicalDensityOnDirectPopplerFile(
    pageFile: IRenderedPageFile,
    format: 'jpeg' | 'tiff',
    sourcePath: string,
    renderArgs: readonly string[],
    renderDpi: number,
    tempDir: string,
    paths: IPopplerRuntimePaths & {pdftoppm: string},
    commandOptions: Parameters<typeof runNativeToolCommand>[2],
    signal?: AbortSignal,
    cancelGroup?: string,
) {
    const expectedDpi = Math.min(0xffff, Math.max(1, Math.round(renderDpi)));
    const bytes = new Uint8Array(await readFile(pageFile.path));
    if (format === 'jpeg') {
        const patched = addJpegJfifDensity(bytes, renderDpi);
        const verified = readJpegJfifDensity(patched);
        if (verified !== null && Math.round(verified.xDpi) === expectedDpi && Math.round(verified.yDpi) === expectedDpi) {
            await writeFile(pageFile.path, patched);
            return;
        }
    } else {
        const patched = rewriteTiffResolutionDpi(bytes, renderDpi);
        const verified = patched === null ? null : readTiffResolutionDpi(patched);
        if (verified !== null && Math.abs(verified.xDpi - renderDpi) <= 0.01 && Math.abs(verified.yDpi - renderDpi) <= 0.01) {
            await writeFile(pageFile.path, patched!);
            return;
        }
    }

    // Fallback when a direct Poppler output lacked writable density tags: render PPM and convert with explicit physical DPI.
    const fallbackPrefix = join(tempDir, `density-fallback-${pageFile.page}`);
    await runNativeToolCommand(
        paths.pdftoppm,
        [...renderArgs, '-f', String(pageFile.page), '-l', String(pageFile.page), '-singlefile', sourcePath, fallbackPrefix],
        commandOptions,
    );
    throwIfAborted(signal);
    const convertedPath = await convertRenderedPpmToImage(`${fallbackPrefix}.ppm`, format, signal, cancelGroup, renderDpi);
    await rm(pageFile.path, {force: true}).catch(() => undefined);
    pageFile.path = convertedPath;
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
    pageSizeStore: IPdfPageSizeStore,
    format: TImageExportFormat,
    pageRange: IExportPageRange,
    tempDir: string,
    renderDpi: number,
    signal?: AbortSignal,
    cancelGroup?: string,
): Promise<IRenderedPageFile[]> {
    const paths = getPdfNativeToolPaths();
    throwIfAborted(signal);

    const renderFormat = format === 'png' ? 'ppm' : format;
    const extension = renderFormat === 'jpeg' ? 'jpg' : renderFormat === 'tiff' ? 'tif' : renderFormat;
    const popplerEnv = buildPopplerEnv(paths);
    const commandOptions: Parameters<typeof runNativeToolCommand>[2] = {
        timeoutMs: PDFTOPPM_TIMEOUT_MS,
        commandLabel: `pdftoppm(export-${format})`,
        ...(signal ? {signal} : {}),
        ...(cancelGroup ? {cancelGroup} : {}),
    };
    if (popplerEnv !== undefined) {
        commandOptions.env = popplerEnv;
    }

    const expectedCount = pageRange.lastPage - pageRange.firstPage + 1;
    let windowPageSizes: IPdfPageSize[];
    try {
        windowPageSizes = await pageSizeStore.readRange(pageRange.firstPage, pageRange.lastPage + 1);
    } catch (error) {
        if (signal?.aborted || isAbortError(error) || getUnprovenNativeTerminationDetail(error) !== undefined) {
            throw error;
        }
        throw new Error('PDF image export is missing page dimensions', {cause: error});
    }
    if (windowPageSizes.length !== expectedCount) {
        throw new Error('PDF image export is missing page dimensions');
    }

    const plannedPages = windowPageSizes.map((pageSize) => ({
        pageNumber: pageSize.pageNumber,
        plan: resolvePopplerPageRenderPlan(pageSize, renderDpi),
    }));
    const stagedRotationPdfPath = await tryStageExportCanonicalRotationPdf(
        pdfPath,
        tempDir,
        plannedPages,
        paths.pdfinfo,
        popplerEnv,
        signal,
        cancelGroup,
    );
    const effectivePdfPath = stagedRotationPdfPath ?? pdfPath;
    const stagedCropPdfPath = await tryStageExportCanonicalCropPdf(
        effectivePdfPath,
        tempDir,
        plannedPages.filter(({plan}) => plan.kind === 'fractional-crop'),
        signal,
        cancelGroup,
    );
    const groups = groupConsecutivePopplerRenderPlans(
        plannedPages.map(({pageNumber, plan}) => {
            const useStagedCropBox = plan.kind === 'fractional-crop' && stagedCropPdfPath !== null;
            const sourcePath = useStagedCropBox ? stagedCropPdfPath : effectivePdfPath;
            const renderArgs = buildPopplerPageRenderArgs(plan, {useStagedCropBox});
            return {
                pageNumber,
                batchKey: `${sourcePath}\u0000${renderArgs.join('\u0000')}`,
                page: {
                    sourcePath,
                    renderArgs,
                    plan,
                },
            };
        }),
    );

    const renderedEntries: Array<{
        page: number;
        path: string;
        plan: IPopplerPageRenderPlan;
        sourcePath: string;
        renderArgs: readonly string[];
    }> = [];
    for (const [groupIndex, group] of groups.entries()) {
        const prefixBaseName = groups.length === 1 ? 'page' : `group-${String(groupIndex).padStart(4, '0')}-page`;
        const prefix = join(tempDir, prefixBaseName);
        const {sourcePath, renderArgs} = group[0]!.page;
        await runNativeToolCommand(
            paths.pdftoppm,
            [
                ...renderArgs,
                ...(renderFormat === 'ppm' ? [] : [`-${renderFormat}`]),
                '-f',
                String(group[0]!.pageNumber),
                '-l',
                String(group.at(-1)!.pageNumber),
                sourcePath,
                prefix,
            ],
            commandOptions,
        );
        throwIfAborted(signal);

        const planByPage = new Map(group.map((entry) => [entry.pageNumber, entry.page]));
        const matchingNames = (await readdir(tempDir)).filter(
            (name) => name.startsWith(`${prefixBaseName}-`) && name.endsWith(`.${extension}`),
        );
        for (const name of matchingNames) {
            const page = Number(name.slice(prefixBaseName.length + 1, -extension.length - 1));
            const entry = planByPage.get(page);
            if (entry !== undefined) {
                renderedEntries.push({
                    page,
                    path: join(tempDir, name),
                    plan: entry.plan,
                    sourcePath: entry.sourcePath,
                    renderArgs: entry.renderArgs,
                });
            }
        }
    }

    const pageFiles = sortBy(renderedEntries, ['page']);

    if (pageFiles.length === 0) {
        throw new Error('No page images were generated from the PDF');
    }

    if (renderFormat === 'ppm') {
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
                    pageFile.path = await convertRenderedPpmToPng(pageFile.path, batchAbortController.signal, cancelGroup, renderDpi);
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

        try {
            // Always drain all active sibling conversions before leaving the scratch scope so
            // tempDir is never removed while a sibling converter or native child is still live.
            await Promise.allSettled(Array.from({length: concurrency}, () => runWorker()));
        } finally {
            signal?.removeEventListener('abort', forwardAbort);
        }

        if (workerErrors.length > 0) {
            const unprovenError = workerErrors.find((error) => getUnprovenNativeTerminationDetail(error) !== undefined);
            throw unprovenError ?? firstError ?? workerErrors[0];
        }
    } else {
        for (const pageFile of pageFiles) {
            if (pageFile.plan.userUnit !== 1) {
                throwIfAborted(signal);
                await ensurePhysicalDensityOnDirectPopplerFile(
                    pageFile,
                    renderFormat,
                    pageFile.sourcePath,
                    pageFile.renderArgs,
                    renderDpi,
                    tempDir,
                    paths,
                    commandOptions,
                    signal,
                    cancelGroup,
                );
            }
        }
    }

    await validateRenderedImagePageFiles(pageFiles);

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

async function planExportRender(preparedSourcePdf: string, pageSizeStore: IPdfPageSizeStore, options: IExportPdfOptions) {
    const requestedPageCount = getRequestedPageCount(options);
    const pageCount =
        requestedPageCount ??
        (await getPdfPageCount(preparedSourcePdf, {
            ...(options.signal ? {signal: options.signal} : {}),
            ...(options.cancelGroup ? {cancelGroup: options.cancelGroup} : {}),
        }));

    return {
        pageCount,
        ...(await detectExportRenderDpi(
            preparedSourcePdf,
            pageSizeStore,
            getPdfNativeToolPaths(),
            pageCount,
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
                const {pageCount, renderDpi, pageSizes} = await planExportRender(preparedSourcePdf, pageSizeStore, options);
                assertImageExportOutputPathBudget(pageCount);
                await assertImageExportFreeSpace(outputDirectory, estimateImageExportStagedBytes(pageCount, renderDpi, pageSizes));
                const stagedPaths = Array.from({length: pageCount}, () => makeSiblingTempPath(normalizedPath));
                await recordManagedScratchPaths(stageDir, stagedPaths);
                let processedPages = 0;
                emitExportProgress(options, {
                    phase: 'rendering',
                    processed: 0,
                    total: pageCount,
                });

                for (const pageRange of createPageRanges(
                    pageCount,
                    format === 'png' ? PDF_EXPORT_PNG_RENDER_CHUNK_PAGES : PDF_EXPORT_RENDER_CHUNK_PAGES,
                )) {
                    throwIfAborted(options.signal);
                    await usingExportScratch(options, 'pdfExport-', async (tempDir) => {
                        let stagedBytes = 0;
                        const pageFiles = await renderPdfToTempPages(
                            preparedSourcePdf,
                            pageSizeStore,
                            format,
                            pageRange,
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
            logger.warn(`TIFF combine worker unavailable, refusing unsafe local fallback at ${workerPath}`);
            throw getTiffCombineFallbackDisabledError();
        }

        logger.warn(`TIFF combine worker unavailable, falling back to local combine: missing worker at ${workerPath}`);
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
            logger.warn(`TIFF combine worker unavailable, refusing unsafe local fallback: ${error.message}`);
            throw getTiffCombineFallbackDisabledError();
        }

        logger.warn(`TIFF combine worker unavailable, falling back to local combine: ${error.message}`);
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
                const {pageCount, renderDpi, pageSizes} = await planExportRender(preparedSourcePdf, pageSizeStore, options);
                await assertImageExportFreeSpace(outputDirectory, estimateImageExportStagedBytes(pageCount, renderDpi, pageSizes));
                let renderedPageCount = 0;
                emitExportProgress(options, {
                    phase: 'rendering',
                    processed: 0,
                    total: pageCount,
                    percent: 0,
                });
                const expectedRenderWindowCount = Math.max(1, Math.ceil(pageCount / PDF_EXPORT_RENDER_CHUNK_PAGES));
                for (const pageRange of createPageRanges(pageCount)) {
                    throwIfAborted(options.signal);
                    const renderDir = await mkdtemp(join(tempDir, 'render-pages-'));
                    const renderedPageFiles = await renderPdfToTempPages(
                        preparedSourcePdf,
                        pageSizeStore,
                        'tiff',
                        pageRange,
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
                    emitExportProgress(options, {
                        phase: 'rendering',
                        processed: renderedPageCount,
                        total: pageCount,
                        percent: (renderedPageCount / pageCount) * 90,
                    });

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
                        emitExportProgress(options, {
                            phase: 'combining',
                            processed: stagedGroupPaths.length,
                            total: Math.max(expectedRenderWindowCount, stagedGroupPaths.length),
                            percent: 90 + (stagedGroupPaths.length / Math.max(expectedRenderWindowCount, stagedGroupPaths.length)) * 10,
                        });
                    }
                    await rm(renderDir, {
                        recursive: true,
                        force: true,
                    }).catch(() => undefined);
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
