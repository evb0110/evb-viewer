import { statfs } from 'fs/promises';
import type { IResolvedStreamingRasterHandoffBudget } from '@evb/scan-cleanup/core/streamingRasterHandoff';
import type { IScanCleanupStreamingHandoffLimits, TScanCleanupLog } from '@evb/scan-cleanup/core/types';
import { createFileBackedPdfCombineEnv } from '@contracts/pdfCombineOutputPolicy';

// PPM removes the costly PNG encode/decode step on both sides of the native
// handoff: pdftoppm writes a JPEG 2000 scan page in about a second where the
// same page spends five more seconds in deflate. The cost is scratch space.
// The estimate includes every materialized raster in the admitted batch.
const RAW_RASTER_BUDGET_FLOOR_BYTES = 512 * 1024 * 1024;
const RAW_RASTER_FREE_SPACE_SHARE = 0.25;
const RAW_RASTER_FREE_SPACE_RESERVE_BYTES = 512 * 1024 * 1024;
// The non-stream fallback writes PNG even though raw RGB is the useful common
// footprint estimate. PNG scanline filters, deflate framing, chunks and file
// allocation can make an incompressible image slightly larger than its RGB
// payload. One percent comfortably covers that bounded overhead for large
// rasters; the floor covers headers and allocation slack for small files.
const RAW_RASTER_FILE_OVERHEAD_SHARE = 0.01;
const RAW_RASTER_FILE_OVERHEAD_FLOOR_BYTES = 64 * 1024;
const COMBINE_OUTPUT_BYTES_PER_PAGE = 8 * 1024 * 1024;
const COMBINE_OUTPUT_BYTES_FLOOR = 512 * 1024 * 1024;

export interface IScanCleanupRasterHandoffPlan {
    renderDpi: number;
    /** Additional fixed-grid rasters retained alongside this page. */
    additionalRenderDpis?: readonly number[];
    /** Simultaneous raw copies of the primary render (producer/native). */
    renderCopies?: number;
    /** Scratch retained by bounded native outputs for this page. */
    additionalScratchBytes?: number;
    raster:
        | {
              dpi: number;
              width: number;
              height: number;
          }
        | undefined;
}

export async function readAvailableScratchBytes(directory: string) {
    try {
        const filesystem = await statfs(directory);
        const available = Number(filesystem.bavail) * Number(filesystem.bsize);
        return Number.isFinite(available) && available >= 0 ? available : null;
    } catch {
        return null;
    }
}

