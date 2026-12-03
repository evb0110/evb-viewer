import type {TOcrScanCleanupMode} from '@contracts/scan-cleanup/ocrPreprocessing';
import type {IJobResourceVector} from '@electron/resources/jobBroker';
import {ScanCleanupEngineError} from '@electron/features/scan-cleanup/engine/scanCleanupEngineProtocol';

const MIB = 1024 * 1024;
const GIB = 1024 * MIB;

/** Maximum Rayon threads Host B may use (D04: never more than 4). */
export const SCAN_CLEANUP_ENGINE_MAX_THREADS = 4;

/** K7 per-thread resident memory charge added on top of Host A when Rayon Host B runs (measured: Rayon 4 adds 78-89 MiB). */
export const SCAN_CLEANUP_ENGINE_THREAD_RESIDENT_BYTES = 32 * MIB;

/**
 * D05 high-water recycling threshold: terminate and await worker exit after a
 * call when Wasm linear memory exceeds 256 MiB (keeps 300 DPI letter warm at
 * ~145 MiB, recycles 600 DPI ~530 MiB and larger).
 */
export const SCAN_CLEANUP_ENGINE_HIGH_WATER_LINEAR_MEMORY_BYTES = 256 * MIB;

/** D06 admission ceiling: refuse pages whose predicted linear memory exceeds 3 GiB. */
export const SCAN_CLEANUP_ENGINE_MAX_LINEAR_MEMORY_BYTES = 3 * GIB;

/** D06 predicted linear memory per pixel for single-plane outputs (measured 15.9 B/px at 45 MP). */
export const SCAN_CLEANUP_ENGINE_LINEAR_BYTES_PER_PIXEL_SINGLE_PLANE = 16;

/** D06 predicted linear memory per pixel for layered final outputs (measured 27 B/px at 45 MP). */
export const SCAN_CLEANUP_ENGINE_LINEAR_BYTES_PER_PIXEL_LAYERED_FINAL = 29;

/**
 * D06 predicted linear memory per pixel for auxiliary raster attachments
 * (`analysis`, trusted MRC masks/backgrounds, detail base rasters): decoded
 * grayscale/RGBA buffer cost rather than a full page-cleanup workspace.
 */
export const SCAN_CLEANUP_ENGINE_LINEAR_BYTES_PER_PIXEL_AUXILIARY = 4;

/** Maximum continuous-tone/mixed pixel count used when budgeting layered final conversion lanes. */
const SCAN_CLEANUP_LAYERED_FINAL_MAX_PIXELS = 80_000_000;

/** Base resident overhead for one Wasm scan-cleanup OCR preprocessing call. */
export const SCAN_CLEANUP_OCR_PREPROCESS_BASE_RESIDENT_BYTES = 32 * MIB;

/** Resident bytes per pixel charged for OCR preprocessing modes. */
export const SCAN_CLEANUP_OCR_PREPROCESS_BYTES_PER_PIXEL: Readonly<Record<TOcrScanCleanupMode, number>> = {
    clean: 40,
    'polarity-only': 16,
};

/** Resident overhead and per-pixel charge for final layered renders (1,415 MiB at 45 MP vs 1,330 MiB measured). */
export const SCAN_CLEANUP_FINAL_LAYERED_BASE_RESIDENT_BYTES = 128 * MIB;
export const SCAN_CLEANUP_FINAL_LAYERED_BYTES_PER_PIXEL = 30;

export function predictScanCleanupEngineLinearMemoryBytes(input: {
    pixelCount: number;
    auxiliaryPixelCount?: number;
    layeredFinalOutput?: boolean;
    attachmentBytes?: number;
}): number {
    const pixelCount = Number.isFinite(input.pixelCount) ? Math.max(0, input.pixelCount) : 0;
    const auxiliaryPixelCount = Number.isFinite(input.auxiliaryPixelCount) ? Math.max(0, input.auxiliaryPixelCount ?? 0) : 0;
    const attachmentBytes = Number.isFinite(input.attachmentBytes) ? Math.max(0, input.attachmentBytes ?? 0) : 0;
    const bytesPerPixel = input.layeredFinalOutput
        ? SCAN_CLEANUP_ENGINE_LINEAR_BYTES_PER_PIXEL_LAYERED_FINAL
        : SCAN_CLEANUP_ENGINE_LINEAR_BYTES_PER_PIXEL_SINGLE_PLANE;
    return Math.ceil(
        pixelCount * bytesPerPixel + auxiliaryPixelCount * SCAN_CLEANUP_ENGINE_LINEAR_BYTES_PER_PIXEL_AUXILIARY + attachmentBytes,
    );
}

