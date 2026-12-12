import { stat, statfs } from 'fs/promises';
import { clamp } from 'es-toolkit/math';
import type { IHostResourceProfileSnapshot } from '@contracts/hostResourceProfile';
import { IMAGE_EXPORT_MAX_NETPBM_READ_BYTES, type IExportPageSize } from '@pdf-core/imageExportResolution';
import type { IJobResourceVector } from '@electron/resources/jobBroker';
export { IMAGE_EXPORT_MAX_NETPBM_READ_BYTES } from '@pdf-core/imageExportResolution';
export type { IExportPageSize } from '@pdf-core/imageExportResolution';

const MIB = 1024 * 1024;
const GIB = 1024 * MIB;
export const IMAGE_EXPORT_MAX_PAGE_FILE_BYTES = 512 * MIB;
export const IMAGE_EXPORT_MAX_STAGED_BYTES = 2 * GIB;
const IMAGE_EXPORT_RASTER_SESSION_OVERHEAD_BYTES = 16 * MIB;
const IMAGE_EXPORT_DEFAULT_RASTER_SCRATCH_BYTES = 1024 * MIB;
const IMAGE_EXPORT_CONSTRAINED_BROKER_RESIDENT_BYTES = 2 * GIB;
const IMAGE_EXPORT_DEFAULT_PER_TASK_RESIDENT_BYTES = 512 * MIB;
const IMAGE_EXPORT_DEFAULT_MAX_CONCURRENCY = 12;
const POINTS_PER_INCH = 72;

export interface IResolveImageExportConcurrencyOptions {
    capacity: IJobResourceVector;
    hostProfile?: Pick<IHostResourceProfileSnapshot, 'logicalCpus' | 'totalRamBytes' | 'tier' | 'performanceMode'> | null;
    perTaskResidentBytes?: number;
    perTaskIoWeight?: number;
    maxConcurrency?: number;
}

/**
 * Sizes concurrent image-export page work from the main job broker capacity
 * and host profile: bounded to 1 on constrained 2-core / 4 GiB or low-tier
 * hosts, scaling smoothly on 8-32 core hosts without oversubscribing RAM,
 * native processes, or I/O slots.
 */
export function resolveImageExportConcurrency({
    capacity,
    hostProfile = null,
    perTaskResidentBytes = IMAGE_EXPORT_DEFAULT_PER_TASK_RESIDENT_BYTES,
    perTaskIoWeight = 1,
    maxConcurrency = IMAGE_EXPORT_DEFAULT_MAX_CONCURRENCY,
}: IResolveImageExportConcurrencyOptions) {
    const safeMaxConcurrency = Math.max(1, Math.floor(maxConcurrency));
    if (
        hostProfile &&
        (hostProfile.tier === 'low' ||
            hostProfile.performanceMode === 'low' ||
            hostProfile.logicalCpus <= 2 ||
            (hostProfile.totalRamBytes > 0 && hostProfile.totalRamBytes <= 4 * GIB))
    ) {
        return 1;
    }

    if (capacity.cpuTokens <= 2 || capacity.estimatedResidentBytes <= IMAGE_EXPORT_CONSTRAINED_BROKER_RESIDENT_BYTES) {
        return 1;
    }

    const safePerTaskBytes = Math.max(1, perTaskResidentBytes);
    const safePerTaskIoWeight = Math.max(1, perTaskIoWeight);
    // Reserve one CPU token for interactive UI/main-process responsiveness.
    const cpuBound = Math.max(1, Math.floor(capacity.cpuTokens) - 1);
    const processBound = Math.max(1, Math.floor(capacity.nativeProcesses));
    const memoryBound = Math.max(1, Math.floor(capacity.estimatedResidentBytes / safePerTaskBytes));
    const ioBound = Math.max(1, Math.floor(capacity.ioWeight / safePerTaskIoWeight));

    return clamp(Math.min(cpuBound, processBound, memoryBound, ioBound), 1, safeMaxConcurrency);
}

