import type {IScanCleanupOptions, TScanCleanupOutputModeSetting} from '@contracts/scan-cleanup/electronApiScanCleanup';
import {SCAN_CLEANUP_MAX_BILEVEL_PIXELS, SCAN_CLEANUP_MAX_DIMENSION_PX} from '@contracts/scan-cleanup/inputLimits';
import {estimatePdfRasterPageResources, resolvePdfRasterOpenLimits, type IPdfRasterPageComplexity} from '@electron/pdf/pdfRasterHost';
import {mainJobBroker, resolveBatchLeaseCeiling, type IJobResourceVector} from '@electron/resources/jobBroker';
import {
    SCAN_CLEANUP_MAX_CONTINUOUS_TONE_PIXELS,
    resolveScanCleanupMatchedCanvasMaxPixels,
} from '@evb/scan-cleanup/core/policy/effectiveOptions';
import {partitionScanCleanupCpuBudget} from '@evb/scan-cleanup/core/resolveRasterHandoff';

const SCAN_CLEANUP_RASTER_BYTES_PER_PIXEL = 4;
const HOST_RASTER_MAX_DECODED_IMAGE_SURCHARGE_BYTES = 128 * 1024 * 1024;

export type TScanCleanupRasterBudgetOptions = Pick<
    IScanCleanupOptions,
    'outputMode' | 'pageOverrides' | 'pageOverrideDefaults' | 'preserveOriginalQuality'
>;

export interface IScanCleanupRasterAdmissionPolicy {
    rasterConcurrency: number;
    /** Partitioned Rayon thread cap for Wasm scan-cleanup worker execution. */
    sidecarThreads?: number;
    /** Total broker CPU tokens admitted for the bulk Scan Cleanup lease. */
    cpuTokens?: number;
    /** Total broker native process slots admitted (producers + concurrent sidecar when overlapping). */
    nativeProcesses?: number;
    /** Broker I/O weight admitted for bulk conversion while keeping interactive headroom. */
    ioWeight?: number;
    /**
     * True when the broker budget leaves only 1 CPU token or 1 process slot
     * after reserving interactive headroom, so producers and the sidecar must run
     * sequentially rather than overlapping.
     */
    serializeStages?: boolean;
    /** The per-page pixel cap paired with the broker's resident-byte reserve. */
    rasterMaxPixels?: number;
    /**
     * Host memory the native tool sizes its page workers from. Without it the
     * tool assumes a 4 GiB machine and analyzes a scanned book one page at a time.
     */
    totalRamBytes?: number;
}

/**
 * Return the largest raster a page can actually resolve to under the
 * document's settings. `resolveScanCleanupMatchedCanvasMaxPixels` deliberately
 * treats Auto as continuous tone because it plans the shared canvas; broker
 * admission has to be more conservative because Auto may resolve an individual
 * page to B&W, and a page override can do the same in an otherwise tonal book.
 */
export function resolveScanCleanupRasterMaxPixels(options?: TScanCleanupRasterBudgetOptions) {
    const configuredModes: TScanCleanupOutputModeSetting[] = [
        options?.preserveOriginalQuality === true ? 'color' : (options?.outputMode ?? 'auto'),
        ...(options?.pageOverrideDefaults?.outputModeOverride === undefined ? [] : [options.pageOverrideDefaults.outputModeOverride]),
        ...Object.values(options?.pageOverrides ?? {}).flatMap((override) =>
            override.outputModeOverride === undefined ? [] : [override.outputModeOverride],
        ),
    ];
    const matchedCanvasMaxPixels = resolveScanCleanupMatchedCanvasMaxPixels(configuredModes);
    const mayResolveBilevel = configuredModes.some((mode) => mode === 'auto' || mode === 'bw');
    return Math.max(matchedCanvasMaxPixels, mayResolveBilevel ? SCAN_CLEANUP_MAX_BILEVEL_PIXELS : SCAN_CLEANUP_MAX_CONTINUOUS_TONE_PIXELS);
}

/**
 * The broker protects decoded output surfaces shared by concurrent Electron
 * jobs, so it reserves four RGBA bytes for every pixel in the largest canvas the
 * configured modes can admit.
 */
export function resolveScanCleanupRasterSlotResidentBytes(options?: TScanCleanupRasterBudgetOptions, rasterMaxPixels?: number) {
    return (rasterMaxPixels ?? resolveScanCleanupRasterMaxPixels(options)) * SCAN_CLEANUP_RASTER_BYTES_PER_PIXEL;
}