export function assertScanCleanupEngineLinearMemoryWithinBound(input: {
    pixelCount: number;
    auxiliaryPixelCount?: number;
    layeredFinalOutput?: boolean;
    attachmentBytes?: number;
}): number {
    const predictedBytes = predictScanCleanupEngineLinearMemoryBytes(input);
    if (predictedBytes > SCAN_CLEANUP_ENGINE_MAX_LINEAR_MEMORY_BYTES) {
        const predictedMiB = Math.round(predictedBytes / MIB);
        const limitMiB = Math.round(SCAN_CLEANUP_ENGINE_MAX_LINEAR_MEMORY_BYTES / MIB);
        throw new ScanCleanupEngineError(
            'ENGINE_MEMORY_BOUND',
            `Scan-cleanup page predicted linear memory (${predictedMiB} MiB) exceeds the ${limitMiB} MiB Wasm admission bound`,
        );
    }
    return predictedBytes;
}

/**
 * Estimates resident memory for one Wasm scan-cleanup page call (base worker +
 * linear memory workspace), capped at the D06 admission ceiling plus base
 * overhead.
 */
export function estimateScanCleanupEnginePageResidentBytes(input: {
    pixelCount: number;
    auxiliaryPixelCount?: number;
    layeredFinalOutput?: boolean;
    attachmentBytes?: number;
}): number {
    const pixelCount = Number.isFinite(input.pixelCount) ? Math.max(0, input.pixelCount) : 0;
    const auxiliaryPixelCount = Number.isFinite(input.auxiliaryPixelCount) ? Math.max(0, input.auxiliaryPixelCount ?? 0) : 0;
    const attachmentBytes = Number.isFinite(input.attachmentBytes) ? Math.max(0, input.attachmentBytes ?? 0) : 0;
    const maxResidentBytes = SCAN_CLEANUP_ENGINE_MAX_LINEAR_MEMORY_BYTES + SCAN_CLEANUP_FINAL_LAYERED_BASE_RESIDENT_BYTES;
    const estimatedBytes = input.layeredFinalOutput
        ? Math.ceil(
              SCAN_CLEANUP_FINAL_LAYERED_BASE_RESIDENT_BYTES +
                  pixelCount * SCAN_CLEANUP_FINAL_LAYERED_BYTES_PER_PIXEL +
                  auxiliaryPixelCount * SCAN_CLEANUP_ENGINE_LINEAR_BYTES_PER_PIXEL_AUXILIARY +
                  attachmentBytes,
          )
        : Math.ceil(
              SCAN_CLEANUP_FINAL_LAYERED_BASE_RESIDENT_BYTES +
                  predictScanCleanupEngineLinearMemoryBytes({
                      pixelCount,
                      auxiliaryPixelCount,
                      layeredFinalOutput: false,
                      attachmentBytes,
                  }),
          );
    return Math.min(maxResidentBytes, estimatedBytes);
}

/**
 * Bounds concurrent in-flight Wasm page calls by BOTH CPU tokens AND the
 * enclosing broker lease's memory budget (minus any overlapping producer
 * reservation) divided by the per-page Wasm memory cost, always admitting at
 * least 1 page so a single large page can still run.
 */
