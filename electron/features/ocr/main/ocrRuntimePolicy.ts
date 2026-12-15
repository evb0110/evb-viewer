import { stat } from 'node:fs/promises';
import { join } from 'node:path';
import { clamp } from 'es-toolkit/math';
import type { IOcrSearchablePdfOptions } from '@contracts/electronApiOcr';
import type { IHostResourceProfileSnapshot } from '@contracts/hostResourceProfile';
import { HOST_TIER_LOW_RAM_MAX_GIB, isConstrainedHostMemory } from '@contracts/hostResourceProfile';
import { type TOcrModelCode, withOcrModelSublanguages } from '@contracts/ocrLanguages';
import { parseBoundedEnvInt } from '@contracts/resourcePolicies';
import type { TOcrScanCleanupMode } from '@contracts/scan-cleanup/ocrPreprocessing';
import { readPnmSize } from '@ocr-core/ppmRaster';
import type { TOcrEngineImageInput } from '@electron/features/ocr/main/ocrEngineHostProtocol';
import {
    getScanCleanupEngineIdentitySync,
    resolveScanCleanupEngineOcrPreprocessResources,
    SCAN_CLEANUP_ENGINE_MAX_THREADS,
    SCAN_CLEANUP_OCR_PREPROCESS_BASE_RESIDENT_BYTES,
    SCAN_CLEANUP_OCR_PREPROCESS_BYTES_PER_PIXEL,
} from '@electron/features/scan-cleanup/public/scanCleanupEngine';
import type { IJobResourceVector } from '@electron/resources/jobBroker';
import { getHostResourceProfileSnapshot } from '@electron/resources/hostResourceProfile';
import { runtimeConfig } from '@electron/runtimeConfig';

const MIB = 1024 * 1024;
const GIB = 1024 * MIB;
const LOW_MEMORY_BYTES = HOST_TIER_LOW_RAM_MAX_GIB * GIB;
// A host with at most 4 GiB recognizes one page at a time, whatever its tier.
const SINGLE_LANE_MAX_MEMORY_BYTES = 4 * GIB;
const BASE_NORMAL_PAGE_SLOTS = 3;
const LOW_MEMORY_PAGE_SLOTS = 2;
const LOW_TIER_AUTO_PAGE_SLOTS = 2;
const LOW_TIER_MULTI_LANE_MIN_CPUS = 4;
const NORMAL_RENDERED_PAGE_BYTES = 33_660_000;
/**
 * A warm engine keeps each model it read about two and a half times over:
 * the file Tesseract was handed and the networks it built from it.
 */
export const OCR_LANE_MODEL_BYTES_FACTOR = 2.5;
/** The engine's WebAssembly heap before a page: code, stacks and Tesseract's own tables. */
export const OCR_LANE_BASE_WASM_HEAP_BYTES = 192 * MIB;
/** Tesseract's working images of one page pixel: color, gray, binary and the line images. */
export const OCR_LANE_WASM_HEAP_BYTES_PER_PIXEL = 12;
/**
 * Recycle an OCR engine worker cleanly between pages once its retained
 * WebAssembly linear memory exceeds this cap (e.g. after a large foldout),
 * returning the grown heap to the OS without interrupting active OCR.
 */
export const OCR_ENGINE_WASM_HEAP_RECYCLE_BYTES = 512 * MIB;
/** Base resident overhead for one Wasm scan-cleanup OCR preprocessing invocation. */
export const OCR_PREPROCESS_BASE_RESIDENT_BYTES = SCAN_CLEANUP_OCR_PREPROCESS_BASE_RESIDENT_BYTES;
/** Decoded working raster bytes per pixel for OCR preprocessing modes. */
export const OCR_PREPROCESS_BYTES_PER_PIXEL: Readonly<Record<TOcrScanCleanupMode, number>> = SCAN_CLEANUP_OCR_PREPROCESS_BYTES_PER_PIXEL;

export interface IOcrRuntimePolicy {
    globalPageSlots: number;
    modelDownloadConcurrency: number;
}

/** Maximum intra-page threads granted to one OCR engine lane on multi-core hosts. */
export const OCR_ENGINE_MAX_THREADS = 4;

export interface IOcrPageConcurrency {
    lanes: number;
    cleanupThreads: number;
    engineThreads: number;
}

function getCpuSlotCount(logicalCpus: number) {
    return Math.max(1, Math.floor(logicalCpus * 0.75));
}