export function resolveScanCleanupRasterAdmissionPolicy(
    capacity: IJobResourceVector = mainJobBroker.getSnapshot().capacity,
    options?: TScanCleanupRasterBudgetOptions,
    logicalCpus?: number,
    admissionOptions?: {overlapSidecarProcess?: boolean; preferComputeLanes?: boolean},
): IScanCleanupRasterAdmissionPolicy {
    const configuredRasterMaxPixels = resolveScanCleanupRasterMaxPixels(options);
    const capacityRasterMaxPixels = Math.floor(capacity.estimatedResidentBytes / SCAN_CLEANUP_RASTER_BYTES_PER_PIXEL);
    const rasterMaxPixels = Math.max(1, Math.min(configuredRasterMaxPixels, capacityRasterMaxPixels));
    const rasterSlotResidentBytes = resolveScanCleanupRasterSlotResidentBytes(options, rasterMaxPixels);
    const batchCeiling = resolveBatchLeaseCeiling(capacity);
    const brokerCpuBudget = batchCeiling.cpuTokens;
    const hostCpuLimit =
        logicalCpus !== undefined && Number.isFinite(logicalCpus) && logicalCpus > 0
            ? Math.max(1, Math.floor(logicalCpus) - 1)
            : brokerCpuBudget;
    const cpuBudget = Math.max(1, Math.min(brokerCpuBudget, hostCpuLimit));
    const brokerProcessBudget = batchCeiling.nativeProcesses;
    const brokerResidentBytesBudget = Math.max(rasterSlotResidentBytes, capacity.estimatedResidentBytes - rasterSlotResidentBytes);
    const memoryProducerCap = Math.max(1, Math.floor(brokerResidentBytesBudget / rasterSlotResidentBytes));
    const ioWeight = Math.min(4, batchCeiling.ioWeight);
    const serializeStages = cpuBudget <= 1 || brokerProcessBudget <= 1;
    if (serializeStages) {
        return {
            rasterConcurrency: 1,
            sidecarThreads: cpuBudget,
            cpuTokens: Math.min(capacity.cpuTokens, cpuBudget),
            nativeProcesses: Math.min(capacity.nativeProcesses, 1),
            ioWeight: Math.min(capacity.ioWeight, ioWeight),
            serializeStages: true,
            rasterMaxPixels,
        };
    }
    const overlapSidecarProcess = admissionOptions?.overlapSidecarProcess === true;
    const producerProcessCap = overlapSidecarProcess ? Math.max(1, brokerProcessBudget - 1) : brokerProcessBudget;
    const rawMaxProducers = Math.max(1, Math.min(producerProcessCap, memoryProducerCap));
    const maxProducers =
        !overlapSidecarProcess && admissionOptions?.preferComputeLanes === true && cpuBudget >= 4
            ? Math.min(rawMaxProducers, 2)
            : rawMaxProducers;
    const partition = partitionScanCleanupCpuBudget(cpuBudget, maxProducers);
    return {
        rasterConcurrency: partition.producerConcurrency,
        sidecarThreads: partition.sidecarMaxThreads,
        cpuTokens: Math.min(capacity.cpuTokens, partition.totalCpuTokens),
        nativeProcesses: Math.min(brokerProcessBudget, partition.producerConcurrency + (overlapSidecarProcess ? 1 : 0)),
        ioWeight: Math.min(capacity.ioWeight, ioWeight),
        serializeStages: false,
        rasterMaxPixels,
    };
}

/**
 * Estimates resident memory for one Scan Cleanup host raster page using the
 * shared `estimatePdfRasterPageResources` model from `pdfRasterHost.ts` (and
 * I1 complexity when available).
 */
