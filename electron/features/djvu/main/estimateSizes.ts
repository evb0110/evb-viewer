import { getAppTempDir } from '@electron/utils/appTempDir';
import { usingManagedScratchScope } from '@electron/utils/managedScratchTemp';
import { join } from 'path';
import { stat } from 'fs/promises';
import { sortBy } from 'es-toolkit/array';
import { getDjvuPageSizeForViewing } from '@electron/features/djvu/main/pagePreview';
import { getDjvuResolution } from '@electron/features/djvu/main/metadata';
import { convertDjvuPagesToPdf } from '@electron/features/djvu/main/convertDjvuPagesToPdf';
import { te } from '@electron/te';
import { createLogger } from '@electron/utils/createLogger';
import type { IDjvuSizeEstimate } from '@contracts/electronApiDjvu';
import { abortErrorFromSignal, createAbortError } from '@electron/utils/abort';

const logger = createLogger('djvu-estimate');
const DJVU_ESTIMATE_MAX_SAMPLE_PIXELS = 12_000_000;
const DJVU_ESTIMATE_CACHE_MAX_ENTRIES = 64;
const DJVU_ESTIMATE_CACHE_TTL_MS = 10 * 60 * 1000;

interface IDjvuEstimateCacheEntry {
    estimates: IDjvuSizeEstimate[];
    cachedAt: number;
    accessedAt: number;
}

interface IDjvuEstimateInFlightEntry {
    controller: AbortController;
    promise: Promise<IDjvuSizeEstimate[]>;
    settled: boolean;
    waiterCount: number;
}

interface IDjvuEstimateOptions {
    signal?: AbortSignal;
}

const estimateCache = new Map<string, IDjvuEstimateCacheEntry>();
const inFlightEstimates = new Map<string, IDjvuEstimateInFlightEntry>();

function pruneEstimateCache(now = Date.now()) {
    for (const [cacheKey, entry] of estimateCache.entries()) {
        if (now - entry.cachedAt > DJVU_ESTIMATE_CACHE_TTL_MS) {
            estimateCache.delete(cacheKey);
        }
    }

    if (estimateCache.size <= DJVU_ESTIMATE_CACHE_MAX_ENTRIES) {
        return;
    }

    const sortedByLeastRecentlyUsed = sortBy([...estimateCache.entries()], [(entry) => entry[1].accessedAt]);
    const overflowCount = estimateCache.size - DJVU_ESTIMATE_CACHE_MAX_ENTRIES;
    for (let index = 0; index < overflowCount; index += 1) {
        const entry = sortedByLeastRecentlyUsed[index];
        if (!entry) {
            break;
        }
        estimateCache.delete(entry[0]);
    }
}

function createEstimateCacheKey(djvuPath: string, pageCount: number) {
    return `${djvuPath}\u0000${pageCount}`;
}

function throwIfAborted(signal?: AbortSignal) {
    if (signal?.aborted) {
        throw abortErrorFromSignal(signal);
    }
}

function waitForInFlightEstimate(entry: IDjvuEstimateInFlightEntry, signal?: AbortSignal): Promise<IDjvuSizeEstimate[]> {
    if (signal?.aborted) {
        return Promise.reject(abortErrorFromSignal(signal));
    }

    entry.waiterCount += 1;
    return new Promise((resolve, reject) => {
        let released = false;
        let handleAbort: (() => void) | null = null;

        const release = (abortReason?: Error) => {
            if (released) {
                return;
            }
            released = true;
            if (signal && handleAbort) {
                signal.removeEventListener('abort', handleAbort);
            }
            entry.waiterCount = Math.max(0, entry.waiterCount - 1);
            if (entry.waiterCount === 0 && abortReason && !entry.settled && !entry.controller.signal.aborted) {
                entry.controller.abort(abortReason);
            }
        };

        handleAbort = () => {
            const abortReason = signal ? abortErrorFromSignal(signal) : createAbortError('DjVu estimate canceled');
            release(abortReason);
            reject(abortReason);
        };

        if (signal) {
            signal.addEventListener('abort', handleAbort, { once: true });
        }

        entry.promise.then(
            (estimates) => {
                release();
                resolve(estimates);
            },
            (error: unknown) => {
                release();
                reject(error);
            },
        );
    });
}