/**
 * Maximum number of exported file paths returned through one IPC result.
 * Matches the contract collection budget so an oversized export is refused
 * instead of shipping an unbounded path array to the renderer.
 */
const IMAGE_EXPORT_MAX_OUTPUT_PATHS = 100_000;
export const IMAGE_EXPORT_OUTPUT_BUDGET_ERROR_NAME = 'ImageExportOutputBudgetError';

export class ImageExportOutputBudgetError extends RangeError {
    public constructor(pathCount: number) {
        super(`Image export produced ${pathCount} output paths, exceeding the output-path budget of ${IMAGE_EXPORT_MAX_OUTPUT_PATHS}`);
        this.name = IMAGE_EXPORT_OUTPUT_BUDGET_ERROR_NAME;
    }
}

export function assertImageExportOutputPathBudget(paths: readonly string[] | number) {
    const pathCount = typeof paths === 'number' ? paths : paths.length;
    if (pathCount > IMAGE_EXPORT_MAX_OUTPUT_PATHS) {
        throw new ImageExportOutputBudgetError(pathCount);
    }
}

function estimateSinglePageOutputBytes(renderDpi: number, pageSize: IExportPageSize): number | null {
    if (
        !Number.isFinite(renderDpi) ||
        renderDpi <= 0 ||
        !Number.isFinite(pageSize.widthPts) ||
        pageSize.widthPts <= 0 ||
        !Number.isFinite(pageSize.heightPts) ||
        pageSize.heightPts <= 0
    ) {
        return null;
    }

    const widthPx = Math.max(1, Math.ceil((pageSize.widthPts * renderDpi) / POINTS_PER_INCH));
    const heightPx = Math.max(1, Math.ceil((pageSize.heightPts * renderDpi) / POINTS_PER_INCH));
    const rawPageBytes = widthPx * heightPx * 4;
    if (!Number.isFinite(rawPageBytes) || rawPageBytes <= 0) {
        return IMAGE_EXPORT_MAX_PAGE_FILE_BYTES;
    }
    return Math.min(IMAGE_EXPORT_MAX_PAGE_FILE_BYTES, rawPageBytes);
}

function estimateSinglePagePnmBytes(renderDpi: number, pageSize: IExportPageSize): number | null {
    if (
        !Number.isFinite(renderDpi) ||
        renderDpi <= 0 ||
        !Number.isFinite(pageSize.widthPts) ||
        pageSize.widthPts <= 0 ||
        !Number.isFinite(pageSize.heightPts) ||
        pageSize.heightPts <= 0
    ) {
        return null;
    }

    const widthPx = Math.max(1, Math.ceil((pageSize.widthPts * renderDpi) / POINTS_PER_INCH));
    const heightPx = Math.max(1, Math.ceil((pageSize.heightPts * renderDpi) / POINTS_PER_INCH));
    const rawPnmBytes = widthPx * heightPx * 3 + 64;
    if (!Number.isFinite(rawPnmBytes) || rawPnmBytes <= 0) {
        return IMAGE_EXPORT_MAX_NETPBM_READ_BYTES;
    }
    return Math.min(IMAGE_EXPORT_MAX_NETPBM_READ_BYTES, rawPnmBytes);
}

function resolveMaxPageOutputBytes(renderDpi: number, pageSizes: readonly IExportPageSize[]): number | null {
    if (!Number.isFinite(renderDpi) || renderDpi <= 0 || pageSizes.length === 0) {
        return null;
    }
    let maxPageBytes = 0;
    for (const pageSize of pageSizes) {
        const estimated = estimateSinglePageOutputBytes(renderDpi, pageSize);
        if (estimated !== null && estimated > maxPageBytes) {
            maxPageBytes = estimated;
        }
    }
    return maxPageBytes > 0 ? maxPageBytes : null;
}