export function estimateScanCleanupHostPageResidentBytes(input: {
    rasterMaxPixels: number;
    complexity?: IPdfRasterPageComplexity | undefined;
}): number {
    const normalizedMaxPixels = Math.max(1, Math.min(Math.trunc(input.rasterMaxPixels), SCAN_CLEANUP_MAX_BILEVEL_PIXELS));
    const limits = resolvePdfRasterOpenLimits({
        maxPixels: normalizedMaxPixels,
        maxDimensionPx: SCAN_CLEANUP_MAX_DIMENSION_PX,
    });
    const effectiveComplexity: IPdfRasterPageComplexity = input.complexity ?? {
        pagePixels: normalizedMaxPixels,
        hasTransparencyGroup: true,
        inventoryComplete: false,
        largestImagesDecodedBytes: [HOST_RASTER_MAX_DECODED_IMAGE_SURCHARGE_BYTES, HOST_RASTER_MAX_DECODED_IMAGE_SURCHARGE_BYTES],
    };
    return estimatePdfRasterPageResources(limits, effectiveComplexity).estimatedResidentBytes;
}

export function resolveScanCleanupHostLeaseResidentBytes(input: {
    capacityBytes: number;
    options?: IScanCleanupOptions | undefined;
    rasterMaxPixels?: number | undefined;
    complexity?: IPdfRasterPageComplexity | undefined;
}): number {
    const effectiveRasterMaxPixels =
        input.rasterMaxPixels ??
        resolveScanCleanupRasterAdmissionPolicy(
            {...mainJobBroker.getSnapshot().capacity, estimatedResidentBytes: input.capacityBytes},
            input.options,
        ).rasterMaxPixels ??
        resolveScanCleanupRasterMaxPixels(input.options);
    const hostPageBytes = estimateScanCleanupHostPageResidentBytes({
        rasterMaxPixels: effectiveRasterMaxPixels,
        complexity: input.complexity,
    });
    const slotBytes = Math.max(resolveScanCleanupRasterSlotResidentBytes(input.options, effectiveRasterMaxPixels), hostPageBytes);
    return Math.min(input.capacityBytes, slotBytes);
}

export function resolveScanCleanupHostRasterAdmissionPolicy(
    capacity: IJobResourceVector,
    options?: IScanCleanupOptions,
    logicalCpus?: number,
    totalRamBytes?: number,
    complexity?: IPdfRasterPageComplexity,
): IScanCleanupRasterAdmissionPolicy {
    const base = resolveScanCleanupRasterAdmissionPolicy(capacity, options, logicalCpus, {
        overlapSidecarProcess: true,
    });
    const effectiveRasterMaxPixels = base.rasterMaxPixels ?? resolveScanCleanupRasterMaxPixels(options);
    const hostSlotBytes = Math.max(
        resolveScanCleanupRasterSlotResidentBytes(options, effectiveRasterMaxPixels),
        estimateScanCleanupHostPageResidentBytes({
            rasterMaxPixels: effectiveRasterMaxPixels,
            complexity,
        }),
    );
    const boundedSlotBytes = Math.min(capacity.estimatedResidentBytes, hostSlotBytes);
    const brokerResidentBytesBudget = Math.max(boundedSlotBytes, capacity.estimatedResidentBytes - boundedSlotBytes);
    const memoryProducerCap = Math.max(1, Math.floor(brokerResidentBytesBudget / Math.max(1, boundedSlotBytes)));
    const boundedConcurrency = Math.max(1, Math.min(base.rasterConcurrency, memoryProducerCap));
    if (boundedConcurrency === base.rasterConcurrency) {
        const effectiveProcesses = Math.min(capacity.nativeProcesses, base.nativeProcesses ?? base.rasterConcurrency);
        return {
            ...base,
            nativeProcesses: effectiveProcesses,
            serializeStages: base.serializeStages === true || effectiveProcesses < 2,
            ...(totalRamBytes === undefined ? {} : {totalRamBytes}),
        };
    }
    const cpuBudget = Math.max(1, base.cpuTokens ?? base.rasterConcurrency);
    const partition = partitionScanCleanupCpuBudget(cpuBudget, boundedConcurrency);
    const desiredProcesses = base.serializeStages === true ? partition.producerConcurrency : partition.producerConcurrency + 1;
    const effectiveProcesses = Math.min(capacity.nativeProcesses, base.nativeProcesses ?? desiredProcesses, desiredProcesses);
    return {
        ...base,
        rasterConcurrency: partition.producerConcurrency,
        sidecarThreads: partition.sidecarMaxThreads,
        cpuTokens: Math.min(capacity.cpuTokens, partition.totalCpuTokens),
        nativeProcesses: effectiveProcesses,
        serializeStages: base.serializeStages === true || effectiveProcesses < 2,
        ...(totalRamBytes === undefined ? {} : {totalRamBytes}),
    };
}