export function estimateRawRasterBytes(plans: readonly IScanCleanupRasterHandoffPlan[], residentScratchRasterCount: number) {
    const inputPageEstimates: number[] = [];
    let totalAdditionalScratchBytes = 0;
    for (const plan of plans) {
        const raster = plan.raster;
        if (
            raster === undefined ||
            !Number.isFinite(plan.renderDpi) ||
            plan.renderDpi <= 0 ||
            !Number.isFinite(raster.dpi) ||
            raster.dpi <= 0 ||
            !Number.isFinite(raster.width) ||
            raster.width <= 0 ||
            !Number.isFinite(raster.height) ||
            raster.height <= 0
        ) {
            return null;
        }
        const rasterBytesAtDpi = (dpi: number) => {
            if (!Number.isFinite(dpi) || dpi <= 0) {
                return null;
            }
            const width = Math.max(1, Math.ceil((raster.width * dpi) / raster.dpi));
            const height = Math.max(1, Math.ceil((raster.height * dpi) / raster.dpi));
            const pixelBytes = width * height * 3;
            if (!Number.isSafeInteger(pixelBytes)) {
                return null;
            }
            const fileOverheadBytes = Math.max(
                RAW_RASTER_FILE_OVERHEAD_FLOOR_BYTES,
                Math.ceil(pixelBytes * RAW_RASTER_FILE_OVERHEAD_SHARE),
            );
            const bytes = pixelBytes + fileOverheadBytes;
            return Number.isSafeInteger(bytes) ? bytes : null;
        };
        const primaryBytes = rasterBytesAtDpi(plan.renderDpi);
        const renderCopies = plan.renderCopies ?? 1;
        if (primaryBytes === null || !Number.isSafeInteger(renderCopies) || renderCopies < 1) {
            return null;
        }
        let inputPageBytes = primaryBytes * renderCopies;
        for (const dpi of plan.additionalRenderDpis ?? []) {
            const additionalBytes = rasterBytesAtDpi(dpi);
            if (additionalBytes === null) {
                return null;
            }
            inputPageBytes += additionalBytes;
        }
        const additionalScratchBytes = plan.additionalScratchBytes ?? 0;
        if (!Number.isSafeInteger(additionalScratchBytes) || additionalScratchBytes < 0 || !Number.isSafeInteger(inputPageBytes)) {
            return null;
        }
        totalAdditionalScratchBytes += additionalScratchBytes;
        if (!Number.isSafeInteger(totalAdditionalScratchBytes)) {
            return null;
        }
        inputPageEstimates.push(inputPageBytes);
    }
    inputPageEstimates.sort((left, right) => right - left);
    // Input rasters are bounded to `residentScratchRasterCount` pages in flight,
    // while `additionalScratchBytes` represents cleaned outputs retained across
    // all pages in the batch until assembly finishes.
    const residentInputBytes = inputPageEstimates
        .slice(0, Math.max(1, residentScratchRasterCount))
        .reduce((sum, pageBytes) => sum + pageBytes, 0);
    const estimatedBytes = residentInputBytes + totalAdditionalScratchBytes;
    return Number.isSafeInteger(estimatedBytes) ? estimatedBytes : null;
}

export function resolveRasterBudgetBytes(availableBytes: number | null) {
    return availableBytes === null
        ? RAW_RASTER_BUDGET_FLOOR_BYTES
        : Math.min(
              Math.max(RAW_RASTER_BUDGET_FLOOR_BYTES, Math.floor(availableBytes * RAW_RASTER_FREE_SPACE_SHARE)),
              Math.max(0, availableBytes - RAW_RASTER_FREE_SPACE_RESERVE_BYTES),
          );
}

/**
 * Free scratch space that would admit `windowBytes`.
 *
 * The budget keeps a fixed reserve off the filesystem and, above the floor,
 * never spends more than a quarter of what is free. Inverting it turns a
 * refusal into the one number a user can act on: how much space to make
 * available.
 */
export function resolveRequiredScratchBytes(windowBytes: number) {
    return windowBytes <= RAW_RASTER_BUDGET_FLOOR_BYTES
        ? windowBytes + RAW_RASTER_FREE_SPACE_RESERVE_BYTES
        : Math.ceil(windowBytes / RAW_RASTER_FREE_SPACE_SHARE);
}

export interface IScanCleanupScratchAdmission {
    admitted: boolean;
    /** Scratch occupied by the largest simultaneously active raster batch. */
    batchBytes: number | null;
    /** Fixed scratch retained by batch outputs and the final merge. */
    mergeWorkingSetBytes: number;
    /** Combined estimate used for admission, or null when it is unmeasurable. */
    estimatedBytes: number | null;
    budgetBytes: number;
    availableBytes: number | null;
    /** Free scratch that would admit the combined estimate. */
    requiredBytes: number | null;
}

/**
 * Admit a run whose batch rasters remain on disk until a later merge.
 *
 * The raster handoff itself is bounded, but a streaming run also retains every
 * completed child PDF and needs a working copy while qpdf assembles them. Keep
 * that fixed merge requirement beside the largest child batch so a run cannot
 * spend the space that its final merge still needs.
 */
