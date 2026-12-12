import {dirname} from 'node:path';
import {rm} from 'node:fs/promises';
import {
    chainJobBrokerRunContext,
    mergeTerminationProofSinks,
    type IJobBrokerRunContext,
    type TTerminationProofSink,
} from '@electron/resources/jobBroker';
import {getErrorMessage} from '@electron/utils/error';
import {getUnprovenNativeTerminationDetail, markUnprovenNativeTermination} from '@electron/utils/nativeTerminationProof';
import type {TScanCleanupOpenFile} from '@evb/scan-cleanup/core/rasterLayerDimensions';
import {SCAN_CLEANUP_STREAMING_BATCH_PAGES} from '@evb/scan-cleanup/core/pageBatches';
import {readAvailableScratchBytes} from '@evb/scan-cleanup/core/resolveRasterHandoff';
import {ScanCleanupInsufficientScratchError} from '@evb/scan-cleanup/core/errors';
import {
    SCAN_CLEANUP_BATCH_MAX_RETAINED_P6_BYTES,
    normalizeScanCleanupUserUnit,
    type IPdfPageSize,
    type IScanCleanupRasterBox,
    type IScanCleanupRasterRenderLimits,
    type IScanCleanupRasterRoi,
    type IScanCleanupSourceWitness,
    type TScanCleanupLog,
    type TScanCleanupQuarterRotation,
    type TScanCleanupRasterBackend,
    type TScanCleanupRasterGrid,
    type TScanCleanupRasterLimitPreset,
} from '@evb/scan-cleanup/core/types';
import type {
    renderScanCleanupHostPage,
    IScanCleanupHostRasterOptions,
} from '@electron/features/scan-cleanup/scanCleanupHostRaster';

const HOST_RASTER_BATCH_TIMEOUT_MS = 3 * 60 * 1_000;
const MAX_RASTER_BATCH_PAGES = SCAN_CLEANUP_STREAMING_BATCH_PAGES;

export interface IScanCleanupRasterBatchTarget {
    limits: IScanCleanupRasterRenderLimits;
    outputPath: string;
    pageNumber: number;
}

interface IScanCleanupRasterBatchResult {
    height: number;
    pageNumber: number;
    width: number;
}

export interface IScanCleanupRasterBatchInput {
    dpi: number;
    renderBox?: 'auto' | 'cropbox' | 'mediabox' | undefined;
    /** Optional MediaBox pixel slice, never combined with CropBox clipping. */
    crop?: {
        x: number;
        y: number;
        width: number;
        height: number;
    };
    /** Scan cleanup reads the page without annotation appearances (the default); OCR reads them. */
    annotations?: 'include' | 'exclude';
    log: TScanCleanupLog;
    signal: AbortSignal;
    sourcePdfPath: string;
    targets: readonly IScanCleanupRasterBatchTarget[];
    onPageRendered?: (pageNumber: number) => void;
    brokerRun?: IJobBrokerRunContext;
    onTerminationProof?: TTerminationProofSink;
    /** Optional per-page canonical geometry for host raster batches. */
    pageGeometriesByPage?: ReadonlyMap<number, IPdfPageSize>;
    sourceRevision?: string;
    sourceWitness?: IScanCleanupSourceWitness;
    limitPreset?: TScanCleanupRasterLimitPreset;
    format?: 'ppm' | 'png';
}

export interface IScanCleanupRasterBatchFileSystem {
    mkdtemp: (prefix: string) => Promise<string>;
    open: TScanCleanupOpenFile;
    readdir: (
        path: string,
        options: {withFileTypes: true},
    ) => Promise<
        ReadonlyArray<{
            isFile: () => boolean;
            name: string;
        }>
    >;
    rename: (oldPath: string, newPath: string) => Promise<void>;
    rm: (
        path: string,
        options: {
            force: boolean;
            recursive: boolean;
        },
    ) => Promise<void>;
}