function resolvePeakPagePnmBytes(renderDpi: number, pageSizes: readonly IExportPageSize[]): number {
    if (!Number.isFinite(renderDpi) || renderDpi <= 0 || pageSizes.length === 0) {
        return IMAGE_EXPORT_MAX_NETPBM_READ_BYTES;
    }
    let peakPnmBytes = 0;
    for (const pageSize of pageSizes) {
        const estimated = estimateSinglePagePnmBytes(renderDpi, pageSize);
        if (estimated !== null && estimated > peakPnmBytes) {
            peakPnmBytes = estimated;
        }
    }
    return peakPnmBytes > 0 ? peakPnmBytes : IMAGE_EXPORT_MAX_NETPBM_READ_BYTES;
}

export function estimateImageExportStagedBytes(pageCount: number, renderDpi: number, pageSizes: readonly IExportPageSize[]) {
    if (!Number.isSafeInteger(pageCount) || pageCount < 1) {
        return IMAGE_EXPORT_MAX_STAGED_BYTES;
    }
    const maxPageBytes = resolveMaxPageOutputBytes(renderDpi, pageSizes);
    if (maxPageBytes === null) {
        return IMAGE_EXPORT_MAX_STAGED_BYTES;
    }
    if (pageSizes.length < pageCount) {
        return Math.min(IMAGE_EXPORT_MAX_STAGED_BYTES, maxPageBytes * pageCount);
    }
    let peakWindowBytes = 0;
    for (let start = 0; start < pageSizes.length; start += pageCount) {
        const end = Math.min(pageSizes.length, start + pageCount);
        let windowBytes = 0;
        for (let index = start; index < end; index += 1) {
            windowBytes += estimateSinglePageOutputBytes(renderDpi, pageSizes[index]!) ?? maxPageBytes;
            if (windowBytes >= IMAGE_EXPORT_MAX_STAGED_BYTES) {
                return IMAGE_EXPORT_MAX_STAGED_BYTES;
            }
        }
        if (windowBytes > peakWindowBytes) {
            peakWindowBytes = windowBytes;
        }
    }
    return Math.min(IMAGE_EXPORT_MAX_STAGED_BYTES, peakWindowBytes);
}

/**
 * Estimates the full retained destination output across ALL planned render
 * windows (without clamping the entire export to one window's 2 GiB cap).
 * Each page is sized from its actual width x height (capped at 512 MiB/page),
 * and each individual window's output stays bounded by the 2 GiB per-window limit.
 */
export function estimateImageExportDestinationOutputBytes(
    pageCount: number,
    windowMaxPages: number,
    renderDpi: number,
    pageSizes: readonly IExportPageSize[],
) {
    const safePageCount = Number.isSafeInteger(pageCount) && pageCount > 0 ? pageCount : 1;
    const safeWindowPages = Math.min(safePageCount, Math.max(1, Math.trunc(windowMaxPages)));
    const maxPageBytes = resolveMaxPageOutputBytes(renderDpi, pageSizes);
    if (maxPageBytes === null) {
        const windowCount = Math.ceil(safePageCount / safeWindowPages);
        const totalBytes = windowCount * IMAGE_EXPORT_MAX_STAGED_BYTES;
        return Number.isSafeInteger(totalBytes) ? totalBytes : Number.MAX_SAFE_INTEGER;
    }

    if (pageSizes.length < safePageCount) {
        const fullWindowCount = Math.floor(safePageCount / safeWindowPages);
        const remainderPages = safePageCount % safeWindowPages;
        const fullWindowBytes = Math.min(IMAGE_EXPORT_MAX_STAGED_BYTES, maxPageBytes * safeWindowPages);
        const remainderWindowBytes = remainderPages > 0 ? Math.min(IMAGE_EXPORT_MAX_STAGED_BYTES, maxPageBytes * remainderPages) : 0;
        const totalBytes = fullWindowCount * fullWindowBytes + remainderWindowBytes;
        return Number.isSafeInteger(totalBytes) ? totalBytes : Number.MAX_SAFE_INTEGER;
    }

    let totalBytes = 0;
    for (let start = 0; start < safePageCount; start += safeWindowPages) {
        const end = Math.min(safePageCount, start + safeWindowPages);
        let windowBytes = 0;
        for (let index = start; index < end; index += 1) {
            windowBytes += estimateSinglePageOutputBytes(renderDpi, pageSizes[index]!) ?? maxPageBytes;
            if (windowBytes >= IMAGE_EXPORT_MAX_STAGED_BYTES) {
                windowBytes = IMAGE_EXPORT_MAX_STAGED_BYTES;
                break;
            }
        }
        totalBytes += windowBytes;
        if (!Number.isSafeInteger(totalBytes)) {
            return Number.MAX_SAFE_INTEGER;
        }
    }
    return totalBytes;
}