export async function resolveScanCleanupScratchAdmission(
    batchBytes: number | null,
    mergeWorkingSetBytes: number,
    scratch: string,
    getAvailableScratchBytes: typeof readAvailableScratchBytes,
): Promise<IScanCleanupScratchAdmission> {
    const availableBytes = await getAvailableScratchBytes(scratch);
    const budgetBytes = resolveRasterBudgetBytes(availableBytes);
    const estimatedBytes =
        batchBytes === null ||
        !Number.isSafeInteger(mergeWorkingSetBytes) ||
        mergeWorkingSetBytes < 0 ||
        !Number.isSafeInteger(batchBytes) ||
        batchBytes < 0 ||
        batchBytes > Number.MAX_SAFE_INTEGER - mergeWorkingSetBytes
            ? null
            : batchBytes + mergeWorkingSetBytes;
    // An unreadable filesystem is an unknown, not a measured shortfall. Keep
    // the existing fail-open behavior used by raster handoff and detection.
    if (availableBytes === null || estimatedBytes === null || estimatedBytes <= budgetBytes) {
        return {
            admitted: true,
            batchBytes,
            mergeWorkingSetBytes,
            estimatedBytes,
            budgetBytes,
            availableBytes,
            requiredBytes: null,
        };
    }
    return {
        admitted: false,
        batchBytes,
        mergeWorkingSetBytes,
        estimatedBytes,
        budgetBytes,
        availableBytes,
        requiredBytes: resolveRequiredScratchBytes(estimatedBytes),
    };
}

export interface IScanCleanupStagedWindowAdmission {
    admitted: boolean;
    /** Pages that may be staged at once. Zero only when nothing must be staged. */
    windowPages: number;
    /**
     * Scratch the selected window occupies, or the smallest window when
     * refused. Null when the pages cannot be measured at all.
     */
    windowBytes: number | null;
    budgetBytes: number;
    availableBytes: number | null;
    /** What whole-document staging would have cost. Diagnostics only. */
    wholeDocumentBytes: number | null;
    /** Free scratch that would admit the smallest safe window. */
    requiredBytes: number | null;
}

/**
 * Choose how many page rasters may be staged at once.
 *
 * Admission is a question about one bounded window, never about the document:
 * a long document is processed by replaying that window, so its length changes
 * how long detection runs and not whether it may run. Scratch pressure narrows
 * the window — and with it the producer's concurrency — until only one page
 * fits; below that the run is genuinely out of space and says so.
 */
export async function resolveStagedRasterWindow(
    plans: readonly IScanCleanupRasterHandoffPlan[],
    requestedWindowPages: number,
    scratch: string,
    getAvailableScratchBytes: typeof readAvailableScratchBytes,
): Promise<IScanCleanupStagedWindowAdmission> {
    const availableBytes = await getAvailableScratchBytes(scratch);
    const budgetBytes = resolveRasterBudgetBytes(availableBytes);
    const wholeDocumentBytes = estimateRawRasterBytes(plans, plans.length);
    if (plans.length === 0) {
        return {
            admitted: true,
            windowPages: 0,
            windowBytes: 0,
            budgetBytes,
            availableBytes,
            wholeDocumentBytes,
            requiredBytes: null,
        };
    }
    const ceiling = Math.max(1, Math.min(Math.floor(requestedWindowPages), plans.length));
    for (let windowPages = ceiling; windowPages >= 1; windowPages -= 1) {
        const windowBytes = estimateRawRasterBytes(plans, windowPages);
        if (windowBytes !== null && windowBytes <= budgetBytes) {
            return {
                admitted: true,
                windowPages,
                windowBytes,
                budgetBytes,
                availableBytes,
                wholeDocumentBytes,
                requiredBytes: null,
            };
        }
    }
    const smallestWindowBytes = estimateRawRasterBytes(plans, 1);
    if (smallestWindowBytes === null) {
        // Nothing here says the space is short: the geometry of at least one
        // page could not be measured, so no window has a cost to compare. A
        // refusal would be a storage figure the caller invented, and the run
        // would be blocked over an unknown. The narrowest window is admitted
        // instead, which is the same single-page footprint an unmeasurable
        // handoff already falls back to.
        return {
            admitted: true,
            windowPages: 1,
            windowBytes: null,
            budgetBytes,
            availableBytes,
            wholeDocumentBytes,
            requiredBytes: null,
        };
    }
    return {
        admitted: false,
        windowPages: 1,
        windowBytes: smallestWindowBytes,
        budgetBytes,
        availableBytes,
        wholeDocumentBytes,
        requiredBytes: resolveRequiredScratchBytes(smallestWindowBytes),
    };
}