async function computeEstimateSizes(djvuPath: string, pageCount: number, signal: AbortSignal): Promise<IDjvuSizeEstimate[]> {
    throwIfAborted(signal);
    const sourceDpi = await getDjvuResolution(djvuPath, { signal });
    throwIfAborted(signal);

    // Sample a page from the middle third of the document for accurate estimation.
    // First/last pages (covers, end matter) are typically much smaller than content pages.
    const samplePage = Math.max(1, Math.floor(pageCount * 0.33));
    const samplePageSize = await getDjvuPageSizeForViewing(djvuPath, samplePage, { signal, memoryAdmissionTimeoutMs: null });

    const presets = [
        {
            subsample: 1,
            label: te('djvu.convertDialog.fullQuality'),
            description: te('djvu.convertDialog.original'),
        },
        {
            subsample: 2,
            label: te('djvu.convertDialog.goodQuality'),
            description: te('djvu.convertDialog.halfResolution'),
        },
        {
            subsample: 4,
            label: te('djvu.convertDialog.compact'),
            description: te('djvu.convertDialog.quarterResolution'),
        },
    ];

    const estimates: IDjvuSizeEstimate[] = [];
    for (const preset of presets) {
        throwIfAborted(signal);
        // Bound the sample by the same pixel budget even on oversized scans.
        const pixels = samplePageSize.width * samplePageSize.height;
        const subsample = Math.max(preset.subsample, Math.ceil(Math.sqrt(pixels / DJVU_ESTIMATE_MAX_SAMPLE_PIXELS)));
        let estimatedBytes = 0;
        try {
            estimatedBytes = await usingManagedScratchScope('djvu-export-', getAppTempDir(), async (tempDir) => {
                const output = join(tempDir, 'sample.pdf');
                await convertDjvuPagesToPdf(
                    djvuPath,
                    output,
                    {
                        pageNumbers: [samplePage],
                        pdfStrategy: 'direct',
                        subsample,
                        preserveBookmarks: false,
                        reportSourceText: false,
                    },
                    signal,
                );
                const { size } = await stat(output);
                return Math.round(size * pageCount * (subsample / preset.subsample) ** 2);
            });
        } catch (error) {
            throwIfAborted(signal);
            logger.debug('Failed to estimate DjVu size', { subsample: preset.subsample, djvuPath, error: String(error) });
        }
        estimates.push({ ...preset, resultingDpi: Math.round(sourceDpi / preset.subsample), estimatedBytes });
    }

    const cacheTimestamp = Date.now();
    estimateCache.set(createEstimateCacheKey(djvuPath, pageCount), {
        estimates,
        cachedAt: cacheTimestamp,
        accessedAt: cacheTimestamp,
    });
    pruneEstimateCache(cacheTimestamp);
    return estimates;
}

export async function estimateSizes(djvuPath: string, pageCount: number, options: IDjvuEstimateOptions = {}): Promise<IDjvuSizeEstimate[]> {
    throwIfAborted(options.signal);
    const now = Date.now();
    pruneEstimateCache(now);

    const cacheKey = createEstimateCacheKey(djvuPath, pageCount);
    const cached = estimateCache.get(cacheKey);
    if (cached && now - cached.cachedAt <= DJVU_ESTIMATE_CACHE_TTL_MS) {
        cached.accessedAt = now;
        return cached.estimates;
    }
    if (cached) {
        estimateCache.delete(cacheKey);
    }

    const existing = inFlightEstimates.get(cacheKey);
    if (existing) {
        return waitForInFlightEstimate(existing, options.signal);
    }

    const controller = new AbortController();
    const entry: IDjvuEstimateInFlightEntry = {
        controller,
        promise: Promise.resolve([]),
        settled: false,
        waiterCount: 0,
    };
    entry.promise = computeEstimateSizes(djvuPath, pageCount, controller.signal).finally(() => {
        entry.settled = true;
        if (inFlightEstimates.get(cacheKey) === entry) {
            inFlightEstimates.delete(cacheKey);
        }
    });
    inFlightEstimates.set(cacheKey, entry);
    return waitForInFlightEstimate(entry, options.signal);
}