export interface IImageExportVolumeBudgetInput {
    pageCount: number;
    renderDpi: number;
    pageSizes: readonly IExportPageSize[];
    windowMaxPages: number;
    multiPageTiff?: boolean;
    backupSiblingBytes?: number;
    derivedViewSourceBytes?: number;
    maxRasterScratchBytes?: number;
}

export interface IImageExportVolumeBudgets {
    opfsAndDownloadBytes: number;
    retainedRasterPagesBytes: number;
    retainedTiffPagesBytes: number;
    encodedWindowBytes: number;
    combiningWriterBytes: number;
    backupSiblingBytes: number;
    destinationOutputBytes: number;
    scratchBytes: number;
    destinationBytes: number;
}

/**
 * Splits a nominal render chunk into sub-windows when byte admission demands
 * fewer concurrent P6 pages in scratch (OPFS spool + download + retained P6s
 * <= raster scratch budget and <= 2 GiB render-window staged limit). Always
 * admits at least one page per sub-window.
 */
export function splitPlannedPagesForRenderWindow<T extends { pnmBytes: number }>(
    pages: readonly T[],
    options: {
        maxWindowPages?: number;
        maxRasterScratchBytes?: number;
        maxWindowStagedBytes?: number;
        sessionOverheadBytes?: number;
    } = {},
): T[][] {
    if (pages.length === 0) {
        return [];
    }
    const maxWindowPages = Math.max(1, Math.trunc(options.maxWindowPages ?? pages.length));
    const maxRasterScratchBytes = Math.max(1, Math.trunc(options.maxRasterScratchBytes ?? IMAGE_EXPORT_DEFAULT_RASTER_SCRATCH_BYTES));
    const maxWindowStagedBytes = Math.max(1, Math.trunc(options.maxWindowStagedBytes ?? IMAGE_EXPORT_MAX_STAGED_BYTES));
    const sessionOverheadBytes = Math.max(0, Math.trunc(options.sessionOverheadBytes ?? IMAGE_EXPORT_RASTER_SESSION_OVERHEAD_BYTES));

    const windows: T[][] = [];
    let currentWindow: T[] = [];
    let accumulatedPnmBytes = 0;

    for (const page of pages) {
        const pageBytes = Math.max(0, Math.trunc(page.pnmBytes));
        const requiredRasterScratch = pageBytes * 2 + sessionOverheadBytes + accumulatedPnmBytes;
        const projectedStagedBytes = accumulatedPnmBytes + pageBytes;
        if (
            currentWindow.length > 0 &&
            (currentWindow.length >= maxWindowPages ||
                requiredRasterScratch > maxRasterScratchBytes ||
                projectedStagedBytes > maxWindowStagedBytes)
        ) {
            windows.push(currentWindow);
            currentWindow = [];
            accumulatedPnmBytes = 0;
        }
        currentWindow.push(page);
        accumulatedPnmBytes += pageBytes;
    }
    if (currentWindow.length > 0) {
        windows.push(currentWindow);
    }
    return windows;
}