function getMemorySlotCount(memoryBytes: number) {
    if (memoryBytes <= 0) {
        return BASE_NORMAL_PAGE_SLOTS;
    }

    const memoryBudgetRatio = memoryBytes >= 32 * GIB ? 0.18 : memoryBytes >= 16 * GIB ? 0.12 : 0.08;
    return Math.max(1, Math.floor((memoryBytes * memoryBudgetRatio) / NORMAL_RENDERED_PAGE_BYTES));
}

function getLowTierPageSlots(profile: IHostResourceProfileSnapshot) {
    return profile.performanceMode === 'auto' &&
        !isConstrainedHostMemory(profile.totalRamBytes) &&
        profile.logicalCpus >= LOW_TIER_MULTI_LANE_MIN_CPUS
        ? Math.min(LOW_TIER_AUTO_PAGE_SLOTS, getCpuSlotCount(profile.logicalCpus))
        : 1;
}

function getLaneCeiling(profile: IHostResourceProfileSnapshot) {
    return profile.totalRamBytes > 0 && profile.totalRamBytes <= SINGLE_LANE_MAX_MEMORY_BYTES ? 1 : Math.max(1, profile.logicalCpus);
}

/**
 * Page lanes scale with cores and memory alone; the job broker then charges
 * each lane what its engine really holds, so lanes that do not fit wait.
 *
 * A low tier gets 2 lanes only when Performance mode is Auto, RAM is above
 * 4 GiB and the host has at least 4 logical CPUs; any other low tier,
 * including an explicit Low mode, gets 1. Hosts with at most 4 GiB stay at
 * 1 lane through the lane ceiling, which also bounds `OCR_GLOBAL_PAGE_SLOTS`.
 */
export function resolveOcrRuntimePolicy(profile: IHostResourceProfileSnapshot, env: NodeJS.ProcessEnv): IOcrRuntimePolicy {
    const isLowTier = profile.tier === 'low';
    const laneCeiling = getLaneCeiling(profile);
    const defaultGlobalPageSlots = isLowTier
        ? getLowTierPageSlots(profile)
        : profile.totalRamBytes > 0 && profile.totalRamBytes < LOW_MEMORY_BYTES
          ? LOW_MEMORY_PAGE_SLOTS
          : Math.min(getCpuSlotCount(profile.logicalCpus), getMemorySlotCount(profile.totalRamBytes));
    const globalPageSlots = parseBoundedEnvInt(env.OCR_GLOBAL_PAGE_SLOTS, {
        fallback: clamp(defaultGlobalPageSlots, 1, laneCeiling),
        min: 1,
        max: laneCeiling,
    });
    const configuredModelDownloadConcurrency = runtimeConfig.ocrModelDownloadConcurrency;
    const modelDownloadConcurrency = configuredModelDownloadConcurrency || (isLowTier ? 1 : 3);

    return {
        globalPageSlots,
        modelDownloadConcurrency,
    };
}

export function getOcrRuntimePolicy() {
    return resolveOcrRuntimePolicy(getHostResourceProfileSnapshot(), process.env);
}

/**
 * Pages one desktop OCR job recognizes at once, the worker threads each
 * page's Wasm cleanup may use, and the intra-page threads each Tesseract lane
 * may use. Multi-lane jobs keep `cleanupThreads = 1` (Host A) so preprocessing
 * never cuts Tesseract recognition lanes; single-lane clean jobs grant up to
 * `min(cpuTokens, 4)` threads for Rayon Host B. When a job has fewer pages
 * than the host's CPU budget (`min(globalPageSlots, cpuTokens)`), each active
 * OCR lane receives `floor(budget / lanes)` threads (capped at
 * `OCR_ENGINE_MAX_THREADS`) so 1–4 page jobs saturate performance cores.
 */