export async function resolveRasterHandoff(
    plans: readonly IScanCleanupRasterHandoffPlan[],
    scratch: string,
    getAvailableScratchBytes: typeof readAvailableScratchBytes,
    residentScratchRasterCount = plans.length,
) {
    const estimatedBytes = estimateRawRasterBytes(plans, residentScratchRasterCount);
    if (estimatedBytes === null) {
        return {
            format: 'png' as const,
            estimatedBytes: null,
            budgetBytes: null,
        };
    }
    const availableBytes = await getAvailableScratchBytes(scratch);
    const budgetBytes = resolveRasterBudgetBytes(availableBytes);
    return {
        format: estimatedBytes > budgetBytes ? ('png' as const) : ('ppm' as const),
        estimatedBytes,
        budgetBytes,
    };
}

export function resolveCombineOutputByteCap(outputPageCount: number) {
    return Math.max(COMBINE_OUTPUT_BYTES_FLOOR, outputPageCount * COMBINE_OUTPUT_BYTES_PER_PAGE);
}

/** Cleaned output is written to a file, bounded by the run's own byte budget. */
export function resolveScanCleanupCombineEnv(outputPageCount: number) {
    return createFileBackedPdfCombineEnv({
        maxPages: outputPageCount,
        maxOutputBytes: resolveCombineOutputByteCap(outputPageCount),
    });
}

// Rasterizing a page is the pipeline's dominant cost and each one holds a full
// page bitmap, so the pages move through a fixed number of workers the runtime
// policy sizes rather than all at once.
export function logRasterHandoff(log: TScanCleanupLog, scope: string, handoff: Awaited<ReturnType<typeof resolveRasterHandoff>>) {
    const mib = (bytes: number) => `${Math.ceil(bytes / (1024 * 1024))} MiB`;
    const footprint =
        handoff.estimatedBytes === null ? 'unknown footprint' : `${mib(handoff.estimatedBytes)} estimated simultaneous scratch footprint`;
    const budget = handoff.budgetBytes === null ? '' : ` against a ${mib(handoff.budgetBytes)} scratch budget`;
    log('debug', `Scan cleanup ${scope} raster handoff uses ${handoff.format.toUpperCase()} (${footprint}${budget})`);
}

const DEFAULT_STREAMING_MAX_IN_FLIGHT_BYTES = 512 * 1024 * 1024;
const MAX_DISK_DERIVED_IN_FLIGHT_BYTES = 1024 * 1024 * 1024;
const MAX_CONSUMER_SCALED_IN_FLIGHT_BYTES = 2 * 1024 * 1024 * 1024;
const DEFAULT_MIN_CHUNK_PAGES = 4;
const DEFAULT_MAX_CHUNK_PAGES = 8;
const DEFAULT_CONSUMER_SCALED_MAX_CHUNK_PAGES = 24;
const DEFAULT_MAX_IN_FLIGHT_PAGES = 32;
const DEFAULT_CONSUMER_SCALED_MAX_IN_FLIGHT_PAGES = 48;

function normalizePositiveInteger(value: number | undefined, fallback: number) {
    if (value === undefined || !Number.isFinite(value)) {
        return fallback;
    }
    return Math.max(1, Math.floor(value));
}

export interface IScanCleanupConcurrentCpuPartition {
    producerConcurrency: number;
    sidecarMaxThreads: number;
    totalCpuTokens: number;
}

/**
 * Partition a broker-admitted CPU budget between concurrent `pdftoppm`
 * producers (bounded by `maxProducers` from process/memory admission) and the
 * native `evb-scan-cleanup` Rayon pool so `producerConcurrency + sidecarMaxThreads`
 * stays within the granted CPU budget on multi-core hosts while keeping both
 * stages runnable at 1 on 1-CPU budgets.
 */