export function estimateImageExportVolumeBudgets(input: IImageExportVolumeBudgetInput): IImageExportVolumeBudgets {
    const safePageCount = Number.isSafeInteger(input.pageCount) && input.pageCount > 0 ? input.pageCount : 1;
    const maxWindowPages = Math.min(safePageCount, Math.max(1, Math.trunc(input.windowMaxPages)));
    const maxRasterScratchBytes = Math.max(
        IMAGE_EXPORT_RASTER_SESSION_OVERHEAD_BYTES,
        Math.trunc(input.maxRasterScratchBytes ?? IMAGE_EXPORT_DEFAULT_RASTER_SCRATCH_BYTES),
    );
    const peakPagePnmBytes = resolvePeakPagePnmBytes(input.renderDpi, input.pageSizes);

    const opfsAndDownloadBytes = Math.min(maxRasterScratchBytes, peakPagePnmBytes * 2 + IMAGE_EXPORT_RASTER_SESSION_OVERHEAD_BYTES);
    const retainedCapacity = Math.max(0, maxRasterScratchBytes - opfsAndDownloadBytes);
    let retainedRasterPagesBytes: number;
    let encodedWindowBytes: number;
    let destinationOutputBytes: number;
    const maxPageOutputBytes = resolveMaxPageOutputBytes(input.renderDpi, input.pageSizes);
    if (input.pageSizes.length >= safePageCount && maxPageOutputBytes !== null) {
        const plannedEntries = Array.from({ length: safePageCount }, (_, index) => {
            const size = input.pageSizes[index]!;
            return {
                pnmBytes: estimateSinglePagePnmBytes(input.renderDpi, size) ?? peakPagePnmBytes,
                outputBytes: estimateSinglePageOutputBytes(input.renderDpi, size) ?? maxPageOutputBytes,
            };
        });
        const actualWindows = splitPlannedPagesForRenderWindow(plannedEntries, {
            maxWindowPages,
            maxRasterScratchBytes,
            maxWindowStagedBytes: IMAGE_EXPORT_MAX_STAGED_BYTES,
            sessionOverheadBytes: IMAGE_EXPORT_RASTER_SESSION_OVERHEAD_BYTES,
        });
        let peakRetainedRaster = 0;
        let peakEncodedWindow = 0;
        let totalDestinationOutput = 0;
        for (const windowPages of actualWindows) {
            let windowPnmSum = 0;
            let windowLastPnm = 0;
            let windowOutputSum = 0;
            for (const page of windowPages) {
                windowPnmSum += page.pnmBytes;
                windowLastPnm = page.pnmBytes;
                windowOutputSum += page.outputBytes;
            }
            const windowRetained = Math.min(retainedCapacity, Math.max(0, windowPnmSum - windowLastPnm));
            const windowEncoded = Math.min(IMAGE_EXPORT_MAX_STAGED_BYTES, windowOutputSum);
            if (windowRetained > peakRetainedRaster) {
                peakRetainedRaster = windowRetained;
            }
            if (windowEncoded > peakEncodedWindow) {
                peakEncodedWindow = windowEncoded;
            }
            totalDestinationOutput += windowEncoded;
        }
        retainedRasterPagesBytes = peakRetainedRaster;
        encodedWindowBytes = peakEncodedWindow;
        destinationOutputBytes = Number.isSafeInteger(totalDestinationOutput) ? totalDestinationOutput : Number.MAX_SAFE_INTEGER;
    } else {
        const admittedWindowPages =
            peakPagePnmBytes > 0
                ? Math.max(1, Math.min(maxWindowPages, 1 + Math.floor(retainedCapacity / peakPagePnmBytes)))
                : maxWindowPages;
        retainedRasterPagesBytes = Math.min(retainedCapacity, Math.max(0, admittedWindowPages - 1) * peakPagePnmBytes);
        encodedWindowBytes = estimateImageExportStagedBytes(admittedWindowPages, input.renderDpi, input.pageSizes);
        destinationOutputBytes = estimateImageExportDestinationOutputBytes(
            safePageCount,
            admittedWindowPages,
            input.renderDpi,
            input.pageSizes,
        );
    }
    const retainedTiffPagesBytes = input.multiPageTiff ? encodedWindowBytes : 0;
    const combiningWriterBytes = input.multiPageTiff ? encodedWindowBytes : 0;
    const backupSiblingBytes = Math.max(0, Math.trunc(input.backupSiblingBytes ?? 0));
    const derivedViewBytes =
        input.derivedViewSourceBytes !== undefined && input.derivedViewSourceBytes > 0
            ? Math.trunc(input.derivedViewSourceBytes) + IMAGE_EXPORT_RASTER_SESSION_OVERHEAD_BYTES
            : 0;
    const scratchBytes =
        opfsAndDownloadBytes +
        retainedRasterPagesBytes +
        (input.multiPageTiff ? retainedTiffPagesBytes : encodedWindowBytes) +
        derivedViewBytes;
    const destinationBytes = destinationOutputBytes + combiningWriterBytes + backupSiblingBytes;

    return {
        opfsAndDownloadBytes,
        retainedRasterPagesBytes,
        retainedTiffPagesBytes,
        encodedWindowBytes,
        combiningWriterBytes,
        backupSiblingBytes,
        destinationOutputBytes,
        scratchBytes,
        destinationBytes,
    };
}