export function resolveOcrPageConcurrency(input: {
    globalPageSlots: number;
    cpuTokens: number;
    maxPageConcurrency: number;
    maxConcurrentPassesPerPage?: number;
    hasScanCleanupEngine?: boolean;
    hasThreadedOcrEngine?: boolean;
    preprocessingMode: IOcrSearchablePdfOptions['preprocessingMode'];
}): IOcrPageConcurrency {
    const globalPageSlots = Math.max(1, Math.floor(input.globalPageSlots));
    const cpuTokens = Math.max(1, Math.floor(input.cpuTokens));
    const maxPageConcurrency = Math.max(1, Math.floor(input.maxPageConcurrency));
    const passesPerPage = Math.max(1, Math.floor(input.maxConcurrentPassesPerPage ?? 1));
    const budget = Math.max(1, Math.min(globalPageSlots, cpuTokens));
    const lanes = Math.max(1, Math.min(budget, maxPageConcurrency));
    const hasThreadedEngine =
        input.hasScanCleanupEngine !== undefined
            ? input.hasScanCleanupEngine
            : (() => {
                  const identity = getScanCleanupEngineIdentitySync();
                  return identity !== null && identity.modules.threads !== null;
              })();
    const cleanupThreads =
        lanes === 1 && hasThreadedEngine && input.preprocessingMode === 'clean' ? Math.min(cpuTokens, SCAN_CLEANUP_ENGINE_MAX_THREADS) : 1;
    const allowThreadedOcr = input.hasThreadedOcrEngine ?? true;
    const concurrentEnginePasses = Math.max(lanes, Math.min(budget, lanes * passesPerPage));
    const engineThreads = allowThreadedOcr ? clamp(Math.floor(budget / concurrentEnginePasses), 1, OCR_ENGINE_MAX_THREADS) : 1;
    return {
        lanes,
        cleanupThreads,
        engineThreads,
    };
}

/**
 * Broker resources for one Wasm scan-cleanup OCR preprocessing run:
 * zero native process slots, I/O weight 1, granted worker threads, and decoded
 * working raster memory clamped to broker capacity.
 */
export function resolveOcrPreprocessResources(input: {
    pixelCount: number;
    mode: TOcrScanCleanupMode;
    cleanupThreads: number;
    capacity: Readonly<IJobResourceVector>;
}): IJobResourceVector {
    return resolveScanCleanupEngineOcrPreprocessResources(input);
}

function readRasterPixelCount(image: TOcrEngineImageInput) {
    if (!(image instanceof Uint8Array)) {
        return image.width * image.height;
    }
    try {
        const { width, height } = readPnmSize(image);
        return width * height;
    } catch {
        return image.byteLength;
    }
}

/**
 * What one OCR lane holds while it recognizes a page: its models, read
 * `2.5 * modelBytes`, and the WebAssembly heap the page needs. Clamped to
 * the broker's capacity so that a page larger than the budget still runs,
 * alone.
 */
export function resolveOcrLaneResources(
    modelBytes: number,
    image: TOcrEngineImageInput,
    capacity: Readonly<IJobResourceVector>,
    threads = 1,
): IJobResourceVector {
    const resolvedThreads = Math.max(1, Math.floor(threads));
    const wasmHeapBytes = OCR_LANE_BASE_WASM_HEAP_BYTES + readRasterPixelCount(image) * OCR_LANE_WASM_HEAP_BYTES_PER_PIXEL;
    return {
        cpuTokens: Math.min(resolvedThreads, capacity.cpuTokens),
        estimatedResidentBytes: Math.min(
            capacity.estimatedResidentBytes,
            Math.ceil(OCR_LANE_MODEL_BYTES_FACTOR * Math.max(0, modelBytes) + wasmHeapBytes),
        ),
        nativeProcesses: 0,
        ioWeight: 0,
    };
}

/**
 * Reads the installed bytes of each model an engine request loads, with the
 * sub-languages Tesseract loads beside them. A model not installed yet, such
 * as an early-print one, counts nothing and is read again next time.
 */
export function createOcrModelBytesReader(tessdataDir: string) {
    const sizes = new Map<TOcrModelCode, Promise<number>>();
    const readSize = (code: TOcrModelCode) => {
        let size = sizes.get(code);
        if (size === undefined) {
            size = stat(join(tessdataDir, `${code}.traineddata`)).then((model) => model.size);
            size.catch(() => sizes.delete(code));
            sizes.set(code, size);
        }
        return size.catch(() => 0);
    };
    return async (models: readonly TOcrModelCode[]): Promise<ReadonlyMap<TOcrModelCode, number>> => {
        const codes = withOcrModelSublanguages(models);
        const sizes = await Promise.all(codes.map(readSize));
        return new Map(codes.map((code, index) => [code, sizes[index]!]));
    };
}

export function sumOcrModelBytes(sizes: ReadonlyMap<TOcrModelCode, number>) {
    let total = 0;
    for (const size of sizes.values()) {
        total += size;
    }
    return total;
}