export function resolveScanCleanupEngineMemoryBoundedConcurrency(input: {
    cpuTokens: number;
    leaseResidentBytes: number;
    perPageResidentBytes: number;
    reservedResidentBytes?: number;
}): number {
    const cpuLimit = Number.isFinite(input.cpuTokens) ? Math.max(1, Math.floor(input.cpuTokens)) : 1;
    if (
        !Number.isFinite(input.leaseResidentBytes) ||
        input.leaseResidentBytes <= 0 ||
        !Number.isFinite(input.perPageResidentBytes) ||
        input.perPageResidentBytes <= 0
    ) {
        return cpuLimit;
    }
    const reservedBytes =
        input.reservedResidentBytes !== undefined && Number.isFinite(input.reservedResidentBytes)
            ? Math.max(0, input.reservedResidentBytes)
            : 0;
    const availableBytes = Math.max(0, input.leaseResidentBytes - reservedBytes);
    const memoryLimit = Math.max(1, Math.floor(availableBytes / input.perPageResidentBytes));
    return Math.max(1, Math.min(cpuLimit, memoryLimit));
}

/**
 * Budgets raster producers and Wasm cleanup lanes together under the desktop
 * conversion broker lease, bounded cleanly to broker capacity while preserving
 * one visible-preview raster slot of bulk memory headroom.
 */
export function resolveScanCleanupConversionLeaseResidentBytes(input: {
    capacity: Readonly<IJobResourceVector>;
    rasterConcurrency: number;
    rasterSlotResidentBytes: number;
    rasterMaxPixels: number;
    wasmLanes: number;
    mayProduceLayeredFinalOutput: boolean;
    serializeStages: boolean;
    pageCount?: number;
    liveMemoryHeadroomBytes?: number;
}): number {
    const pageLimit =
        input.pageCount !== undefined && Number.isFinite(input.pageCount) && input.pageCount > 0
            ? Math.max(1, Math.floor(input.pageCount))
            : undefined;
    const rawRasterConcurrency = Number.isFinite(input.rasterConcurrency) ? Math.max(1, Math.floor(input.rasterConcurrency)) : 1;
    const rasterConcurrency = pageLimit !== undefined ? Math.min(rawRasterConcurrency, pageLimit) : rawRasterConcurrency;
    const rasterSlotBytes = Number.isFinite(input.rasterSlotResidentBytes) ? Math.max(0, input.rasterSlotResidentBytes) : 0;
    const rasterMaxPixels = Number.isFinite(input.rasterMaxPixels) ? Math.max(0, input.rasterMaxPixels) : 0;
    const rawWasmLanes = Number.isFinite(input.wasmLanes) ? Math.max(1, Math.floor(input.wasmLanes)) : 1;
    const wasmLanes = pageLimit !== undefined ? Math.min(rawWasmLanes, pageLimit) : rawWasmLanes;
    const rasterProducerBytes = rasterConcurrency * rasterSlotBytes;
    const wasmPerLaneBytes = input.mayProduceLayeredFinalOutput
        ? resolveScanCleanupEngineLayeredRenderResources({
              pixelCount: Math.min(rasterMaxPixels, SCAN_CLEANUP_LAYERED_FINAL_MAX_PIXELS),
              threads: 1,
              capacity: input.capacity,
          }).estimatedResidentBytes
        : Math.min(
              input.capacity.estimatedResidentBytes,
              estimateScanCleanupEnginePageResidentBytes({
                  pixelCount: rasterMaxPixels,
                  layeredFinalOutput: false,
              }),
          );
    const wasmTotalBytes = wasmLanes * wasmPerLaneBytes;
    const combinedBytes = input.serializeStages ? Math.max(rasterProducerBytes, wasmTotalBytes) : rasterProducerBytes + wasmTotalBytes;
    const maxBulkResidentBytes = Math.max(rasterSlotBytes, input.capacity.estimatedResidentBytes - rasterSlotBytes);
    const staticBounded = Math.min(input.capacity.estimatedResidentBytes, Math.min(maxBulkResidentBytes, combinedBytes));
    if (
        input.liveMemoryHeadroomBytes !== undefined &&
        Number.isFinite(input.liveMemoryHeadroomBytes) &&
        input.liveMemoryHeadroomBytes > 0 &&
        staticBounded > input.liveMemoryHeadroomBytes
    ) {
        const overlappingSinglePageBytes = rasterSlotBytes + wasmPerLaneBytes;
        const minimumSinglePageBytes = Math.max(rasterSlotBytes, wasmPerLaneBytes);
        if (input.liveMemoryHeadroomBytes >= overlappingSinglePageBytes) {
            return Math.floor(input.liveMemoryHeadroomBytes);
        }
        return Math.min(staticBounded, minimumSinglePageBytes);
    }
    return staticBounded;
}