async function areDirectoriesOnSameVolume(firstDirectory: string, secondDirectory: string): Promise<boolean> {
    try {
        const [firstStat, secondStat] = await Promise.all([
            stat(firstDirectory, { bigint: true }),
            stat(secondDirectory, { bigint: true }),
        ]);
        if (firstStat.dev === undefined || secondStat.dev === undefined) {
            return true;
        }
        return firstStat.dev === secondStat.dev;
    } catch {
        return true;
    }
}

export async function assertImageExportVolumeFreeSpace(
    scratchDirectory: string,
    outputDirectory: string,
    budgets: Pick<IImageExportVolumeBudgets, 'scratchBytes' | 'destinationBytes'>,
) {
    if (await areDirectoriesOnSameVolume(scratchDirectory, outputDirectory)) {
        await assertImageExportFreeSpace(outputDirectory, budgets.scratchBytes + budgets.destinationBytes);
        return;
    }
    await assertImageExportFreeSpace(scratchDirectory, budgets.scratchBytes);
    await assertImageExportFreeSpace(outputDirectory, budgets.destinationBytes);
}

export async function assertImageExportFreeSpace(directory: string, projectedBytes: number) {
    let availableBytes: number;
    try {
        const filesystem = await statfs(directory);
        availableBytes = Number(filesystem.bavail) * Number(filesystem.bsize);
    } catch {
        return;
    }
    if (Number.isFinite(availableBytes) && availableBytes < projectedBytes) {
        throw new RangeError(
            `Image export does not have enough free space for projected staging: requires ${projectedBytes} bytes, but only ${availableBytes} bytes are available`,
        );
    }
}

export async function validateRenderedImagePageFiles(
    pageFiles: Array<{
        page: number;
        path: string;
    }>,
) {
    let renderedBytes = 0;
    for (const pageFile of pageFiles) {
        const fileStat = await stat(pageFile.path);
        if (fileStat.size > IMAGE_EXPORT_MAX_PAGE_FILE_BYTES) {
            throw new RangeError(`Rendered page ${pageFile.page} exceeds the 512 MiB file limit`);
        }
        renderedBytes += fileStat.size;
        if (renderedBytes > IMAGE_EXPORT_MAX_STAGED_BYTES) {
            throw new RangeError('Rendered image chunk exceeds the 2 GiB scratch limit');
        }
    }
}

/** Add one staged file to an accumulator shared by the required scope. */
export async function addStagedImageFileBytes(currentBytes: number, path: string, errorMessage: string) {
    const nextBytes = currentBytes + (await stat(path)).size;
    if (nextBytes > IMAGE_EXPORT_MAX_STAGED_BYTES) {
        throw new RangeError(errorMessage);
    }
    return nextBytes;
}