function validateTargets(targets: readonly IScanCleanupRasterBatchTarget[]) {
    if (targets.length < 1 || targets.length > MAX_RASTER_BATCH_PAGES) {
        throw new RangeError(`Raster batch must contain 1-${String(MAX_RASTER_BATCH_PAGES)} pages`);
    }
    for (const [index, target] of targets.entries()) {
        if (
            !Number.isSafeInteger(target.pageNumber) ||
            target.pageNumber < 1 ||
            (index > 0 && target.pageNumber !== targets[index - 1]!.pageNumber + 1)
        ) {
            throw new RangeError('Raster batch pages must be contiguous and ordered');
        }
        if (
            target.limits.expectedWidthPx > target.limits.maxDimensionPx ||
            target.limits.expectedHeightPx > target.limits.maxDimensionPx ||
            target.limits.expectedWidthPx * target.limits.expectedHeightPx > target.limits.maxPixels
        ) {
            throw new RangeError(`Raster batch page ${String(target.pageNumber)} exceeds limits`);
        }
        if (target.limits.scaleToFitPx !== targets[0]!.limits.scaleToFitPx) {
            throw new RangeError('Raster batch pages must share one scale-to-fit bound');
        }
    }
}

function validateBatchCrop(crop: IScanCleanupRasterBatchInput['crop']) {
    if (crop === undefined) {
        return;
    }
    for (const field of ['x', 'y', 'width', 'height'] as const) {
        const value = crop[field];
        const minimum = field === 'x' || field === 'y' ? 0 : 1;
        if (!Number.isSafeInteger(value) || value < minimum) {
            throw new TypeError(`Raster pixel crop ${field} must be a ${minimum === 0 ? 'non-negative' : 'positive'} safe integer`);
        }
    }
}

const HOST_BATCH_FREE_DISK_HEADROOM_BYTES = 64 * 1024 * 1024;
const HOST_BATCH_MAX_SCRATCH_BYTES = SCAN_CLEANUP_BATCH_MAX_RETAINED_P6_BYTES;

export interface IScanCleanupHostRasterBatchPageReceipt {
    readonly outputPath: string;
    readonly sourcePdfPath: string;
    readonly sourceRevision?: string | undefined;
    readonly sourceWitness?: IScanCleanupSourceWitness | undefined;
    readonly pageNumber: number;
    readonly backend: TScanCleanupRasterBackend;
    readonly grid: TScanCleanupRasterGrid;
    readonly box: IScanCleanupRasterBox;
    readonly roi?: IScanCleanupRasterRoi | undefined;
    readonly rotation: TScanCleanupQuarterRotation;
    readonly userUnit: number;
    readonly physicalDpi: number;
    readonly width: number;
    readonly height: number;
    readonly annotations: 'exclude' | 'include';
    readonly limits: IScanCleanupRasterRenderLimits;
}

export interface ICreateScanCleanupHostRasterBatchOptions {
    fileSystem?: Pick<IScanCleanupRasterBatchFileSystem, 'rm'> | undefined;
    resolvePageGeometry?: ((sourcePdfPath: string, pageNumber: number, signal?: AbortSignal) => Promise<IPdfPageSize | undefined>) | undefined;
    legacyDpiIncludesUserUnit?: boolean | undefined;
    hostOptions?: Omit<IScanCleanupHostRasterOptions, 'brokerRun' | 'onTerminationProof'> | undefined;
    renderHostPage?: typeof renderScanCleanupHostPage | undefined;
    getAvailableScratchBytes?: ((directory: string) => Promise<number | null>) | undefined;
    pageTimeoutMs?: number | undefined;
    maxRetainedBatchBytes?: number | undefined;
    /** Disable batch-local `pdfRasterHost` pooling (e.g. under serialized one-process leases). */
    disableHostJobPool?: boolean | undefined;
    defaultSourcePdfPath?: string | undefined;
    defaultSourceRevision?: string | undefined;
    defaultSourceWitness?: IScanCleanupSourceWitness | undefined;
    onPageRenderedReceipt?: ((receipt: IScanCleanupHostRasterBatchPageReceipt) => void) | undefined;
}

function unscaleBatchDpi(dpi: number, userUnit: number): number {
    if (userUnit === 1) {
        return dpi;
    }
    const physical = dpi / userUnit;
    const rounded = Math.round(physical);
    return Math.abs(physical - rounded) <= 1e-6 ? rounded : physical;
}

/**
 * Host-backed Scan Cleanup raster batch renderer (Op 47 exact kernel ->
 * `pdfRasterHost`). Renders one verified file at a time, reports progress per
 * verified page, renews a 3-minute per-page/inactivity deadline, checks real
 * free scratch space (a 1,024-page logical window never retains 1,024 P6 files),
 * rolls back all published targets on failure, and preserves scratch on K1
 * unproven termination.
 */