/**
 * Broker resource vector for one Wasm OCR preprocessing call:
 * 0 native processes, I/O weight 1, CPU tokens equal to threads (clamped to
 * `SCAN_CLEANUP_ENGINE_MAX_THREADS = 4` and broker capacity), and resident
 * memory equal to Host A's charge plus 32 MiB per Rayon thread when Host B
 * (`threads >= 2`) runs.
 */
export function resolveScanCleanupEngineOcrPreprocessResources(input: {
    pixelCount: number;
    mode: TOcrScanCleanupMode;
    cleanupThreads: number;
    capacity: Readonly<IJobResourceVector>;
}): IJobResourceVector {
    const requestedThreads = Number.isFinite(input.cleanupThreads)
        ? Math.max(1, Math.min(SCAN_CLEANUP_ENGINE_MAX_THREADS, Math.floor(input.cleanupThreads)))
        : 1;
    const grantedThreads = Math.min(input.capacity.cpuTokens, requestedThreads);
    const threadOverheadBytes = grantedThreads >= 2 ? grantedThreads * SCAN_CLEANUP_ENGINE_THREAD_RESIDENT_BYTES : 0;
    const pixelCount = Number.isFinite(input.pixelCount) ? Math.max(0, input.pixelCount) : 0;
    const estimatedBytes = Math.ceil(
        SCAN_CLEANUP_OCR_PREPROCESS_BASE_RESIDENT_BYTES +
            pixelCount * SCAN_CLEANUP_OCR_PREPROCESS_BYTES_PER_PIXEL[input.mode] +
            threadOverheadBytes,
    );
    return {
        cpuTokens: grantedThreads,
        estimatedResidentBytes: Math.min(input.capacity.estimatedResidentBytes, estimatedBytes),
        nativeProcesses: 0,
        ioWeight: Math.min(1, input.capacity.ioWeight),
    };
}

/**
 * Broker resource vector for one Wasm layered final render call:
 * 0 native processes, I/O weight 1, CPU tokens equal to threads (capped at 4),
 * and 128 MiB + 30 B/px resident memory plus 32 MiB per Rayon thread when
 * Host B (`threads >= 2`) runs.
 */
export function resolveScanCleanupEngineLayeredRenderResources(input: {
    pixelCount: number;
    threads?: number;
    capacity: Readonly<IJobResourceVector>;
}): IJobResourceVector {
    const requestedThreads =
        input.threads !== undefined && Number.isFinite(input.threads)
            ? Math.max(1, Math.min(SCAN_CLEANUP_ENGINE_MAX_THREADS, Math.floor(input.threads)))
            : 1;
    const grantedThreads = Math.min(input.capacity.cpuTokens, requestedThreads);
    const threadOverheadBytes = grantedThreads >= 2 ? grantedThreads * SCAN_CLEANUP_ENGINE_THREAD_RESIDENT_BYTES : 0;
    const pixelCount = Number.isFinite(input.pixelCount) ? Math.max(0, input.pixelCount) : 0;
    const estimatedBytes = Math.ceil(
        SCAN_CLEANUP_FINAL_LAYERED_BASE_RESIDENT_BYTES + pixelCount * SCAN_CLEANUP_FINAL_LAYERED_BYTES_PER_PIXEL + threadOverheadBytes,
    );
    return {
        cpuTokens: grantedThreads,
        estimatedResidentBytes: Math.min(input.capacity.estimatedResidentBytes, estimatedBytes),
        nativeProcesses: 0,
        ioWeight: Math.min(1, input.capacity.ioWeight),
    };
}