export function partitionScanCleanupCpuBudget(cpuBudget: number, maxProducers = cpuBudget): IScanCleanupConcurrentCpuPartition {
    const budget = normalizePositiveInteger(cpuBudget, 1);
    const producerCap = normalizePositiveInteger(maxProducers, budget);
    if (budget <= 1) {
        return {
            producerConcurrency: 1,
            sidecarMaxThreads: 1,
            totalCpuTokens: 1,
        };
    }
    const producerConcurrency = Math.max(1, Math.min(producerCap, budget - 1));
    const sidecarMaxThreads = Math.max(1, budget - producerConcurrency);
    return {
        producerConcurrency,
        sidecarMaxThreads,
        totalCpuTokens: producerConcurrency + sidecarMaxThreads,
    };
}

/**
 * Derive page-count and disk-byte bounds for the conversion producer-consumer
 * handoff from runtime concurrency and scratch volume availability.
 */
export function resolveStreamingRasterHandoffBudget(input: {
    availableScratchBytes: number | null;
    rasterConcurrency: number;
    /** Optional consumer worker concurrency (e.g. WASM sidecar threads) so chunks keep all workers saturated. */
    consumerConcurrency?: number;
    totalPages: number;
    serializeStages?: boolean;
    overrides?: IScanCleanupStreamingHandoffLimits;
}): IResolvedStreamingRasterHandoffBudget {
    const totalPages = Math.max(1, Math.floor(input.totalPages));
    const producerConcurrency = normalizePositiveInteger(input.rasterConcurrency, 1);
    const defaultChunkPages =
        input.consumerConcurrency !== undefined
            ? Math.max(
                  DEFAULT_MIN_CHUNK_PAGES,
                  Math.min(
                      DEFAULT_CONSUMER_SCALED_MAX_CHUNK_PAGES,
                      Math.max(producerConcurrency, normalizePositiveInteger(input.consumerConcurrency, 1)) * 3,
                  ),
              )
            : Math.max(DEFAULT_MIN_CHUNK_PAGES, Math.min(DEFAULT_MAX_CHUNK_PAGES, producerConcurrency * 2));
    const requestedChunkPages = normalizePositiveInteger(input.overrides?.maxChunkPages, defaultChunkPages);
    const inFlightCeiling =
        input.consumerConcurrency !== undefined ? DEFAULT_CONSUMER_SCALED_MAX_IN_FLIGHT_PAGES : DEFAULT_MAX_IN_FLIGHT_PAGES;
    const defaultInFlightPages = Math.min(inFlightCeiling, Math.max(requestedChunkPages, requestedChunkPages * 2));
    const maxInFlightPages = Math.min(totalPages, normalizePositiveInteger(input.overrides?.maxInFlightPages, defaultInFlightPages));
    const maxChunkPages = Math.min(maxInFlightPages, requestedChunkPages);
    const minChunkPages =
        input.serializeStages === true || input.overrides?.maxChunkPages !== undefined || totalPages <= maxChunkPages
            ? undefined
            : Math.min(maxChunkPages, Math.max(2, producerConcurrency));
    const scratchBudgetBytes = resolveRasterBudgetBytes(input.availableScratchBytes);
    const maxDiskDerivedBytes =
        input.consumerConcurrency !== undefined ? MAX_CONSUMER_SCALED_IN_FLIGHT_BYTES : MAX_DISK_DERIVED_IN_FLIGHT_BYTES;
    const derivedInFlightBytes =
        input.availableScratchBytes === null
            ? DEFAULT_STREAMING_MAX_IN_FLIGHT_BYTES
            : Math.max(1, Math.min(maxDiskDerivedBytes, scratchBudgetBytes));
    const maxInFlightBytes = normalizePositiveInteger(input.overrides?.maxInFlightBytes, derivedInFlightBytes);
    return {
        producerConcurrency: Math.min(producerConcurrency, maxInFlightPages),
        maxChunkPages,
        ...(minChunkPages === undefined ? {} : { minChunkPages }),
        maxInFlightPages,
        maxInFlightBytes,
        ...(input.serializeStages === true ? { serializeStages: true } : {}),
    };
}