export function createScanCleanupHostRasterBatchRenderer(options: ICreateScanCleanupHostRasterBatchOptions = {}) {
    const removeFile =
        options.fileSystem?.rm ??
        ((path: string, opts: {force: boolean; recursive: boolean}) =>
            rm(path, {
                force: opts.force,
                recursive: opts.recursive,
            }));
    const resolveRenderHostPage = async (): Promise<typeof renderScanCleanupHostPage> => {
        if (options.renderHostPage !== undefined) {
            return options.renderHostPage;
        }
        const hostRasterModule = await import('@electron/features/scan-cleanup/scanCleanupHostRaster');
        return hostRasterModule.renderScanCleanupHostPage;
    };
    const getAvailableScratchBytes = options.getAvailableScratchBytes ?? readAvailableScratchBytes;
    const pageTimeoutMs = options.pageTimeoutMs ?? HOST_RASTER_BATCH_TIMEOUT_MS;
    const maxRetainedBatchBytes = options.maxRetainedBatchBytes ?? HOST_BATCH_MAX_SCRATCH_BYTES;

    return async (input: IScanCleanupRasterBatchInput): Promise<IScanCleanupRasterBatchResult[]> => {
        validateBatchCrop(input.crop);
        validateTargets(input.targets);
        input.signal.throwIfAborted();

        const outputDir = dirname(input.targets[0]!.outputPath);
        const targetFormat = input.format ?? 'ppm';
        let plannedBatchBytes = 0;
        let largestPageBytes = 0;
        for (const target of input.targets) {
            const pageBytes = target.limits.expectedWidthPx * target.limits.expectedHeightPx * 3 + 64;
            plannedBatchBytes += pageBytes;
            if (pageBytes > largestPageBytes) {
                largestPageBytes = pageBytes;
            }
        }
        // Single-file staging keeps at most one active scratch P6 alongside already
        // published targets; reject unbounded multi-gigabyte retained windows up front.
        const requiredBytes = plannedBatchBytes + largestPageBytes + HOST_BATCH_FREE_DISK_HEADROOM_BYTES;
        if (input.targets.length > 1 && plannedBatchBytes > maxRetainedBatchBytes) {
            throw new ScanCleanupInsufficientScratchError(null, requiredBytes);
        }
        const availableBytes = await getAvailableScratchBytes(outputDir);
        if (availableBytes !== null && availableBytes < requiredBytes) {
            throw new ScanCleanupInsufficientScratchError(availableBytes, requiredBytes);
        }

        const publishedPaths: string[] = [];
        const results: IScanCleanupRasterBatchResult[] = [];
        const terminationProofs: Promise<boolean>[] = [];
        let failure: unknown;
        const recordLocalProof: TTerminationProofSink = (proof) => {
            terminationProofs.push(proof);
        };
        const scopedBrokerRun = chainJobBrokerRunContext(
            chainJobBrokerRunContext(input.brokerRun, input.onTerminationProof),
            recordLocalProof,
        );
        const directProofSink =
            scopedBrokerRun === undefined ? mergeTerminationProofSinks(input.onTerminationProof, recordLocalProof) : undefined;
        let ownedBatchSessionId: number | undefined;
        let closeOwnedBatchSession:
            | ((input: {
                  sessionId: number;
                  pageOpsWasmPath?: string | null | undefined;
                  runPageOps?: import('@electron/native-tools/pdfPageOpsWorkerClient').TRunDesktopPageOps | undefined;
                  brokerRun?: IJobBrokerRunContext | undefined;
                  onTerminationProof?: TTerminationProofSink | undefined;
              }) => Promise<void>)
            | undefined;
        if (options.renderHostPage === undefined && options.hostOptions?.sessionId === undefined && input.targets.length > 1) {
            const hostRasterModule = await import('@electron/features/scan-cleanup/scanCleanupHostRaster');
            ownedBatchSessionId = hostRasterModule.allocateScanCleanupHostSessionId();
            closeOwnedBatchSession = hostRasterModule.closeScanCleanupHostSession;
        }
        let ownedBatchHostPool:
            | import('@electron/features/scan-cleanup/scanCleanupSharedHostJobPool').IScanCleanupSharedHostJobPool
            | undefined;
        if (
            options.disableHostJobPool !== true &&
            options.renderHostPage === undefined &&
            options.hostOptions?.sharedHostJob === undefined &&
            options.hostOptions?.openRasterJob === undefined &&
            input.targets.length > 1
        ) {
            const poolModule = await import('@electron/features/scan-cleanup/scanCleanupSharedHostJobPool');
            ownedBatchHostPool = poolModule.createScanCleanupSharedHostJobPool({signal: input.signal});
        }

        const rollbackPublished = () =>
            Promise.all(
                publishedPaths.map((path) =>
                    removeFile(path, {force: true, recursive: false}).catch((removeError: unknown) => {
                        input.log('warn', `Scan cleanup could not remove a raster of a failed batch: ${getErrorMessage(removeError)}`);
                    }),
                ),
            );

        const finalizeFailure = async (error: unknown, allowDeferredRollback: boolean): Promise<unknown> => {
            if (getUnprovenNativeTerminationDetail(error) === undefined) {
                await rollbackPublished();
                return error;
            }
            const marked = markUnprovenNativeTermination(
                error instanceof Error ? error : new Error(getErrorMessage(error)),
                getUnprovenNativeTerminationDetail(error) ?? 'host raster termination unproven',
            );
            if (allowDeferredRollback && terminationProofs.length > 0) {
                void Promise.all(terminationProofs)
                    .then((proven) => (proven.every(Boolean) ? rollbackPublished() : undefined))
                    .catch(() => undefined);
            }
            return marked;
        };

        let hasFailure = false;
        let disposeError: unknown;
        let hasDisposeError = false;
        let disposeProofRecorded = false;
        let completed = false;
        try {
            for (const target of input.targets) {
                input.signal.throwIfAborted();
                const pageGeometry =
                    input.pageGeometriesByPage?.get(target.pageNumber) ??
                    (await options.resolvePageGeometry?.(input.sourcePdfPath, target.pageNumber, input.signal));
                const userUnit = normalizeScanCleanupUserUnit(pageGeometry?.userUnit);
                const physicalDpi =
                    options.legacyDpiIncludesUserUnit === true ? unscaleBatchDpi(input.dpi, userUnit) : input.dpi;
                const isDerivedMediaSliceFromDetection =
                    pageGeometry !== undefined &&
                    options.legacyDpiIncludesUserUnit === true &&
                    input.renderBox === 'mediabox' &&
                    input.crop !== undefined;
                const effectiveRenderBox: 'cropbox' | 'mediabox' =
                    input.renderBox === 'mediabox' && input.crop === undefined ? 'mediabox' : 'cropbox';

                const pageTimeoutAbort = new AbortController();
                let pageTimer: NodeJS.Timeout | undefined = setTimeout(() => {
                    pageTimer = undefined;
                    pageTimeoutAbort.abort(
                        new Error(
                            `scan-cleanup host raster batch page ${String(target.pageNumber)} timed out after ${String(pageTimeoutMs)}ms without page progress`,
                        ),
                    );
                }, pageTimeoutMs);
                pageTimer.unref();
                const pageSignal = AbortSignal.any([input.signal, pageTimeoutAbort.signal]);
                const matchesDefaultSource =
                    options.defaultSourcePdfPath === undefined || input.sourcePdfPath === options.defaultSourcePdfPath;
                const effectiveSourceRevision = input.sourceRevision ?? (matchesDefaultSource ? options.defaultSourceRevision : undefined);
                const effectiveSourceWitness = input.sourceWitness ?? (matchesDefaultSource ? options.defaultSourceWitness : undefined);
                const effectiveAnnotations = input.annotations ?? 'exclude';
                let rendered;
                try {
                    const renderHostPage = await resolveRenderHostPage();
                    rendered = await renderHostPage(
                        {
                            sourcePdfPath: input.sourcePdfPath,
                            ...(effectiveSourceRevision === undefined ? {} : {sourceRevision: effectiveSourceRevision}),
                            ...(effectiveSourceWitness === undefined ? {} : {sourceWitness: effectiveSourceWitness}),
                            pageNumber: target.pageNumber,
                            outputPath: target.outputPath,
                            format: targetFormat,
                            physicalDpi,
                            renderBox: effectiveRenderBox,
                            ...(pageGeometry === undefined ? {} : {pageGeometry}),
                            ...(input.crop !== undefined && !isDerivedMediaSliceFromDetection ? {roi: input.crop} : {}),
                            limits: target.limits,
                            ...(input.limitPreset === undefined ? {} : {limitPreset: input.limitPreset}),
                            whiteRgb: [255, 255, 255],
                            annotations: effectiveAnnotations,
                            deadlineMs: pageTimeoutMs,
                            signal: pageSignal,
                            log: input.log,
                            ...(directProofSink === undefined ? {} : {onTerminationProof: directProofSink}),
                        },
                        {
                            ...options.hostOptions,
                            ...(ownedBatchSessionId === undefined ? {} : {sessionId: ownedBatchSessionId}),
                            ...(ownedBatchHostPool === undefined ? {} : {openRasterJob: ownedBatchHostPool.openRasterJob}),
                            ...(scopedBrokerRun === undefined ? {} : {brokerRun: scopedBrokerRun}),
                            ...(directProofSink === undefined ? {} : {onTerminationProof: directProofSink}),
                        },
                    );
                } finally {
                    if (pageTimer !== undefined) {
                        clearTimeout(pageTimer);
                        pageTimer = undefined;
                    }
                }
                publishedPaths.push(target.outputPath);
                if (
                    rendered.width > target.limits.maxDimensionPx ||
                    rendered.height > target.limits.maxDimensionPx ||
                    rendered.width * rendered.height > target.limits.maxPixels
                ) {
                    throw new RangeError(`PPM raster ${String(rendered.width)}x${String(rendered.height)} exceeds limits`);
                }
                options.onPageRenderedReceipt?.({
                    outputPath: target.outputPath,
                    sourcePdfPath: input.sourcePdfPath,
                    ...(effectiveSourceRevision === undefined ? {} : {sourceRevision: effectiveSourceRevision}),
                    ...(effectiveSourceWitness === undefined ? {} : {sourceWitness: effectiveSourceWitness}),
                    pageNumber: target.pageNumber,
                    backend: rendered.backend,
                    grid: rendered.grid,
                    box: rendered.box,
                    ...(rendered.roi === undefined ? {} : {roi: rendered.roi}),
                    rotation: rendered.rotation,
                    userUnit: rendered.userUnit,
                    physicalDpi: rendered.physicalDpi,
                    width: rendered.width,
                    height: rendered.height,
                    annotations: effectiveAnnotations,
                    limits: target.limits,
                });
                results.push({
                    height: rendered.height,
                    pageNumber: target.pageNumber,
                    width: rendered.width,
                });
                try {
                    input.onPageRendered?.(target.pageNumber);
                } catch (progressError) {
                    input.log(
                        'warn',
                        `Scan cleanup could not report rendered page ${String(target.pageNumber)}: ${getErrorMessage(progressError)}`,
                    );
                }
            }
            completed = true;
        } catch (error) {
            failure = error;
            hasFailure = true;
        } finally {
            if (ownedBatchSessionId !== undefined && closeOwnedBatchSession !== undefined) {
                const sessionIdToClose = ownedBatchSessionId;
                ownedBatchSessionId = undefined;
                if (getUnprovenNativeTerminationDetail(failure) === undefined) {
                    await closeOwnedBatchSession({
                        sessionId: sessionIdToClose,
                        ...(options.hostOptions?.pageOpsWasmPath === undefined
                            ? {}
                            : {pageOpsWasmPath: options.hostOptions.pageOpsWasmPath}),
                        ...(options.hostOptions?.runPageOps === undefined ? {} : {runPageOps: options.hostOptions.runPageOps}),
                    });
                }
            }
            if (ownedBatchHostPool !== undefined) {
                const proofsBeforeDispose = terminationProofs.length;
                try {
                    await ownedBatchHostPool.dispose('Scan cleanup host raster batch completed');
                } catch (error) {
                    disposeError = error;
                    hasDisposeError = true;
                }
                disposeProofRecorded = terminationProofs.length > proofsBeforeDispose;
            }
        }
        const disposeUnproven = hasDisposeError && getUnprovenNativeTerminationDetail(disposeError) !== undefined;
        if (!completed || hasFailure) {
            const effectiveError =
                disposeUnproven && getUnprovenNativeTerminationDetail(failure) === undefined ? disposeError : failure;
            const allowDeferredRollback = !disposeUnproven || disposeProofRecorded;
            throw await finalizeFailure(effectiveError, allowDeferredRollback);
        }
        if (hasDisposeError) {
            throw await finalizeFailure(disposeError, !disposeUnproven || disposeProofRecorded);
        }
        if (input.signal.aborted) {
            await rollbackPublished();
            input.signal.throwIfAborted();
        }
        return results;
    };
}
